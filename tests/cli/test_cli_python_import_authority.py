from __future__ import annotations

from molt.compiler_analysis import python_import_scan as _source_import_scan

from molt.compiler_analysis.python_identity_catalog_generated import (
    IMPORT_CALLABLES_BY_TARGET,
)

import ast
from functools import partial
import inspect
from pathlib import Path
from typing import cast

import pytest

from tests.namespace_summary_test_support import seeded_admission

import molt.cli.build_inputs as build_inputs
import molt.cli.extension_support as extension_support
import molt.cli.module_graph as module_graph
import molt.cli.python_import_resolution as python_import_resolution
import molt.stdlib_intrinsic_policy as stdlib_intrinsic_policy
from molt.target_python import (
    _DEFAULT_TARGET_PYTHON_VERSION,
    _parse_target_python_version,
)
from molt.cli.python_import_resolution import (
    LocalPythonModuleResolver,
    PythonImportPolicy,
    local_import_targets,
)
from molt.cli.python_import_topology import ExactEntryKind
from molt.compiler_analysis import python_imports
from molt.compiler_analysis import python_source_keys
from molt.compiler_analysis import python_effects
from molt.compiler_analysis.python_binding_flow import (
    PythonBindingIndex,
    PythonBindingPolicy,
)
from molt.compiler_analysis.python_imports import (
    INVALID_VALUE,
    NONE_VALUE,
    ModuleImportContext,
    ModuleImportState,
    StaticImportRequest,
    StaticMetadataValue,
    UnresolvedStaticImportError,
    analyze_module_import_flow,
    loader_module_import_state,
    dunder_globals_state_from_expression,
    parse_module_spec_parent,
    plan_static_import_request,
    project_static_import_request,
    resolve_relative_import,
)
from molt.frontend.lowering import import_lowering, module_lifecycle
from molt.frontend import SimpleTIRGenerator
from tests.namespace_summary_test_support import analyze_source_bindings

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


_SEMANTIC_DEFINITIONS = (
    "class StaticMetadataValue:",
    "class ModuleImportState:",
    "class ModuleImportContext:",
    "class StaticImportRequest:",
    "class StaticImportCallArguments:",
    "class StaticImportPlan:",
    "class ModuleImportFlow:",
    "def parse_module_spec_parent(",
    "def bind_static_import_call_arguments(",
    "def update_module_import_state(",
    "def analyze_module_import_flow(",
    "def effective_relative_package(",
    "def resolve_relative_import(",
    "def project_static_import_request(",
    "def plan_static_import_request(",
    "def require_static_import_modules(",
)


def test_python_import_semantics_have_one_source_authority() -> None:
    authority_source = inspect.getsource(python_imports)
    consumers = (
        build_inputs,
        extension_support,
        module_graph,
        python_import_resolution,
        stdlib_intrinsic_policy,
        import_lowering,
        module_lifecycle,
    )
    for definition in _SEMANTIC_DEFINITIONS:
        assert definition in authority_source
        for consumer in consumers:
            assert definition not in inspect.getsource(consumer)


def _contexts_for(
    source: str,
    *,
    module_name: str = "pkg.entry",
    is_package: bool = False,
    include_import_discovery: bool = False,
) -> tuple[ast.Module, ModuleImportContext, python_imports.ModuleImportFlow]:
    tree = ast.parse(source)
    context = ModuleImportContext(module_name, is_package)
    if include_import_discovery:
        from molt.compiler_analysis.python_binding_flow import (
            PythonBindingPolicy,
        )

        index = analyze_source_bindings(
            source,
            policy=PythonBindingPolicy(
                module_name=module_name,
                module_is_package=is_package,
                include_import_discovery=True,
            ),
        )
        return tree, context, index.module_import_flow
    return tree, context, analyze_module_import_flow(tree, context)


def test_loader_package_precedes_mismatched_source_spec() -> None:
    source = (
        "from importlib.machinery import ModuleSpec\n"
        "__package__ = 'pkg'\n"
        "__spec__ = ModuleSpec('other.pkg.entry', loader=None)\n"
        "from .child import name\n"
    )
    tree, context, flow = _contexts_for(source)
    request = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.ImportFrom) and node.level
    )
    state = flow.states_for(request)
    assert len(state) == 1
    resolution = resolve_relative_import("child", 1, context.with_state(state[0]))
    assert resolution.module == "pkg.child"
    assert resolution.requires_runtime


def test_star_import_invalidates_metadata_after_resolving_its_own_request() -> None:
    tree, context, flow = _contexts_for(
        "from importlib.machinery import ModuleSpec\n"
        "from .owner import *\n"
        "from .child import value\n"
    )
    owner, child = tree.body[-2:]
    incoming = flow.states_for(owner)
    assert (
        resolve_relative_import("owner", 1, context.with_state(incoming[0])).module
        == "pkg.owner"
    )
    states = flow.states_for(child)
    assert len(states) == 1
    assert (
        states[0].package.kind
        == states[0].spec_parent.kind
        == states[0].name.kind
        == "unknown"
    )
    assert states[0].has_path is None
    resolution = resolve_relative_import("child", 1, context.with_state(states[0]))
    assert resolution.module is None and resolution.error == "unknown_package"


@pytest.mark.parametrize(
    "form", ["import owner as {name}", "from owner import value as {name}"]
)
@pytest.mark.parametrize("name", ["__package__", "__spec__", "__name__", "__path__"])
def test_import_aliases_update_the_shared_metadata_state(form: str, name: str) -> None:
    tree, _, flow = _contexts_for(
        form.format(name=name) + "\nfrom .child import value\n"
    )
    state = flow.states_for(tree.body[-1])[0]
    if name == "__path__":
        assert state.has_path is True
    else:
        field = {
            "__package__": "package",
            "__spec__": "spec_parent",
            "__name__": "name",
        }[name]
        assert getattr(state, field).kind == "unknown"


def _closed_class_import_flow(
    tmp_path: Path, source: str, provider_source: str
) -> tuple[ast.Module, python_imports.ModuleImportFlow]:
    from molt.compiler_analysis.python_binding_flow import (
        PythonBindingPolicy,
    )
    from molt.compiler_analysis.python_namespace_graph import (
        python_namespace_binding_policy,
    )

    sources = {
        "pkg": (tmp_path / "pkg" / "__init__.py", ""),
        "pkg.entry": (tmp_path / "pkg" / "entry.py", source),
        "pkg.child": (tmp_path / "pkg" / "child.py", "value = 'child'\n"),
        "owner": (tmp_path / "owner.py", provider_source),
    }
    for path, text in sources.values():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    inventory = stdlib_intrinsic_policy.stdlib_namespace_inventory(
        {name: path for name, (path, _text) in sources.items()},
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
    )
    premise = inventory.premises["pkg.entry"]
    index = analyze_source_bindings(
        source,
        filename=str(sources["pkg.entry"][0]),
        policy=python_namespace_binding_policy(
            PythonBindingPolicy(
                module_name="pkg.entry",
                target_python=_DEFAULT_TARGET_PYTHON_VERSION.feature_version,
            ),
            premise,
        ),
    )
    return ast.parse(source), index.module_import_flow


def _execute_class_import_prefix(
    prefix: str, provider_source: str
) -> tuple[dict[str, object], object]:
    import builtins
    from types import ModuleType

    provider = ModuleType("owner")
    exec(compile(provider_source, "owner.py", "exec"), provider.__dict__)

    def source_import(name, globals=None, locals=None, fromlist=(), level=0):
        assert (name, level) == ("owner", 0)
        return provider

    namespace = {
        "__name__": "pkg.entry",
        "__package__": "pkg",
        "__builtins__": {**vars(builtins), "__import__": source_import},
    }
    exec(compile(prefix, "pkg/entry.py", "exec"), namespace)
    return namespace, provider


@pytest.mark.parametrize(
    ("statement", "member"),
    [
        ("import owner as __package__", None),
        ("from owner import value as __package__", "value"),
    ],
)
@pytest.mark.parametrize("global_binding", [False, True])
def test_class_import_alias_obeys_its_binding_scope(
    tmp_path: Path, global_binding: bool, statement: str, member: str | None
) -> None:
    declaration = "    global __package__\n" if global_binding else ""
    prefix = "class Holder:\n" + declaration + f"    {statement}\n"
    provider_source = "value = 'other.pkg'\n"
    namespace, provider = _execute_class_import_prefix(prefix, provider_source)
    imported_value = provider if member is None else getattr(provider, member)
    if global_binding:
        assert namespace["__package__"] is imported_value
        assert "__package__" not in vars(namespace["Holder"])
    else:
        assert namespace["__package__"] == "pkg"
        assert vars(namespace["Holder"])["__package__"] is imported_value

    # The claim is about binding scope with these actual passive sources. A
    # standalone unknown importer can mutate metadata through the class frame.
    tree, flow = _closed_class_import_flow(
        tmp_path, prefix + "from .child import value\n", provider_source
    )
    state = flow.states_for(tree.body[-1])[0]
    assert state.package.kind == ("unknown" if global_binding else "known")
    if not global_binding:
        assert state.package.value == namespace["__package__"]


@pytest.mark.parametrize(
    "statement",
    ["import owner as __package__", "from owner import value as __package__"],
)
def test_unbounded_class_import_can_release_a_callback_installed_in_its_frame(
    statement: str,
) -> None:
    import builtins
    from types import ModuleType

    provider = ModuleType("owner")
    provider.value = "imported value"
    events: list[str] = []
    namespace = {"__name__": "pkg.entry", "__package__": "pkg"}

    class OnRelease:
        def __del__(self):
            events.append("released")
            namespace["__package__"] = "other.pkg"

    def source_import(name, globals=None, locals=None, fromlist=(), level=0):
        assert (name, level) == ("owner", 0)
        frame = inspect.currentframe()
        assert frame is not None and frame.f_back is not None
        assert frame.f_back.f_locals is locals
        assert globals is namespace
        del frame
        # IMPORT_NAME supplies the active class mapping to the importer. Its
        # following STORE_NAME releases the old value, even for an exact dict.
        locals["__package__"] = OnRelease()
        return provider

    namespace["__builtins__"] = {**vars(builtins), "__import__": source_import}
    prefix = f"class Holder:\n    {statement}\n"
    exec(compile(prefix, "pkg/entry.py", "exec"), namespace)
    assert events == ["released"]
    assert namespace["__package__"] == "other.pkg"
    assert vars(namespace["Holder"])["__package__"] is (
        provider if statement.startswith("import ") else provider.value
    )

    tree, _context, flow = _contexts_for(prefix + "from .child import value\n")
    states = flow.states_for(tree.body[-1])
    assert states and all(state.package.kind == "unknown" for state in states)


@pytest.mark.parametrize("passed_value", ["writer", "globals()"])
def test_imported_class_mapping_retains_actual_own_metadata_writers(
    tmp_path: Path, passed_value: str
) -> None:
    provider_source = (
        "class Namespace(dict):\n"
        "    def __setitem__(self, name, value):\n"
        "        if name == 'trigger':\n"
        + (
            "            value()\n"
            if passed_value == "writer"
            else "            value['__package__'] = 'other.pkg'\n"
        )
        + "        super().__setitem__(name, value)\n"
        "class Meta(type):\n"
        "    @classmethod\n"
        "    def __prepare__(meta, name, bases):\n"
        "        return Namespace()\n"
    )
    prefix = (
        "from owner import Meta\n"
        + (
            "def writer():\n    global __package__\n    __package__ = 'other.pkg'\n"
            if passed_value == "writer"
            else ""
        )
        + "class Holder(metaclass=Meta):\n"
        f"    trigger = {passed_value}\n"
    )
    namespace, _provider = _execute_class_import_prefix(prefix, provider_source)
    assert namespace["__package__"] == "other.pkg"
    assert vars(namespace["Holder"])["trigger"] is (
        namespace["writer"] if passed_value == "writer" else namespace
    )
    tree, flow = _closed_class_import_flow(
        tmp_path, prefix + "from .child import value\n", provider_source
    )
    states = flow.states_for(tree.body[-1])
    assert states and any(state.package.kind == "unknown" for state in states)


def test_import_failure_preserves_partially_bound_metadata_for_handlers() -> None:
    tree, _, flow = _contexts_for(
        "try:\n"
        "    from owner import first as __package__, second as __path__\n"
        "except ImportError:\n"
        "    from .child import value\n"
    )
    request = tree.body[0].handlers[0].body[0]
    assert any(
        state.package.kind == "unknown" and state.has_path is False
        for state in flow.states_for(request)
    )


def test_package_none_falls_back_to_valid_module_spec_parent() -> None:
    source = (
        "from importlib.machinery import ModuleSpec\n"
        "__package__ = None\n"
        "__spec__ = ModuleSpec('real.pkg.entry', loader=None)\n"
        "from .child import name\n"
    )
    assert set(
        _source_import_scan._collect_imports(
            ast.parse(source), module_name="pkg.entry", is_package=False
        )
    ) == {
        "importlib.machinery",
        "importlib.machinery.ModuleSpec",
        "real.pkg.child",
        "real.pkg.child.name",
    }


def test_source_order_uses_state_at_each_import(tmp_path: Path) -> None:
    # Identity comparison does not invoke a user truth callback. The imports
    # are on disjoint paths: executing one cannot mutate the other's anchor.
    source = (
        "if condition is None:\n    from .a import x\n"
        "else:\n    __package__ = 'other.pkg'\n    from .b import y\n"
    )
    expected = {"pkg.a", "pkg.a.x", "other.pkg.b", "other.pkg.b.y"}
    tree = ast.parse(source)
    assert (
        set(
            _source_import_scan._collect_imports(
                tree, module_name="pkg.entry", is_package=False
            )
        )
        == expected
    )
    path = tmp_path / "pkg" / "entry.py"
    path.parent.mkdir()
    path.write_text(source, encoding="utf-8")
    assert (
        local_import_targets(
            path,
            LocalPythonModuleResolver((tmp_path,)),
            PythonImportPolicy(False, True, True),
        )
        == expected
    )


def test_module_level_policy_skips_deferred_bodies_without_hiding_module_imports(
    tmp_path: Path,
) -> None:
    path = tmp_path / "entry.py"
    path.write_text(
        "import package.eager\ndef deferred():\n    import package.lazy\n",
        encoding="utf-8",
    )
    resolver = LocalPythonModuleResolver((tmp_path,))

    assert local_import_targets(
        path,
        resolver,
        PythonImportPolicy(True, False, True),
    ) == {"package.eager"}
    assert local_import_targets(
        path,
        resolver,
        PythonImportPolicy(False, False, True),
    ) == {"package.eager", "package.lazy"}


def test_context_independent_dependency_requests_do_not_build_binding_facts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "entry.py"
    path.write_text(
        "import package.eager\nfrom package import member\n"
        "registry = make_registry()\n"
        "def deferred():\n    __import__(unknown)\n",
        encoding="utf-8",
    )

    def forbidden(*args, **kwargs):
        raise AssertionError(
            "absolute module-level requests do not demand binding analysis"
        )

    monkeypatch.setattr(python_import_resolution, "analyze_python_bindings", forbidden)
    assert local_import_targets(
        path,
        LocalPythonModuleResolver((tmp_path,)),
        PythonImportPolicy(True, False, True),
    ) == {"package.eager", "package", "package.member"}


def test_full_dependency_graph_without_importer_origins_skips_binding_fixpoint(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "entry.py"
    path.write_text(
        "import sys\nimport inspect\nfrom package import member\n"
        "def deferred(value):\n"
        "    namespace = vars(value)\n"
        "    return inspect.currentframe(), globals(), namespace, value.call()\n"
        "registry = make_registry()\n",
        encoding="utf-8",
    )

    def forbidden(*args, **kwargs):
        raise AssertionError("no canonical importer identity can reach these calls")

    monkeypatch.setattr(python_import_resolution, "analyze_python_bindings", forbidden)
    assert local_import_targets(
        path,
        LocalPythonModuleResolver((tmp_path,)),
        PythonImportPolicy(False, False, True),
        nonliteral_dynamic_import_targets=("manifest_dependency",),
    ) == {"sys", "inspect", "package", "package.member", "manifest_dependency"}


@pytest.mark.parametrize(
    "source, expected",
    [
        ("load = __import__\nload('dependency')\n", {"dependency"}),
        (
            "from importlib import import_module as load\n"
            "def deferred():\n    load('dependency')\n",
            {"importlib", "importlib.import_module", "dependency"},
        ),
        (
            "import builtins as b\nload = b.__import__\nload('dependency')\n",
            {"builtins", "dependency"},
        ),
        (
            "import importlib as i\nload = i.import_module\nload('dependency')\n",
            {"importlib", "dependency"},
        ),
        (
            "def deferred(__import__):\n    __import__('not_a_dependency')\n",
            set(),
        ),
    ],
)
def test_importer_origins_still_demand_semantic_alias_and_shadow_facts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source: str, expected: set[str]
) -> None:
    path = tmp_path / "entry.py"
    path.write_text(source, encoding="utf-8")
    analyze = python_import_resolution.analyze_python_bindings
    calls = []

    def record(*args, **kwargs):
        calls.append(kwargs["source_digest"])
        return analyze(*args, **kwargs)

    monkeypatch.setattr(python_import_resolution, "analyze_python_bindings", record)
    assert (
        local_import_targets(
            path,
            LocalPythonModuleResolver((tmp_path,)),
            PythonImportPolicy(False, False, True),
        )
        == expected
    )
    assert len(calls) == 1


@pytest.mark.parametrize("module_only", [False, True])
def test_relative_dependency_requests_demand_canonical_binding_facts_once(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, module_only: bool
) -> None:
    path = tmp_path / "pkg" / "entry.py"
    path.parent.mkdir()
    path.write_text(
        "__package__ = 'selected'\n"
        "if flag is None:\n    from .first import one\n"
        "else:\n    from .second import two\n",
        encoding="utf-8",
    )
    analyze = python_import_resolution.analyze_python_bindings
    calls = []

    def record(*args, **kwargs):
        calls.append(kwargs["policy"])
        return analyze(*args, **kwargs)

    monkeypatch.setattr(python_import_resolution, "analyze_python_bindings", record)
    assert local_import_targets(
        path,
        LocalPythonModuleResolver((tmp_path,)),
        PythonImportPolicy(module_only, False, True),
    ) == {
        "selected.first",
        "selected.first.one",
        "selected.second",
        "selected.second.two",
    }
    assert len(calls) == 1
    assert calls[0].analyze_deferred_bodies is not module_only
    assert calls[0].deferred_binding_path == (None if module_only else frozenset())


def test_relative_import_demands_its_deferred_lexical_ancestors(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "pkg" / "entry.py"
    path.parent.mkdir()
    path.write_text(
        "async def outer():\n"
        "    def nested():\n"
        "        class C:\n"
        "            from .child import member\n"
        "    def unused():\n"
        "        return 42\n",
        encoding="utf-8",
    )
    analyze = python_import_resolution.analyze_python_bindings
    selected = []

    def record(
        tree: ast.Module,
        *,
        source_digest: str,
        ast_digest_admission: python_source_keys._PythonAstDigestAdmission | None,
        policy: PythonBindingPolicy,
    ) -> PythonBindingIndex:
        demanded = policy.deferred_binding_path
        assert demanded is not None
        selected.append(
            {
                node.name
                for node in ast.walk(tree)
                if isinstance(node, (ast.AsyncFunctionDef, ast.FunctionDef))
                and python_source_keys.python_node_source_key(node) in demanded
            }
        )
        return analyze(
            tree,
            source_digest=source_digest,
            ast_digest_admission=ast_digest_admission,
            policy=policy,
        )

    monkeypatch.setattr(python_import_resolution, "analyze_python_bindings", record)
    assert local_import_targets(
        path,
        LocalPythonModuleResolver((tmp_path,)),
        PythonImportPolicy(
            False,
            False,
            True,
            purpose="source_dependency",
            unknown_relative_sources="local_inventory",
        ),
    ) == {"pkg.child", "pkg.child.member", "pkg.entry"}
    assert selected == [{"outer", "nested"}]


def test_local_resolver_reuses_regular_package_prefix(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    package = tmp_path / "pkg"
    package.mkdir()
    initializer = package / "__init__.py"
    initializer.write_text("VALUE = 1\n", encoding="utf-8")
    first = package / "first.py"
    second = package / "second.py"
    first.write_text("VALUE = 2\n", encoding="utf-8")
    second.write_text("VALUE = 3\n", encoding="utf-8")
    checked: list[Path] = []
    probe_path = LocalPythonModuleResolver._probe_path

    def record_probe_path(
        self: LocalPythonModuleResolver, candidate: Path, kind: ExactEntryKind
    ):
        checked.append(candidate)
        return probe_path(self, candidate, kind)

    monkeypatch.setattr(LocalPythonModuleResolver, "_probe_path", record_probe_path)
    resolver = LocalPythonModuleResolver((tmp_path,))
    assert [
        source.path
        for source in resolver.resolve_import_sources(
            "pkg.first", include_parent_packages=True
        )
    ] == [initializer.resolve(), first.resolve()]
    prefix_checks = checked.count(package) + checked.count(initializer)
    assert prefix_checks == 2
    assert [
        source.path
        for source in resolver.resolve_import_sources(
            "pkg.second", include_parent_packages=True
        )
    ] == [initializer.resolve(), second.resolve()]
    assert checked.count(package) + checked.count(initializer) == prefix_checks
    assert {"pkg", "pkg.first", "pkg.second"}.issubset(resolver._resolution_cache)


def test_local_resolver_reuses_namespace_package_prefix(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    roots = (tmp_path / "left", tmp_path / "right")
    for root in roots:
        (root / "namespace").mkdir(parents=True)
    first = roots[0] / "namespace" / "first.py"
    second = roots[1] / "namespace" / "second.py"
    first.write_text("VALUE = 1\n", encoding="utf-8")
    second.write_text("VALUE = 2\n", encoding="utf-8")
    checked: list[Path] = []
    probe_path = LocalPythonModuleResolver._probe_path

    def record_probe_path(
        self: LocalPythonModuleResolver, candidate: Path, kind: ExactEntryKind
    ):
        checked.append(candidate)
        return probe_path(self, candidate, kind)

    monkeypatch.setattr(LocalPythonModuleResolver, "_probe_path", record_probe_path)
    resolver = LocalPythonModuleResolver(roots)
    assert resolver.source_for_module("namespace.first") == first.resolve()
    prefix_checks = tuple(checked.count(root / "namespace") for root in roots)
    assert prefix_checks == (1, 1)
    assert resolver.source_for_module("namespace.second") == second.resolve()
    assert tuple(checked.count(root / "namespace") for root in roots) == prefix_checks
    assert {"namespace", "namespace.first", "namespace.second"}.issubset(
        resolver._resolution_cache
    )


@pytest.mark.parametrize("kind", ["module", "package", "namespace", "missing"])
@pytest.mark.parametrize("workers", [1, 4])
def test_local_resolver_validates_each_cached_name_once(
    tmp_path: Path, kind: str, workers: int
) -> None:
    from concurrent.futures import ThreadPoolExecutor

    package = tmp_path / "pkg"
    package.mkdir()
    initializer = package / "__init__.py"
    initializer.write_text("pass\n", encoding="utf-8")
    # This resolver admits module spellings beyond Python identifier syntax.
    child = package / "child-segment"
    expected_source: Path | None = None
    expected_locations: tuple[Path, ...] = ()
    if kind == "module":
        expected_source = child.with_suffix(".py")
        expected_source.write_text("pass\n", encoding="utf-8")
    elif kind in {"package", "namespace"}:
        child.mkdir()
        expected_locations = (child.resolve(),)
        if kind == "package":
            expected_source = child / "__init__.py"
            expected_source.write_text("pass\n", encoding="utf-8")
    if expected_source is not None:
        expected_source = expected_source.resolve()
    split_names: list[str] = []

    class ObservedName(str):
        # Keep string value/hash/equality and splitting semantics unchanged;
        # observe only work that an exact cache hit need not repeat.
        def split(self, sep: str | None = None, maxsplit: int = -1) -> list[str]:
            split_names.append(str(self))
            return super().split(sep, maxsplit)

    name = ObservedName("pkg.child-segment")
    resolver = LocalPythonModuleResolver((tmp_path,))
    requests = [name] * 8
    if workers == 1:
        results = [resolver.source_for_module(request) for request in requests]
    else:
        with ThreadPoolExecutor(max_workers=workers) as pool:
            results = list(pool.map(resolver.source_for_module, requests))
    assert results == [expected_source] * len(requests)
    assert resolver.package_locations(name) == expected_locations
    expected_parents = [initializer.resolve()]
    if expected_source is not None:
        expected_parents.append(expected_source)
    assert [
        source.path
        for source in resolver.resolve_import_sources(
            name, include_parent_packages=True
        )
    ] == expected_parents
    # Resolving a child also admitted the complete, validated parent prefix.
    assert resolver.source_for_module(ObservedName("pkg")) == initializer.resolve()
    assert resolver.source_for_module(ObservedName("")) is None
    assert split_names == ["pkg.child-segment"]
    fresh = LocalPythonModuleResolver((tmp_path,))
    assert fresh.source_for_module(name) == expected_source
    assert split_names == ["pkg.child-segment", "pkg.child-segment"]


@pytest.mark.parametrize("prefix_kind", ["missing", "module", "package"])
@pytest.mark.parametrize(
    "name", [".pkg", "pkg.", "pkg..child", "pkg.child/other", "pkg.child\\other"]
)
def test_local_resolver_validates_uncached_name_before_cached_prefix(
    tmp_path: Path, prefix_kind: str, name: str
) -> None:
    if prefix_kind == "module":
        (tmp_path / "pkg.py").write_text("pass\n", encoding="utf-8")
    elif prefix_kind == "package":
        (tmp_path / "pkg").mkdir()
        (tmp_path / "pkg" / "__init__.py").write_text("pass\n", encoding="utf-8")
    resolver = LocalPythonModuleResolver((tmp_path,))
    resolver.source_for_module("pkg")
    for _attempt in range(2):
        with pytest.raises(ValueError) as error:
            resolver.source_for_module(name)
        assert str(error.value) == f"invalid local Python module name: {name!r}"


def test_branch_join_preserves_whole_possible_states() -> None:
    source = (
        "if condition is None:\n"
        "    __package__ = 'left'\n"
        "else:\n"
        "    __package__ = 'right'\n"
        "from .child import value\n"
    )
    assert set(
        _source_import_scan._collect_imports(
            ast.parse(source), module_name="pkg.entry", is_package=False
        )
    ) == {"left.child", "left.child.value", "right.child", "right.child.value"}


def test_mixed_static_and_error_paths_are_not_erased() -> None:
    source = (
        "if flag is None:\n"
        "    __package__ = 'left'\n"
        "else:\n"
        "    __package__ = 42\n"
        "from .child import value\n"
    )
    tree, context, flow = _contexts_for(source)
    request_node = next(
        node for node in ast.walk(tree) if isinstance(node, ast.ImportFrom)
    )
    plan = plan_static_import_request(
        StaticImportRequest.statement("child", level=1),
        tuple(context.with_state(state) for state in flow.states_for(request_node)),
    )
    assert plan.modules == ("left.child",)
    assert plan.errors == ("invalid_package",)
    assert plan.requires_runtime_execution
    with pytest.raises(UnresolvedStaticImportError, match="invalid_package"):
        _source_import_scan._collect_imports(
            tree, module_name="pkg.entry", is_package=False
        )


def test_package_spec_warning_path_is_retained_in_import_plan() -> None:
    state = ModuleImportState(
        StaticMetadataValue.known("pkg"),
        StaticMetadataValue.known("other"),
        StaticMetadataValue.known("pkg.entry"),
        False,
    )
    context = ModuleImportContext("pkg.entry", False, state=state)
    plan = plan_static_import_request(
        StaticImportRequest.statement("child", level=1), (context,)
    )
    assert plan.modules == ("pkg.child",)
    assert plan.requires_runtime_execution


def test_unresolved_effect_boundary_requires_explicit_runtime_custody() -> None:
    tree = ast.parse(
        "def mutate():\n"
        "    global __package__\n"
        "    __package__ = 'other'\n"
        "mutate()\n"
        "from .child import value\n"
    )
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(
            tree, module_name="pkg.entry", is_package=False
        )


def test_class_global_metadata_write_updates_module_import_state() -> None:
    source = (
        "class Scope:\n"
        "    global __package__\n"
        "    __package__ = 'other.pkg'\n"
        "from .child import value\n"
    )
    assert set(
        _source_import_scan._collect_imports(
            ast.parse(source), module_name="pkg.entry", is_package=False
        )
    ) == {"other.pkg.child", "other.pkg.child.value"}


def test_try_star_handler_participates_in_import_state_flow() -> None:
    source = (
        "try:\n"
        "    raise ExceptionGroup('group', [ValueError()])\n"
        "except* ValueError:\n"
        "    __package__ = 'other.pkg'\n"
        "from .child import value\n"
    )
    tree, _context, flow = _contexts_for(source)
    request = cast(ast.ImportFrom, tree.body[-1])
    assert flow.states_for(request)
    # ExceptionGroup split/derive and replacement release may run Python;
    # a handler assignment cannot overwrite that uncertainty with a literal.
    assert any(state.package.kind == "unknown" for state in flow.states_for(request))
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(tree, module_name="pkg.entry")


def test_known_package_with_unknown_spec_keeps_graph_root_and_runtime_protocol() -> (
    None
):
    context = ModuleImportContext("pkg.entry", False).with_state(
        ModuleImportState(
            StaticMetadataValue.known("other.pkg"),
            python_imports.UNKNOWN_VALUE,
            python_imports.UNKNOWN_VALUE,
            None,
        )
    )
    plan = plan_static_import_request(
        StaticImportRequest.statement("child", level=1, fromlist=("value",)),
        (context,),
    )
    assert plan.modules == ("other.pkg.child", "other.pkg.child.value")
    assert not plan.requires_runtime
    assert plan.requires_runtime_execution


def test_cpython_retains_explicit_package_before_spec_parent_callback(
    monkeypatch,
) -> None:
    import sys
    from types import ModuleType

    package = ModuleType("_molt_import_protocol_oracle")
    package.__path__ = []
    child = ModuleType("_molt_import_protocol_oracle.child")
    monkeypatch.setitem(sys.modules, package.__name__, package)
    monkeypatch.setitem(sys.modules, child.__name__, child)
    namespace: dict[str, object] = {"__package__": package.__name__}
    events: list[str] = []

    class Spec:
        @property
        def parent(self) -> str:
            events.append("parent")
            namespace["__package__"] = "unavailable.changed"
            return package.__name__

    namespace["__spec__"] = Spec()
    assert __import__("child", namespace, namespace, ("value",), 1) is child
    assert events == ["parent"]
    assert namespace["__package__"] == "unavailable.changed"


def test_match_mapping_rest_capture_invalidates_import_metadata() -> None:
    source = (
        "class Scope:\n"
        "    global __package__\n"
        "    match {'key': 'value'}:\n"
        "        case {**__package__}:\n"
        "            pass\n"
        "from .child import value\n"
    )

    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(
            ast.parse(source), module_name="pkg.entry", is_package=False
        )


@pytest.mark.parametrize(
    "execution",
    (
        "class Scope(metaclass=mutate()):\n    pass\n",
        "factory = lambda value=mutate(): None\n",
        "callbacks = [mutate]\ncallbacks[0]()\n",
    ),
)
def test_indirect_definition_time_execution_invalidates_import_state(
    execution: str,
) -> None:
    source = (
        "def mutate():\n"
        "    global __package__\n"
        "    __package__ = 'other.pkg'\n"
        f"{execution}"
        "from .child import value\n"
    )
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(
            ast.parse(source), module_name="pkg.entry", is_package=False
        )


@pytest.mark.parametrize(
    "invocation",
    (
        "require('molt_demo', globals())\n",
        "value = require('molt_demo', globals())\n",
        "if condition:\n    require = replacement\nrequire('molt_demo', globals())\n",
    ),
)
def test_intrinsic_lookup_has_no_implicit_metadata_permission(invocation: str) -> None:
    source = (
        "from _intrinsics import require_intrinsic as require\n"
        f"{invocation}"
        "from .child import value\n"
    )
    # Symbol identity is not a capability to preserve an escaped namespace.
    # Dynamic stdlib imports require the same source-bound custody as any caller.
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(
            ast.parse(source), module_name="pkg.entry", is_package=False
        )


def test_rebound_intrinsic_lookup_does_not_retain_metadata_capability() -> None:
    source = (
        "from _intrinsics import require_intrinsic as require\n"
        "require = replacement\n"
        "value = require('molt_demo', globals())\n"
        "from .child import value\n"
    )
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(
            ast.parse(source), module_name="pkg.entry", is_package=False
        )


@pytest.mark.parametrize(
    ("statement", "name", "level", "binding"),
    (
        ("from . import sibling", "", 1, "sibling"),
        ("from .. import sibling", "", 2, "sibling"),
        ("from .child import sibling", "child", 1, "sibling"),
        ("from ..child import sibling as chosen", "child", 2, "chosen"),
    ),
)
def test_deferred_relative_import_uses_runtime_transaction(
    statement: str, name: str, level: int, binding: str
) -> None:
    from types import SimpleNamespace

    source = f"def load():\n    {statement}\n    return {binding}\n"
    imported_value = object()
    observed: list[tuple[object, ...]] = []

    def import_oracle(
        name: object,
        globals: object,
        locals: object,
        fromlist: object,
        level: object,
    ) -> SimpleNamespace:
        observed.append((name, globals, locals, fromlist, level))
        return SimpleNamespace(sibling=imported_value)

    namespace: dict[str, object] = {
        "__builtins__": {"__import__": import_oracle},
        "__package__": "pkg",
    }
    exec(source, namespace)
    load = namespace["load"]
    assert callable(load)
    assert load() is imported_value
    assert len(observed) == 1
    observed_name, observed_globals, observed_locals, fromlist, observed_level = (
        observed[0]
    )
    assert (observed_name, observed_locals, fromlist, observed_level) == (
        name,
        None,
        ("sibling",),
        level,
    )
    assert observed_globals is namespace

    generator = SimpleTIRGenerator(
        source_path="pkg/module.py",
        module_name="pkg.module",
        module_execution_kind="imported",
        known_modules={"pkg", "pkg.module", "pkg.sibling"},
    )
    generator.visit(generator.prepare_source(source))

    from tests.source_declaration_support import assert_shared_tuple
    from tests.test_frontend_builtin_call_lowering import _statement_import

    (load_ops,) = [
        function["ops"]
        for function in generator.to_json()["functions"]
        if function["name"] == "py.pkg.module.load"
    ]
    source_name, scope, _, members, depth = _statement_import(
        load_ops, name, relative_level=level
    )
    definitions = {op["out"]: op for op in load_ops if op.get("out")}
    assert definitions[source_name]["kind"] == "const_str"
    assert definitions[scope]["args"] == []
    assert definitions[depth]["kind"] == "const"
    assert_shared_tuple(generator, source, load_ops, members, ("sibling",))
    (imported,) = [op for op in load_ops if op["kind"] == "module_import_from"]
    module, member = imported["args"]
    transaction = definitions[module]
    assert transaction["kind"] == "call"
    assert transaction["s_value"] == "molt_importlib_import_statement"
    assert definitions[member]["kind"] == "const_str"
    assert definitions[member]["s_value"] == "sibling"


def test_import_flow_is_cached_and_state_growth_is_bounded() -> None:
    source = "\n".join(
        [f"if p{i}:\n    __package__ = 'p{i}'" for i in range(100)]
        + [f"if n{i}:\n    __name__ = 'n{i}'" for i in range(100)]
        + ["from .child import value"]
    )
    tree = ast.parse(source)
    context = ModuleImportContext("pkg.entry", False)
    flow = analyze_module_import_flow(tree, context)
    request = next(node for node in ast.walk(tree) if isinstance(node, ast.ImportFrom))
    assert len(flow.states_for(request)) <= 64
    assert analyze_module_import_flow(tree, context) is flow


def test_import_flow_cache_invalidates_after_ast_mutation() -> None:
    tree = ast.parse("__package__ = 'a'\nfrom .child import value\n")
    context = ModuleImportContext("pkg.entry", False)
    original = analyze_module_import_flow(tree, context)
    assignment = tree.body[0]
    assert isinstance(assignment, ast.Assign)
    assert isinstance(assignment.value, ast.Constant)
    assignment.value.value = "b"
    updated = analyze_module_import_flow(tree, context)
    request = tree.body[1]
    assert isinstance(request, ast.ImportFrom)
    state = updated.states_for(request)
    assert state[0].package == StaticMetadataValue.known("b")
    assert updated is not original


def test_import_flow_cache_is_content_addressed_across_reparse() -> None:
    source = "__package__ = 'pkg'\nfrom .child import value\n"
    context = ModuleImportContext("pkg.entry", False)
    first_tree = ast.parse(source, filename="first.py")
    second_tree = ast.parse(source, filename="second.py")

    first = analyze_module_import_flow(first_tree, context)
    second = analyze_module_import_flow(second_tree, context)
    second_request = second_tree.body[1]

    assert second is first
    assert second.states_for(second_request)[0].package == StaticMetadataValue.known(
        "pkg"
    )


def test_import_flow_cache_publishes_transitively_immutable_facts() -> None:
    source = "__package__ = 'pkg'\nfrom .child import value\n"
    context = ModuleImportContext("pkg.entry", False)
    first_tree = ast.parse(source)
    first = analyze_module_import_flow(first_tree, context)
    request = first_tree.body[1]
    assert isinstance(request, ast.ImportFrom)
    key = next(iter(first.states_by_node))
    mutable_view = cast(dict[object, object], first.states_by_node)

    with pytest.raises(TypeError):
        mutable_view[key] = ()

    second_tree = ast.parse(source)
    second = analyze_module_import_flow(second_tree, context)
    second_request = second_tree.body[1]
    assert second is first
    assert second.states_for(second_request)[0].package == StaticMetadataValue.known(
        "pkg"
    )


def test_dynamic_import_closure_uses_canonical_binding_facts(tmp_path: Path) -> None:
    cases = {
        "assigned": (
            "import importlib\nload = importlib.import_module\nload('pkg.assigned')\n",
            "pkg.assigned",
        ),
        "module_after_definition": (
            "def load_later():\n"
            "    load('pkg.after')\n"
            "from importlib import import_module as load\n",
            "pkg.after",
        ),
        "enclosing_after_definition": (
            "def outer():\n"
            "    def load_later():\n"
            "        load('pkg.enclosing')\n"
            "    from importlib import import_module as load\n",
            "pkg.enclosing",
        ),
        "class_enclosing_after_definition": (
            "def outer():\n"
            "    class DeferredOwner:\n"
            "        def load_later(self):\n"
            "            load('pkg.class_enclosing')\n"
            "    from importlib import import_module as load\n",
            "pkg.class_enclosing",
        ),
        "global_skips_enclosing": (
            "from importlib import import_module as load\n"
            "def outer():\n"
            "    load = print\n"
            "    def load_global():\n"
            "        global load\n"
            "        load('pkg.global')\n",
            "pkg.global",
        ),
    }
    package = tmp_path / "pkg"
    package.mkdir()
    resolver = LocalPythonModuleResolver((tmp_path,))
    policy = PythonImportPolicy(False, True, True)
    for name, (source, expected) in cases.items():
        path = package / f"{name}.py"
        path.write_text(source, encoding="utf-8")
        assert expected in local_import_targets(path, resolver, policy)

    shadowed = package / "shadowed.py"
    shadowed.write_text(
        "from importlib import import_module as load\n"
        "def local_parameter(load):\n"
        "    load('pkg.not_an_import')\n",
        encoding="utf-8",
    )
    assert "pkg.not_an_import" not in local_import_targets(shadowed, resolver, policy)


def test_type_alias_dynamic_imports_are_lazy_full_graph_edges() -> None:
    source = (
        "type Alias = load('pkg.lazy')\nfrom importlib import import_module as load\n"
    )
    tree = ast.parse(source)
    full = set(
        _source_import_scan._collect_imports(
            tree,
            module_name="pkg.entry",
            import_scan_mode="full",
        )
    )
    module_init = set(
        _source_import_scan._collect_imports(
            tree,
            module_name="pkg.entry",
            import_scan_mode="module_init",
        )
    )

    assert {"typing", "pkg.lazy"} <= full
    assert "typing" in module_init
    assert "pkg.lazy" not in module_init


@pytest.mark.parametrize(
    "source",
    (
        "for item in iterable:\n    pass\nfrom .child import value\n",
        "def decorate(func):\n"
        "    global __package__\n"
        "    __package__ = 'other'\n"
        "    return func\n"
        "@decorate\n"
        "def f():\n"
        "    pass\n"
        "from .child import value\n",
    ),
)
def test_python_execution_effects_never_leave_a_stale_static_anchor(
    source: str,
) -> None:
    tree = ast.parse(source)
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(
            tree, module_name="pkg.entry", is_package=False
        )


@pytest.mark.parametrize(("target", "eager"), [("3.13", True), ("3.15", False)])
def test_annotation_execution_follows_the_target_annotation_model(
    target: str, eager: bool
) -> None:
    # An eager annotation (before 3.14) runs `mutate()` when `f` is defined,
    # so the package anchor is stale; PEP 649 defers it, and the anchor holds.
    source = (
        "def mutate():\n"
        "    global __package__\n"
        "    __package__ = 'other'\n"
        "def f(x: mutate()):\n"
        "    pass\n"
        "from .child import value\n"
    )
    scan = partial(
        _source_import_scan._collect_imports,
        ast.parse(source),
        module_name="pkg.entry",
        is_package=False,
        target_python=_parse_target_python_version(target),
    )
    if eager:
        with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
            scan()
    else:
        assert "pkg.child" in set(scan())


def test_deferred_function_graph_keeps_call_time_states_as_discovery_only() -> None:
    source = "def load():\n    from .child import value\n__package__ = 'other.pkg'\n"
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry", is_package=False
    )
    projection = _source_import_scan._collect_imports_for_graph(
        parsed_admission.tree,
        module_name="pkg.entry",
        is_package=False,
        purpose=_source_import_scan.SourceImportPurpose.INVENTORY,
        ast_digest_admission=parsed_admission,
    )
    assert projection.requires_runtime_package_anchor
    assert not projection.imports
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(ast.parse(source), module_name="pkg.entry")
    assert set(projection.dynamic_relative_import_candidates) == {
        "pkg.child",
        "pkg.child.value",
        "other.pkg.child",
        "other.pkg.child.value",
    }


def test_deferred_explicit_package_store_keeps_successful_graph_root() -> None:
    source = (
        "def f():\n"
        "    global __package__\n"
        "    __package__ = 'other'\n"
        "    from .child import value\n"
    )
    # Source-state possibilities remain graph candidates. A deferred activation
    # can replace its globals; no statement may promote them to execution facts.
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry", is_package=False
    )
    projection = _source_import_scan._collect_imports_for_graph(
        parsed_admission.tree,
        module_name="pkg.entry",
        is_package=False,
        purpose=_source_import_scan.SourceImportPurpose.INVENTORY,
        ast_digest_admission=parsed_admission,
    )
    assert projection.requires_runtime_package_anchor
    assert not projection.imports
    assert {"other.child", "other.child.value"} <= set(
        projection.dynamic_relative_import_candidates
    )
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(ast.parse(source), module_name="pkg.entry")


def test_modulespec_signature_and_parent_are_cpython_valid() -> None:

    for expression, expected in [
        ("ModuleSpec('a.b.entry', None)", StaticMetadataValue.known("a.b")),
        ("ModuleSpec('a.b', None, is_package=True)", StaticMetadataValue.known("a.b")),
        ("ModuleSpec('a.b', None, None, True)", INVALID_VALUE),
    ]:
        source = "from importlib.machinery import ModuleSpec\n" + expression + "\n"
        node = ast.parse(source).body[-1].value
        index = analyze_source_bindings(source)
        assert parse_module_spec_parent(node, index.call_fact(node)) == expected
        assert parse_module_spec_parent(node).kind == "unknown"


@pytest.mark.parametrize(
    "binding",
    [
        "ModuleSpec = dict\nclass Holder:\n    from importlib.machinery import ModuleSpec\n",
        "from importlib.machinery import ModuleSpec\nModuleSpec = dict\n",
    ],
)
def test_modulespec_name_never_overrides_canonical_callee_identity(
    binding: str,
) -> None:
    tree, context, flow = _contexts_for(
        "__package__ = None\n__spec__ = None\n"
        + binding
        + "__spec__ = ModuleSpec(name='foreign.leaf', loader=None)\n"
        + "from .child import value\n"
    )
    states = flow.states_for(tree.body[-1])
    assert states
    assert all(
        resolve_relative_import("child", 1, context.with_state(state)).module is None
        for state in states
    )


@pytest.mark.parametrize(
    "binding, callee",
    [
        ("from importlib.machinery import ModuleSpec as Factory", "Factory"),
        ("import importlib.machinery as machinery", "machinery.ModuleSpec"),
    ],
)
def test_modulespec_parent_proof_follows_identity_through_aliases(binding, callee):
    tree, context, flow = _contexts_for(
        binding
        + "\n__package__ = None\n"
        + f"__spec__ = {callee}('foreign.leaf', None)\nfrom .child import value\n"
    )
    assert {
        resolve_relative_import("child", 1, context.with_state(state)).module
        for state in flow.states_for(tree.body[-1])
    } == {"foreign.child"}


def test_import_module_explicit_package_never_uses_current_fallback() -> None:
    context = ModuleImportContext("pkg.entry", False)
    missing = project_static_import_request(
        StaticImportRequest.import_module(".child", NONE_VALUE), context
    )
    assert missing.modules == ()
    assert missing.error == "no_parent"
    absolute = project_static_import_request(
        StaticImportRequest.import_module("child", INVALID_VALUE), context
    )
    assert absolute.modules == ("child",)
    assert absolute.error is None


def test_dunder_import_requires_its_own_globals_context() -> None:
    context = ModuleImportContext("pkg.entry", False)
    missing = project_static_import_request(
        StaticImportRequest("dunder_import", "child", level=1), context
    )
    assert missing.error == "missing_globals"
    globals_state = ModuleImportState(
        StaticMetadataValue.known("other.pkg"),
        NONE_VALUE,
        StaticMetadataValue.known("ignored"),
        False,
    )
    resolved = project_static_import_request(
        StaticImportRequest(
            "dunder_import",
            "child",
            level=True,
            fromlist=("name",),
            globals_state=globals_state,
            globals_were_supplied=True,
        ),
        context,
    )
    assert resolved.modules == ("other.pkg.child", "other.pkg.child.name")


def test_dunder_globals_dict_unpack_respects_order_and_unknown_overwrite() -> None:
    context = ModuleImportContext("pkg.entry", False)
    known_overlay = ast.parse(
        "{'__package__': 'a', **{'__package__': 'b'}}", mode="eval"
    ).body
    state = dunder_globals_state_from_expression(known_overlay, context)
    assert state is not None
    assert state.package == StaticMetadataValue.known("b")

    unknown_overlay = ast.parse("{'__package__': 'a', **dynamic}", mode="eval").body
    state = dunder_globals_state_from_expression(unknown_overlay, context)
    assert state is not None
    assert state.package.kind == "unknown"


@pytest.mark.parametrize(
    "preamble,callee,arguments,expected",
    [
        ("", "__import__", "", set()),
        (
            "from builtins import __import__ as load\n",
            "load",
            "unknown=1",
            {"builtins", "builtins.__import__"},
        ),
        (
            "import importlib\n",
            "importlib.import_module",
            "'unbundled.binding_target', name='duplicate'",
            {"importlib"},
        ),
        (
            "from importlib import import_module as load\n",
            "load",
            "'unbundled.binding_target', None, None",
            {"importlib", "importlib.import_module"},
        ),
        (
            "import importlib.util\n",
            "importlib.util.find_spec",
            "'unbundled.binding_target', unexpected=1",
            {"importlib.util"},
        ),
    ],
)
def test_invalid_import_call_binding_is_left_for_runtime(
    tmp_path: Path,
    preamble: str,
    callee: str,
    expected: set[str],
    arguments: str,
) -> None:
    source = preamble + (
        f"try:\n    {callee}({arguments})\nexcept TypeError:\n    pass\n"
    )
    path = tmp_path / "entry.py"
    path.write_text(source, encoding="utf-8")
    assert set(_source_import_scan._collect_imports(ast.parse(source))) == expected
    assert (
        local_import_targets(
            path,
            LocalPythonModuleResolver((tmp_path,)),
            PythonImportPolicy(False, True, True),
        )
        == expected
    )


@pytest.mark.parametrize(
    "preamble,callee",
    [("", "__import__"), ("import importlib\n", "importlib.import_module")],
)
def test_invalid_import_call_still_collects_argument_imports(
    tmp_path: Path, preamble: str, callee: str
) -> None:
    source = preamble + (
        "try:\n"
        f"    {callee}(__import__('argument_dependency'), unexpected=True)\n"
        "except TypeError:\n    pass\n"
    )
    path = tmp_path / "entry.py"
    path.write_text(source, encoding="utf-8")
    assert "argument_dependency" in _source_import_scan._collect_imports(
        ast.parse(source)
    )
    assert "argument_dependency" in local_import_targets(
        path,
        LocalPythonModuleResolver((tmp_path,)),
        PythonImportPolicy(False, True, True),
    )


@pytest.mark.parametrize(
    "preamble,callee",
    [("", "__import__"), ("import importlib\n", "importlib.import_module")],
)
@pytest.mark.parametrize("arguments", ["*args", "'target', **kwargs"])
def test_unknown_import_argument_expansion_stays_fail_closed(
    tmp_path: Path, preamble: str, callee: str, arguments: str
) -> None:
    source = preamble + (
        f"def deferred(args, kwargs):\n    return {callee}({arguments})\n"
    )
    path = tmp_path / "entry.py"
    path.write_text(source, encoding="utf-8")
    with pytest.raises(
        ValueError, match="argument expansion requires runtime import custody"
    ):
        _source_import_scan._collect_imports(ast.parse(source))
    with pytest.raises(ValueError, match="argument expansion requires a manifest"):
        local_import_targets(
            path,
            LocalPythonModuleResolver((tmp_path,)),
            PythonImportPolicy(False, True, True),
        )
    assert "manifest_target" in local_import_targets(
        path,
        LocalPythonModuleResolver((tmp_path,)),
        PythonImportPolicy(False, True, True),
        expected_nonliteral_dynamic_imports=1,
        nonliteral_dynamic_import_targets=("manifest_target",),
    )


@pytest.mark.parametrize("kind", ["dunder_import", "import_module"])
@pytest.mark.parametrize(
    "arguments",
    ["*args, unexpected=1", "*args, 'first', name='duplicate'"],
)
def test_import_expansion_does_not_hide_proven_binding_failure(
    kind: python_imports.ImportOperationKind, arguments: str
) -> None:
    call = cast(ast.Call, ast.parse(f"load({arguments})", mode="eval").body)
    assert (
        python_imports.bind_static_import_call_arguments(
            call,
            IMPORT_CALLABLES_BY_TARGET[
                "importlib.import_module" if kind == "import_module" else "__import__"
            ],
        )
        is None
    )


@pytest.mark.parametrize("kind", ["dunder_import", "import_module"])
def test_import_expansion_retains_only_fixed_parameter_positions(
    kind: python_imports.ImportOperationKind,
) -> None:
    keyword = "package" if kind == "import_module" else "level"
    call = cast(
        ast.Call,
        ast.parse(f"load(*args, 'later', {keyword}=1)", mode="eval").body,
    )
    binding = python_imports.bind_static_import_call_arguments(
        call,
        IMPORT_CALLABLES_BY_TARGET[
            "importlib.import_module" if kind == "import_module" else "__import__"
        ],
    )
    assert binding is not None and binding.requires_runtime_binding
    assert binding.name is None
    assert getattr(binding, keyword) is call.keywords[0].value


def test_absolute_import_module_ignores_dynamic_package(tmp_path: Path) -> None:
    source = (
        "from importlib import import_module\nimport_module('pkg.child', object())\n"
    )
    path = tmp_path / "entry.py"
    path.write_text(source, encoding="utf-8")
    expected = {"importlib", "importlib.import_module", "pkg.child"}
    assert set(_source_import_scan._collect_imports(ast.parse(source))) == expected
    assert (
        local_import_targets(
            path,
            LocalPythonModuleResolver((tmp_path,)),
            PythonImportPolicy(False, True, True),
        )
        == expected
    )


@pytest.mark.usefixtures("host_syntax_facts")
@pytest.mark.parametrize("statement", ["import", "lazy import"])
@pytest.mark.parametrize("statements_only", [False, True])
def test_package_support_attests_parents_and_their_imports(
    tmp_path: Path, statement: str, statements_only: bool
) -> None:
    package = tmp_path / "pkg"
    nested = package / "sub"
    nested.mkdir(parents=True)
    (package / "__init__.py").touch()
    (package / "loader.py").write_text(f"{statement} pkg.sub.leaf\n", encoding="utf-8")
    (nested / "leaf.py").touch()
    parent = nested / "__init__.py"
    (package / "side.py").write_text("import pkg.loader\n", encoding="utf-8")
    (package / "other.py").touch()

    def seal() -> dict[str, str]:
        sources = extension_support.PackageSupportSources(
            _parse_target_python_version("3.15"), statements_only=statements_only
        )
        errors: list[str] = []
        support = sources.closure(
            source_root=tmp_path, package="pkg", roots={"pkg.loader"}, errors=errors
        )
        assert not errors
        assert not {"pkg", "pkg.sub"} & support.imports
        assert {"pkg.loader", "pkg.sub.leaf"} <= support.imports
        return {entry.rel_path: entry.sha256 for entry in support.files}

    parent.write_text("import pkg.side\n", encoding="utf-8")
    first = seal()
    common = {
        "pkg/__init__.py",
        "pkg/loader.py",
        "pkg/sub/__init__.py",
        "pkg/sub/leaf.py",
    }
    assert first.keys() == common | {"pkg/side.py"}
    parent.write_text("import pkg.other\n", encoding="utf-8")
    second = seal()
    assert second.keys() == common | {"pkg/other.py"}
    assert first["pkg/sub/__init__.py"] != second["pkg/sub/__init__.py"]


@pytest.mark.usefixtures("host_syntax_facts")
@pytest.mark.parametrize("statements_only", [False, True])
def test_native_support_uses_the_package_at_class_definition(
    tmp_path: Path, statements_only: bool
) -> None:
    package = tmp_path / "pkg"
    (package / "sub").mkdir(parents=True)
    for child in ("__init__.py", "helper.py", "sub/__init__.py", "sub/helper.py"):
        (package / child).touch()
    (package / "sub/__init__.py").write_text("__all__ = ['helper']\n", encoding="utf-8")
    provider = package / "provider.py"
    setup = "__package__ = 'pkg.sub'\n"
    body = "class C:\n    from . import helper\n"
    direct, nested = "pkg/helper.py", "pkg/sub/helper.py"
    call = "from importlib import import_module\nclass C:\n"
    read = "    x = import_module('.helper', __package__)\n"
    for code, expected in (
        (setup + body, {nested}),
        (body + setup, {direct}),
        ("if cond: " + setup + "else: __package__ = None\n" + body, {direct, nested}),
        ("class P:\n    global __package__\n    " + setup + body, {nested}),
        (
            "__import__('helper', globals(), locals(), (), 1)\n",
            set() if statements_only else {direct},
        ),
        (
            "__import__('helper', {'__package__':'pkg.sub'}, level=1)\n",
            set() if statements_only else {nested},
        ),
        (
            setup
            + "class C:\n    x = [__import__('helper', globals(), level=1) for _ in (0,)]\n",
            set() if statements_only else {nested},
        ),
        (
            "from importlib import import_module\n"
            "name = '.helper' if cond else supplied()\n"
            "import_module(name, 'pkg.sub')\n"
            "name = 'pkg.helper'\n",
            set() if statements_only else {nested},
        ),
        (
            "name = supplied() if cond else 'helper'\n"
            "__import__(name, {'__package__': 'pkg'}, level=1)\n",
            set() if statements_only else {direct},
        ),
        (
            "__import__('pkg.sub', fromlist=(other, 'helper'))\n",
            set() if statements_only else {nested},
        ),
        ("if flag: __package__ = 'pkg.sub'\nfrom . import *\n", {nested}),
        ("import pkg.sub\n", set()),
        (
            "class C(metaclass=Meta):\n    from builtins import __import__ as load\n"
            "    if flag: load = unknown()\n    load('pkg.sub', fromlist=('*',))\n",
            set() if statements_only else {nested},
        ),
        ("from pkg.sub import *\n", {nested}),
        (
            "__import__('pkg.sub', fromlist=('*', other), level=0, **opts)\n",
            set() if statements_only else {nested},
        ),
        (
            "import pkg.sub\n__import__('pkg.sub', fromlist=('*', other))\n",
            set() if statements_only else {nested},
        ),
        (call + read, set() if statements_only else {direct}),
        (call + "    " + setup + read, set() if statements_only else {nested}),
    ):
        provider.write_text(code, encoding="utf-8")
        sources = extension_support.PackageSupportSources(
            _parse_target_python_version("3.12"), statements_only=statements_only
        )
        errors: list[str] = []
        support = sources.closure(
            source_root=tmp_path, package="pkg", roots={"pkg.provider"}, errors=errors
        )
        assert not errors
        assert {
            f.rel_path for f in support.files if f.rel_path.endswith("/helper.py")
        } == expected, code


@pytest.mark.parametrize("child", ["child.py", "child/__init__.py"])
def test_stdlib_and_extension_support_share_package_resolution(
    tmp_path: Path, child: str
) -> None:
    package = tmp_path / "pkg"
    package.mkdir()
    initializer = package / "__init__.py"
    initializer.write_text(
        "from . import child\nfrom importlib import import_module\n"
        "import_module('pkg.dynamic')\ndef f(): import pkg.late\n",
        encoding="utf-8",
    )
    for module in ("dynamic", "late"):
        (package / f"{module}.py").touch()
    (package / "child.py").write_text("VALUE = 1\n", encoding="utf-8")
    if child != "child.py":
        (package / "child").mkdir()
        (package / child).touch()
    evidence = stdlib_intrinsic_policy.stdlib_module_import_evidence(
        "pkg",
        initializer,
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
    )
    assert "pkg.child" in evidence.proven_modules and not evidence.unresolved_sites
    errors: list[str] = []
    files = extension_support.module_attr_support_files(
        [],
        field_name="support_files",
        source_root=tmp_path,
        package="pkg",
        extension_module="pkg.native",
        callable_exports=[{"binding": "module_attr", "provider_module": "pkg"}],
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
        errors=errors,
    )
    assert not errors
    assert {file.rel_path for file in files} == {"pkg/__init__.py", f"pkg/{child}"}


def test_expression_effect_projection_uses_generated_capability_lattice() -> None:
    closed = ast.parse("{'name': ('pkg.mod', None)}", mode="eval").body
    assert python_effects.expression_preserves_import_state(closed)

    opaque_call = ast.parse("callback()", mode="eval").body
    assert not python_effects.expression_preserves_import_state(opaque_call)
    assert python_effects.expression_may_execute_python(opaque_call)

    # A spelling-only expression query cannot inherit ModuleSpec purity.
    module_spec = ast.parse("ModuleSpec('pkg.mod', None)", mode="eval").body
    assert not python_effects.expression_preserves_import_state(module_spec)
    assert python_effects.expression_may_execute_python(module_spec)

    descriptor_read = ast.parse("owner.value", mode="eval").body
    assert not python_effects.expression_preserves_import_state(descriptor_read)


def test_loader_state_is_explicit_not_an_unset_override() -> None:
    state = loader_module_import_state(ModuleImportContext("pkg.entry", False))
    assert state.package == StaticMetadataValue.known("pkg")
    assert state.spec_parent == StaticMetadataValue.known("pkg")
    assert state.name == StaticMetadataValue.known("pkg.entry")
    assert state.has_path is False


def test_script_and_module_execution_have_distinct_loader_metadata() -> None:
    script = loader_module_import_state(
        ModuleImportContext("__main__", False, execution_kind="script")
    )
    assert script.package == NONE_VALUE
    assert script.spec_parent == NONE_VALUE
    assert script.name == StaticMetadataValue.known("__main__")

    as_module = loader_module_import_state(
        ModuleImportContext(
            "__main__",
            False,
            spec_name="pkg.entry",
            execution_kind="module",
        )
    )
    assert as_module.package == StaticMetadataValue.known("pkg")
    assert as_module.spec_parent == StaticMetadataValue.known("pkg")


def _known_completion_packages(
    flow: python_imports.ModuleImportFlow,
    node: ast.AST,
) -> set[str]:
    return {
        state.package.value
        for state in flow.states_for(node)
        if state.package.kind == "known" and state.package.value is not None
    }


@pytest.mark.parametrize("header", ["if predicate():", "while predicate():"])
def test_import_completion_preserves_header_exceptions_beside_body_raises(
    header: str,
) -> None:
    source = (
        "__package__ = 'outer'\n"
        "try:\n"
        f"    {header}\n"
        "        __package__ = 'inner'\n"
        "        raise RuntimeError()\n"
        "except:\n"
        "    from .child import value\n"
    )
    tree, _context, flow = _contexts_for(source)
    request = next(node for node in ast.walk(tree) if isinstance(node, ast.ImportFrom))
    assert "outer" in _known_completion_packages(flow, request)
    assert any(state.package.kind == "unknown" for state in flow.states_for(request))
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(tree, module_name="pkg.entry")


def test_import_completion_exception_before_assignment_keeps_prior_metadata() -> None:
    tree, _context, flow = _contexts_for(
        "try:\n    __package__ = 1 / 0\nexcept:\n    from .child import value\n"
    )
    request = next(node for node in ast.walk(tree) if isinstance(node, ast.ImportFrom))
    # RHS failure occurs before the package assignment commits.
    assert "pkg" in _known_completion_packages(flow, request)


@pytest.mark.parametrize("backedge", ["", "    continue\n"])
def test_import_completion_revisits_loop_import_sites_on_backedges(
    backedge: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import sys
    import types

    source = (
        "__package__ = 'first'\n"
        "while predicate():\n"
        "    from .child import value\n"
        "    __package__ = 'later'\n" + backedge
    )
    tree, _context, flow = _contexts_for(source, include_import_discovery=True)
    request = next(node for node in ast.walk(tree) if isinstance(node, ast.ImportFrom))
    candidates = {
        state.package.value
        for state in flow.source_states_for(request)
        if state.package.kind == "known"
    }
    assert {"first", "later"} <= candidates
    # An unknown predicate can replace metadata even on the first visit. The
    # backedge adds observations, never a proof for either lexical candidate.
    assert any(state.package.kind == "unknown" for state in flow.states_for(request))
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(tree, module_name="pkg.entry")

    package = types.ModuleType("callback_package")
    package.__path__ = []
    child = types.ModuleType("callback_package.child")
    child.value = "first runtime visit"
    monkeypatch.setitem(sys.modules, package.__name__, package)
    monkeypatch.setitem(sys.modules, child.__name__, child)
    namespace = {"__name__": "pkg.entry", "__spec__": None}
    visits = []

    def predicate():
        visits.append(namespace["__package__"])
        if len(visits) == 1:
            namespace["__package__"] = "callback_package"
            return True
        return False

    namespace["predicate"] = predicate
    exec(compile(source, "<loop-predicate-package-oracle>", "exec"), namespace)
    assert visits == ["first", "later"]
    assert namespace["value"] == "first runtime visit"


def test_import_completion_break_does_not_enter_loop_else() -> None:
    source = (
        "while True:\n"
        "    __package__ = 'broken'\n"
        "    break\n"
        "else:\n"
        "    __package__ = 'not_exhausted'\n"
        "from .child import value\n"
    )
    tree, _context, flow = _contexts_for(source)
    request = cast(ast.ImportFrom, tree.body[-1])
    assert _known_completion_packages(flow, request) == {"broken"}
    imports = set(_source_import_scan._collect_imports(tree, module_name="pkg.entry"))
    assert "broken.child" in imports
    assert "not_exhausted.child" not in imports


def test_opaque_metadata_replacement_discards_prior_source_candidate() -> None:
    tree, _context, flow = _contexts_for(
        "__package__ = 'stale'\n__package__ = dynamic\nfrom .child import value\n",
        include_import_discovery=True,
    )
    request = tree.body[-1]
    states = flow.source_states_for(request)
    assert states
    assert all(state.package.kind == "unknown" for state in states)
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(tree, module_name="pkg.entry")


def test_import_completion_try_star_keeps_pending_exception_provenance() -> None:
    source = (
        "try:\n"
        "    raise group\n"
        "except* ValueError:\n"
        "    __package__ = 'poison'\n"
        "    raise RuntimeError()\n"
        "except* TypeError:\n"
        "    pass\n"
        "from .child import value\n"
    )
    tree, _context, flow = _contexts_for(source)
    request = cast(ast.ImportFrom, tree.body[-1])
    # A subgroup path that wrote poison must still propagate its new exception,
    # even if a later except* handler completes normally.
    assert flow.states_for(request)
    assert "poison" not in _known_completion_packages(flow, request)
    # Unknown ExceptionGroup subclasses can change globals in split/derive.
    # No exact package anchor survives that protocol on the normal path.
    assert all(state.package.kind == "unknown" for state in flow.states_for(request))
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(tree, module_name="pkg.entry")


@pytest.mark.parametrize("owner", ["function", "class"])
def test_import_completion_local_walrus_does_not_write_module_metadata(
    owner: str,
) -> None:
    header = "def local():" if owner == "function" else "class Local:"
    source = (
        f"{header}\n    (__package__ := 'local_only')\n    from .child import value\n"
    )
    tree, _context, flow = _contexts_for(source)
    request = next(node for node in ast.walk(tree) if isinstance(node, ast.ImportFrom))
    assert _known_completion_packages(flow, request) == {"pkg"}
    projection = _source_import_scan._collect_imports_for_graph(
        tree,
        module_name="pkg.entry",
        ast_digest_admission=seeded_admission(source, tree, module_name="pkg.entry"),
        purpose=_source_import_scan.SourceImportPurpose.INVENTORY,
    )
    if owner == "function":
        assert projection.requires_runtime_package_anchor
        assert "pkg.child" in projection.dynamic_relative_import_candidates
        assert "pkg.child" not in projection.imports
    else:
        assert "pkg.child" in projection.imports
    assert "local_only.child" not in projection.imports
    assert "local_only.child" not in projection.dynamic_relative_import_candidates


@pytest.mark.parametrize(
    "write",
    [
        "globals()['__package__'] = 'other'",
        "globals().__setitem__('__package__', 'other')",
    ],
)
def test_import_completion_class_explicit_globals_write_needs_no_global_statement(
    write: str,
) -> None:
    source = f"class Local:\n    {write}\nfrom .child import value\n"
    tree, _context, flow = _contexts_for(source)
    request = cast(ast.ImportFrom, tree.body[-1])
    assert _known_completion_packages(flow, request) == {"other"}
    assert "other.child" in _source_import_scan._collect_imports(
        tree, module_name="pkg.entry"
    )


def test_import_completion_records_nested_import_call_after_prior_argument_write() -> (
    None
):
    source = "(__package__ := 'next', __import__('child', globals(), level=1))\n"
    tree, _context, flow = _contexts_for(source)
    request = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id == "__import__"
    )
    assert _known_completion_packages(flow, request) == {"next"}
    assert set(_source_import_scan._collect_imports(tree, module_name="pkg.entry")) == {
        "next.child"
    }


def test_import_completion_distinguishes_unobserved_from_explicitly_unreachable() -> (
    None
):
    tree, _context, flow = _contexts_for(
        "raise RuntimeError()\nimport sealed.unreachable\n"
    )
    dead = tree.body[-1]
    missing = ast.parse("import sealed.unobserved").body[0]
    ast.increment_lineno(missing, 100)
    assert python_imports.python_node_source_key(dead) in flow.states_by_node
    assert flow.states_for(dead) == ()
    assert python_imports.python_node_source_key(missing) not in flow.states_by_node
    assert flow.all_states
    assert flow.states_for(missing) == flow.all_states


def test_import_completion_marks_finally_after_divergence_unreachable() -> None:
    source = (
        "try:\n"
        "    while True:\n"
        "        pass\n"
        "finally:\n"
        "    import sealed.dead_finally\n"
    )
    tree, _context, flow = _contexts_for(source)
    request = next(node for node in ast.walk(tree) if isinstance(node, ast.Import))
    assert python_imports.python_node_source_key(request) in flow.states_by_node
    assert flow.states_for(request) == ()
    assert "sealed.dead_finally" not in _source_import_scan._collect_imports(
        tree, module_name="pkg.entry"
    )


@pytest.mark.parametrize(
    "terminal,reachable",
    [("return", False), ("raise RuntimeError()", True)],
)
def test_import_completion_with_only_suppresses_exception_successors(
    terminal: str,
    reachable: bool,
) -> None:
    source = (
        "def load():\n"
        "    with manager():\n"
        f"        {terminal}\n"
        "    import sealed.after_with\n"
    )
    tree, _context, flow = _contexts_for(source)
    request = next(node for node in ast.walk(tree) if isinstance(node, ast.Import))
    assert bool(flow.states_for(request)) is reachable
    imports = _source_import_scan._collect_imports(tree, module_name="pkg.entry")
    assert ("sealed.after_with" in imports) is reachable


@pytest.mark.parametrize(
    "tail",
    [
        "import sealed.dead_absolute\n",
        "from sealed.dead_from import member\n",
        "__import__('sealed.dead_builtin')\n",
    ],
)
def test_import_scanner_excludes_all_direct_import_dead_tails(tail: str) -> None:
    source = "raise RuntimeError()\n" + tail
    tree, _context, flow = _contexts_for(source)
    assert flow.states_for(tree.body[-1]) == ()
    assert _source_import_scan._collect_imports(tree, module_name="pkg.entry") == []


@pytest.mark.parametrize("dead_location", ["helper_body", "helper_call"])
def test_import_scanner_excludes_unreachable_helper_import_payloads(
    dead_location: str,
) -> None:
    source = (
        "def load(name):\n"
        "    return name\n"
        "    return __import__(name)\n"
        "load('sealed.dead_helper')\n"
        if dead_location == "helper_body"
        else "def load(name):\n"
        "    return __import__(name)\n"
        "raise RuntimeError()\n"
        "load('sealed.dead_helper')\n"
    )
    imports = _source_import_scan._collect_imports(
        ast.parse(source), module_name="pkg.entry"
    )
    assert "sealed.dead_helper" not in imports


@pytest.mark.parametrize("dead", [False, True])
@pytest.mark.parametrize("loader", ["spec", "run_path"])
def test_static_source_scanner_uses_completion_reachability(
    tmp_path: Path,
    dead: bool,
    loader: str,
) -> None:
    target = tmp_path / "target.py"
    target.write_text("VALUE = 1\n", encoding="utf-8")
    call = (
        f"importlib.util.spec_from_file_location('loaded_name', {str(target)!r})\n"
        if loader == "spec"
        else f"runpy.run_path({str(target)!r})\n"
    )
    source = (
        "import importlib.util\nimport runpy\n"
        + ("raise RuntimeError()\n" if dead else "")
        + call
    )
    requests = _source_import_scan._collect_static_source_execution_requests(
        ast.parse(source),
        is_package=False,
        module_name="pkg.entry",
    )
    assert len(requests) == (0 if dead else 1)
    if requests:
        assert requests[0].path == str(target)
        assert requests[0].module_name == ("loaded_name" if loader == "spec" else None)


@pytest.mark.parametrize("dead", [False, True])
@pytest.mark.parametrize(
    "call",
    [
        "__import__('sealed.runtime')",
        "importlib.import_module('sealed.runtime')",
        "importlib.util.find_spec('sealed.runtime')",
    ],
)
def test_runtime_protocol_scanner_uses_completion_reachability(
    dead: bool,
    call: str,
) -> None:
    # Code after a raise contributes nothing, its imports included.
    source = (
        ("raise RuntimeError()\n" if dead else "")
        + "import importlib\nimport importlib.util\n"
        + call
        + "\n"
    )
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry", is_package=False
    )
    assert _source_import_scan._collect_imports_for_graph(
        parsed_admission.tree,
        "pkg.entry",
        False,
        ast_digest_admission=parsed_admission,
    ).uses_runtime_import_protocol is (not dead)


@pytest.mark.parametrize("full", [False, True])
def test_selected_source_body_scan_does_not_revive_dead_body_imports(
    full: bool,
) -> None:
    source = (
        "class UserDict:\n"
        "    def copy(self):\n"
        "        return self\n"
        "        import sealed.dead_static_helper\n"
    )
    tree = ast.parse(source)
    owner = tree.body[0].body[0]
    from molt.compiler_analysis.python_source_keys import python_node_source_key

    imports = _source_import_scan._collect_imports(
        tree,
        module_name="collections",
        import_scan_mode="full" if full else "module_init",
        source_owner=None if full else python_node_source_key(owner),
    )
    assert "sealed.dead_static_helper" not in imports


def test_unobserved_deferred_lambda_import_is_not_treated_as_dead() -> None:
    source = "load = lambda: __import__('sealed.deferred_lambda')\n"
    tree, _context, flow = _contexts_for(source)
    request = next(node for node in ast.walk(tree) if isinstance(node, ast.Call))
    assert flow.states_for(request)
    assert "sealed.deferred_lambda" in _source_import_scan._collect_imports(
        tree, module_name="pkg.entry"
    )


@pytest.mark.parametrize(
    "statement,expected",
    [
        (
            "items[__import__('child', globals(), level=1)] = (__package__ := 'rhs')",
            "rhs",
        ),
        (
            "items[(__package__ := 'target', "
            "__import__('child', globals(), level=1))] += 0",
            "target",
        ),
        (
            "del items[(__package__ := 'deleted_index', __import__('child', globals(), level=1))]",
            "deleted_index",
        ),
    ],
)
def test_import_completion_assignment_family_evaluates_target_expressions_in_order(
    statement: str,
    expected: str,
) -> None:
    tree, _context, flow = _contexts_for(statement + "\n")
    request = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.ImportFrom)
        or (
            isinstance(node, ast.Call)
            and isinstance(node.func, ast.Name)
            and node.func.id == "__import__"
        )
    )
    assert _known_completion_packages(flow, request) == {expected}
    imports = _source_import_scan._collect_imports(tree, module_name="pkg.entry")
    assert f"{expected}.child" in imports
    assert "pkg.child" not in imports


@pytest.mark.parametrize(
    "target",
    ["items[(__package__ := 'target')]", "items.attribute"],
)
@pytest.mark.parametrize("namespace", ["globals()", "{'__package__': __package__}"])
def test_augmented_target_getter_requires_runtime_import_metadata(
    target: str, namespace: str
) -> None:
    # Retain the original failing subscript source verbatim. Its getter runs
    # after the target walrus and before either RHS namespace expression.
    source = f"{target} += __import__('child', {namespace}, level=1)\n"
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(ast.parse(source), module_name="pkg.entry")


@pytest.mark.parametrize("read", ["items.attribute", "items['index']"])
@pytest.mark.parametrize("placement", ["before_request", "nested_target_owner"])
def test_member_read_callback_metadata_reaches_every_following_operand(
    read: str, placement: str
) -> None:
    request = "__import__('child', {'__package__': __package__}, level=1)"
    source = (
        f"{read}\n{request}\n"
        if placement == "before_request"
        else f"{read}[{request}] = 0\n"
    )
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(
            ast.parse("__package__ = 'target'\n" + source), module_name="pkg.entry"
        )


@pytest.mark.parametrize("target", ["sys.modules", "sys.modules[__name__]"])
def test_canonical_callback_free_target_read_preserves_import_metadata(
    target: str,
) -> None:
    source = (
        "import sys\n__package__ = 'target'\n"
        f"{target} += __import__('child', globals(), level=1)\n"
    )
    imports = _source_import_scan._collect_imports(
        ast.parse(source), module_name="pkg.entry"
    )
    assert "target.child" in imports
    assert "pkg.child" not in imports


@pytest.mark.parametrize("target", ["items['index']", "items.attribute"])
def test_augmented_getter_does_not_erase_explicit_foreign_package(
    target: str,
) -> None:
    source = (
        f"{target} += __import__('child', {{'__package__': 'explicit'}}, level=1)\n"
    )
    imports = _source_import_scan._collect_imports(
        ast.parse(source), module_name="pkg.entry"
    )
    assert "explicit.child" in imports
    assert "pkg.child" not in imports


@pytest.mark.parametrize("target_kind", ["subscript", "attribute"])
@pytest.mark.parametrize(
    "namespace_expression", ["globals()", "{'__package__': __package__}"]
)
@pytest.mark.parametrize("mutation", ["package", "globals"])
def test_cpython_augmented_getter_precedes_import_namespace_operand(
    monkeypatch: pytest.MonkeyPatch,
    target_kind: str,
    namespace_expression: str,
    mutation: str,
) -> None:
    import sys
    from types import ModuleType

    callback_package = "_molt_target_getter_oracle"
    children = {}
    for name in ("target", callback_package):
        package = ModuleType(name)
        package.__path__ = []
        child = ModuleType(name + ".child")
        monkeypatch.setitem(sys.modules, name, package)
        monkeypatch.setitem(sys.modules, child.__name__, child)
        children[name] = child
    namespace: dict[str, object] = {"__package__": "target"}
    events: list[tuple[object, ...]] = []
    expected_package = (
        callback_package
        if mutation == "package" or namespace_expression == "globals()"
        else "target"
    )

    class Value:
        def __iadd__(self, operand):
            # The operand is a module returned by CPython's real __import__.
            assert operand is children[expected_package]
            events.append(("iadd", operand.__name__))
            return self

    value = Value()

    class Items:
        def read(self, key):
            events.append(("get", key, namespace["__package__"]))
            if mutation == "package":
                namespace["__package__"] = callback_package
            else:
                namespace["globals"] = lambda: {"__package__": callback_package}
            # Rebinding the receiver must not redirect augmented writeback.
            namespace["items"] = object()
            return value

        def write(self, key, assigned):
            assert assigned is value
            events.append(("set", key))

        def __getitem__(self, key):
            return self.read(key)

        def __setitem__(self, key, assigned):
            self.write(key, assigned)

        @property
        def attribute(self):
            return self.read("attribute")

        @attribute.setter
        def attribute(self, assigned):
            self.write("attribute", assigned)

    namespace["items"] = Items()
    target = (
        "items[(__package__ := 'target')]"
        if target_kind == "subscript"
        else "items.attribute"
    )
    source = f"{target} += __import__('child', {namespace_expression}, level=1)\n"
    exec(compile(source, "<augmented-target-oracle>", "exec"), namespace)
    key = "target" if target_kind == "subscript" else "attribute"
    assert events == [
        ("get", key, "target"),
        ("iadd", expected_package + ".child"),
        ("set", key),
    ]


@pytest.mark.parametrize("kind", ["assignment", "delete", "annotation"])
def test_cpython_non_read_target_callbacks_follow_target_operands(
    monkeypatch: pytest.MonkeyPatch, kind: str
) -> None:
    import sys
    from types import ModuleType

    package = ModuleType("_molt_target_operand_oracle")
    package.__path__ = []
    child = ModuleType(package.__name__ + ".child")
    monkeypatch.setitem(sys.modules, package.__name__, package)
    monkeypatch.setitem(sys.modules, child.__name__, child)
    namespace: dict[str, object] = {"__package__": "unavailable.before_target"}
    events = []

    class Items:
        def __getitem__(self, key):
            raise AssertionError("this target family does not read the member")

        def __setitem__(self, key, assigned):
            assert key is child and assigned == package.__name__
            events.append(("set", namespace["__package__"]))
            namespace["__package__"] = "after_set"

        def __delitem__(self, key):
            assert key == (package.__name__, child)
            events.append(("delete", namespace["__package__"]))
            namespace["__package__"] = "after_delete"

    namespace["items"] = Items()
    package_store = f"(__package__ := {package.__name__!r})"
    import_call = "__import__('child', globals(), level=1)"
    if kind == "assignment":
        source = f"items[{import_call}] = {package_store}\n"
        expected = [("set", package.__name__)]
    elif kind == "delete":
        source = f"del items[({package_store}, {import_call})]\n"
        expected = [("delete", package.__name__)]
    else:
        source = f"from __future__ import annotations\nitems[{package_store}]: None\n"
        expected = []
    exec(compile(source, "<target-operand-oracle>", "exec"), namespace)
    assert events == expected
    assert (
        namespace["__package__"]
        == {
            "assignment": "after_set",
            "delete": "after_delete",
            "annotation": package.__name__,
        }[kind]
    )


def _metadata_borrowing_consumer(
    source: str,
    consumer: str,
    target_python: tuple[int, int],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> set[str]:
    from molt.compiler_analysis.python_binding_flow import PythonBindingPolicy
    from molt.target_python import TargetPythonVersion

    if consumer == "scanner":
        return set(
            _source_import_scan._collect_imports(
                ast.parse(source),
                module_name="pkg.entry",
                target_python=TargetPythonVersion(*target_python, 0),
            )
        )
    package = tmp_path / "pkg"
    package.mkdir(exist_ok=True)
    (package / "__init__.py").write_text("", encoding="utf-8")
    path = package / "entry.py"
    path.write_text(source, encoding="utf-8")
    monkeypatch.setattr(
        python_import_resolution,
        "_local_import_binding_policy",
        lambda: PythonBindingPolicy(target_python=target_python),
    )
    return local_import_targets(
        path,
        LocalPythonModuleResolver((tmp_path,)),
        PythonImportPolicy(False, True, True),
    )


@pytest.mark.parametrize("target_python", [(3, 12), (3, 13)])
@pytest.mark.parametrize("consumer", ["scanner", "strict_local"])
@pytest.mark.parametrize(
    "source",
    [
        "__import__('child', globals(), items[(__package__ := 'x')], [], 1)\n",
        "__package__ = 'x'\nitems.attribute\n"
        "__import__('child', {'__package__': __package__}, level=1)\n",
        "import importlib\n__package__ = 'x'\nitems.attribute\n"
        "importlib.import_module('.child', __package__)\n",
        # No metadata writes: binding flow can use its invariant import-flow path.
        "items.attribute\n__import__('child', {'__package__': __package__}, level=1)\n",
        "value + 1\n__import__('child', {'__package__': __package__}, level=1)\n",
        "if value:\n    pass\n"
        "__import__('child', {'__package__': __package__}, level=1)\n",
        "items.attribute\n"
        "__import__('child', {'__package__': None, '__name__': __name__}, level=1)\n",
        # A later clean write cannot change the already-captured loader value.
        "__import__('child', {'__package__': __package__}, (__package__ := 'later'), [], 1)\n",
    ],
)
def test_import_consumers_reject_unclean_or_replaced_metadata_borrowing(
    target_python,
    consumer,
    source,
    tmp_path,
    monkeypatch,
) -> None:
    with pytest.raises(ValueError):
        _metadata_borrowing_consumer(
            source,
            consumer,
            target_python,
            tmp_path,
            monkeypatch,
        )


@pytest.mark.parametrize("target_python", [(3, 12), (3, 13)])
@pytest.mark.parametrize("consumer", ["scanner", "strict_local"])
@pytest.mark.parametrize(
    "source,expected",
    [
        ("__import__('child', globals(), level=1)\n", "pkg.child"),
        ("__import__('child', {'__package__': __package__}, level=1)\n", "pkg.child"),
        (
            "import importlib\nimportlib.import_module('.child', __package__)\n",
            "pkg.child",
        ),
        (
            "import sys\n__package__ = 'x'\n"
            "sys.modules += __import__('child', globals(), level=1)\n",
            "x.child",
        ),
        (
            "[(__package__ := 'x')].append += __import__('child', globals(), level=1)\n",
            "x.child",
        ),
        (
            "{(__package__ := 'x'): 0}.get += __import__('child', globals(), level=1)\n",
            "x.child",
        ),
        (
            "[(__package__ := 'x')][0] += __import__('child', globals(), level=1)\n",
            "x.child",
        ),
        (
            "factory = lambda token=(__package__ := 'x'): None\n"
            "__import__('child', globals(), level=1)\n",
            "x.child",
        ),
        (
            "__import__('child', {'__package__': 'explicit'}, items[0], [], 1)\n",
            "explicit.child",
        ),
        (
            "import importlib\nitems.attribute\n"
            "importlib.import_module('.child', 'explicit')\n",
            "explicit.child",
        ),
        (
            "__package__ = 'early'\n"
            "__import__('child', {'__package__': __package__}, (__package__ := 'later'), [], 1)\n",
            "early.child",
        ),
    ],
)
def test_import_consumers_preserve_clean_borrows_and_captured_scalar_values(
    target_python,
    consumer,
    source,
    expected,
    tmp_path,
    monkeypatch,
) -> None:
    assert expected in _metadata_borrowing_consumer(
        source,
        consumer,
        target_python,
        tmp_path,
        monkeypatch,
    )


@pytest.mark.parametrize(
    "target",
    [
        "[(__package__ := 'x')].append",
        "{(__package__ := 'x'): 0}.get",
        "[(__package__ := 'x')][0]",
    ],
)
def test_cpython_temporary_augassign_import_precedes_operator_failure(
    target, monkeypatch
):
    import builtins
    import sys
    import types

    package = types.ModuleType("x")
    package.__path__ = []
    child = types.ModuleType("x.child")
    monkeypatch.setitem(sys.modules, "x", package)
    monkeypatch.setitem(sys.modules, "x.child", child)
    events = []

    def observed_import(name, globals=None, locals=None, fromlist=(), level=0):
        events.append((name, globals["__package__"], level))
        return builtins.__import__(name, globals, locals, fromlist, level)

    namespace = {
        "__builtins__": {**vars(builtins), "__import__": observed_import},
        "__name__": "pkg.entry",
        "__package__": "pkg",
        "__spec__": None,
    }
    source = f"{target} += __import__('child', globals(), level=1)\n"
    with pytest.raises(TypeError):
        exec(compile(source, "<temporary-augassign-import-oracle>", "exec"), namespace)
    assert events == [("child", "x", 1)]


@pytest.mark.parametrize(
    "source",
    [
        "__import__('child', globals(), items[(__package__ := 'x')], [], 1)\n",
        "items.attribute\n__import__('child', {'__package__': __package__}, level=1)\n",
        "import importlib\nitems.attribute\nimportlib.import_module('.child', __package__)\n",
    ],
)
def test_unclean_metadata_keeps_lexical_discovery_without_semantic_admission(source):
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry"
    )
    projection = _source_import_scan._collect_imports_for_graph(
        parsed_admission.tree,
        module_name="pkg.entry",
        ast_digest_admission=parsed_admission,
    )
    assert projection.requires_runtime_package_anchor
    assert "pkg.child" in projection.dynamic_relative_import_candidates
    assert "pkg.child" not in projection.imports
    assert "x.child" not in projection.imports


@pytest.mark.parametrize("form", ["captured_globals", "explicit_dict", "import_module"])
def test_cpython_import_reads_namespace_at_the_actual_execution_point(
    monkeypatch: pytest.MonkeyPatch,
    form: str,
) -> None:
    import importlib
    import sys
    from types import ModuleType

    package = ModuleType("_molt_metadata_execution_oracle")
    package.__path__ = []
    child = ModuleType(package.__name__ + ".child")
    monkeypatch.setitem(sys.modules, package.__name__, package)
    monkeypatch.setitem(sys.modules, child.__name__, child)
    namespace = {"__package__": "unavailable.initial", "importlib": importlib}
    events = []

    class Items:
        def __getitem__(self, key):
            events.append(("get", key, namespace["__package__"]))
            namespace["__package__"] = package.__name__
            return None

        @property
        def attribute(self):
            return self["attribute"]

    namespace["items"] = Items()
    if form == "captured_globals":
        source = "result = __import__('child', globals(), items[(__package__ := 'x')], [], 1)"
        expected_event = ("get", "x", "x")
    elif form == "explicit_dict":
        source = "items.attribute\nresult = __import__('child', {'__package__': __package__}, level=1)"
        expected_event = ("get", "attribute", "unavailable.initial")
    else:
        source = (
            "items.attribute\nresult = importlib.import_module('.child', __package__)"
        )
        expected_event = ("get", "attribute", "unavailable.initial")
    exec(compile(source, "<metadata-execution-oracle>", "exec"), namespace)
    assert namespace["result"] is child
    assert events == [expected_event]


@pytest.mark.parametrize("target_python", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize("future_annotations", [False, True])
def test_import_completion_annotation_order_respects_version_and_future_policy(
    target_python: tuple[int, int],
    future_annotations: bool,
) -> None:
    source = (
        ("from __future__ import annotations\n" if future_annotations else "")
        + "items[(__package__ := 'target')]: "
        "globals().__setitem__('__package__', 'annotation')\n"
        "from .child import value\n"
    )
    tree = ast.parse(source)
    context = ModuleImportContext("pkg.entry", False, target_python=target_python)
    flow = analyze_module_import_flow(tree, context)
    request = cast(ast.ImportFrom, tree.body[-1])
    # A non-simple target is evaluated even without an assigned value. Its
    # annotation follows on eager versions, but cannot mutate module-init state
    # under future-string or Python 3.14 deferred annotation semantics.
    expected = (
        "annotation" if target_python < (3, 14) and not future_annotations else "target"
    )
    assert _known_completion_packages(flow, request) == {expected}
    assert {state.package.value for state in flow.final_states} == {expected}


@pytest.mark.parametrize("target_python", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize("future_annotations", [False, True])
def test_import_completion_function_local_annotation_never_executes(
    target_python: tuple[int, int],
    future_annotations: bool,
) -> None:
    source = (
        ("from __future__ import annotations\n" if future_annotations else "")
        + "def local():\n"
        "    value: globals().__setitem__('__package__', 'annotation')\n"
        "    from .child import member\n"
    )
    tree = ast.parse(source)
    context = ModuleImportContext("pkg.entry", False, target_python=target_python)
    flow = analyze_module_import_flow(tree, context)
    request = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.ImportFrom) and node.level
    )
    assert _known_completion_packages(flow, request) == {"pkg"}


@pytest.mark.parametrize(
    "source,expected",
    [
        ("__import__('child', {'__package__': 'pkg'}, level=+1)\n", "pkg.child"),
        ("__import__('child', {'__package__': 'pkg'}, level=-(-1))\n", "pkg.child"),
        (
            "level = True\n__import__('child', {'__package__': 'pkg'}, level=level)\n",
            "pkg.child",
        ),
        ("children = None\n__import__('pkg.child', fromlist=children)\n", "pkg.child"),
    ],
)
def test_strict_local_imports_use_canonical_scalar_operand_results(
    tmp_path: Path,
    source: str,
    expected: str,
) -> None:
    path = tmp_path / "entry.py"
    path.write_text(source, encoding="utf-8")
    assert expected in local_import_targets(
        path,
        LocalPythonModuleResolver((tmp_path,)),
        PythonImportPolicy(False, True, True),
    )


@pytest.mark.parametrize(
    "source,error",
    [
        ("__import__('child', level=~0)\n", "negative __import__ level"),
        ("__import__('child', level=1.5)\n", "invalid __import__ level"),
        (
            "bad = -1\n__import__('child', {'__package__': bad}, level=1)\n",
            "invalid import package",
        ),
    ],
)
def test_strict_local_imports_preserve_known_scalar_errors(
    tmp_path: Path,
    source: str,
    error: str,
) -> None:
    path = tmp_path / "entry.py"
    path.write_text(source, encoding="utf-8")
    with pytest.raises(ValueError, match=error):
        local_import_targets(
            path,
            LocalPythonModuleResolver((tmp_path,)),
            PythonImportPolicy(False, True, True),
        )


@pytest.mark.parametrize("expression", ["-1", "+1.5", "~0"])
def test_current_metadata_assignment_uses_canonical_scalar_results(
    expression: str,
) -> None:
    tree, context, flow = _contexts_for(
        f"value = {expression}\n__package__ = value\nfrom . import child\n"
    )
    assert {
        resolve_relative_import("child", 1, context.with_state(state)).error
        for state in flow.states_for(tree.body[-1])
    } == {"invalid_package"}


@pytest.mark.parametrize(
    "source,expected",
    [
        ("loader = __import__ if flag else None\nloader('child')\n", True),
        ("loader = __import__\nloader = None\nloader('child')\n", False),
        ("def __import__(*args):\n    return None\n__import__('child')\n", False),
        ("def load(loader):\n    loader('child')\n", False),
        ("loader = __import__\nraise RuntimeError()\nloader('child')\n", False),
    ],
)
def test_runtime_protocol_detection_uses_canonical_possible_identity(
    source: str,
    expected: bool,
) -> None:
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry", is_package=False
    )
    assert (
        _source_import_scan._collect_imports_for_graph(
            parsed_admission.tree,
            "pkg.entry",
            False,
            ast_digest_admission=parsed_admission,
        ).uses_runtime_import_protocol
        is expected
    )


@pytest.mark.parametrize("target_python", [(3, 12), (3, 13)])
@pytest.mark.parametrize("consumer", ["scanner", "strict_local"])
@pytest.mark.parametrize(
    "source",
    [
        "__import__('child', {'__package__': __package__, '__name__': 'other.mod'}, globals().__delitem__('__package__'), [], 1)\n",
        "del __package__\n__import__('child', {'__package__': __package__, '__name__': 'other.mod'}, level=1)\n",
        "items.attribute\nfrom . import child\n",
        "items.attribute\n__import__('child', globals(), level=1)\n",
        "import importlib\nfrom . import sibling\nfrom . import child\n",
        "import importlib\nfrom . import sibling\nimportlib.import_module('.child', __package__)\n",
        "def load():\n    from . import child\n",
    ],
)
def test_import_consumers_require_pristine_borrows_and_statement_custody(
    target_python, consumer, source, tmp_path, monkeypatch
):
    with pytest.raises(ValueError):
        _metadata_borrowing_consumer(
            source, consumer, target_python, tmp_path, monkeypatch
        )


@pytest.mark.parametrize("prefix", ["", "__package__ = 'explicit'\n"])
@pytest.mark.parametrize("consumer", ["scanner", "strict_local"])
def test_pristine_relative_statement_preserves_normal_package_support(
    prefix, consumer, tmp_path, monkeypatch
):
    expected = "explicit.child" if prefix else "pkg.child"
    assert expected in _metadata_borrowing_consumer(
        prefix + "from . import child\n", consumer, (3, 12), tmp_path, monkeypatch
    )


def test_cpython_captured_loader_package_survives_later_argument_deletion(monkeypatch):
    import sys
    from types import ModuleType

    package = ModuleType("_molt_pristine_loader_oracle")
    package.__path__ = []
    child = ModuleType(package.__name__ + ".child")
    monkeypatch.setitem(sys.modules, package.__name__, package)
    monkeypatch.setitem(sys.modules, child.__name__, child)
    namespace = {
        "__package__": package.__name__,
        "__name__": package.__name__ + ".entry",
        # Make the NameError witness independent of metadata exposed by the
        # host builtins module. The import and globals calls remain CPython's.
        "__builtins__": {"__import__": __import__, "globals": globals},
    }
    exec(
        "result = __import__('child', {'__package__': __package__, '__name__': 'other.mod'}, globals().__delitem__('__package__'), [], 1)",
        namespace,
    )
    assert namespace["result"] is child
    assert "__package__" not in namespace
    with pytest.raises(NameError, match="__package__"):
        exec(
            "__import__('child', {'__package__': __package__, '__name__': 'other.mod'}, level=1)",
            namespace,
        )


@pytest.mark.parametrize("boundary", ["getter", "import", "opaque_call"])
@pytest.mark.parametrize("form", ["statement", "current_globals", "import_module"])
def test_cpython_callback_updates_statement_and_expression_imports_equally(
    tmp_path, monkeypatch, boundary, form
):
    import builtins
    import importlib
    import sys
    from types import ModuleType

    package = ModuleType("_molt_statement_metadata_oracle")
    package.__path__ = []
    child = ModuleType(package.__name__ + ".child")
    package.child = child
    monkeypatch.setitem(sys.modules, package.__name__, package)
    monkeypatch.setitem(sys.modules, child.__name__, child)
    namespace = {
        "__package__": "unavailable.initial",
        "__spec__": None,
        "importlib": importlib,
    }
    events = []

    class Items:
        @property
        def attribute(self):
            events.append("getter")
            namespace["__package__"] = package.__name__

    namespace["items"] = Items()
    original_import = builtins.__import__

    def importing(name, globals=None, locals=None, fromlist=(), level=0):
        if name == "_molt_metadata_trigger":
            events.append("import")
            namespace["__package__"] = package.__name__
            return ModuleType(name)
        return original_import(name, globals, locals, fromlist, level)

    # This is an actual import callback at the previous statement, including
    # its access to the shared execution namespace, not a planner simulation.
    namespace["__builtins__"] = dict(vars(builtins), __import__=importing)

    def callback():
        events.append("opaque_call")
        namespace["__package__"] = package.__name__

    namespace["callback"] = callback
    source = "import importlib\n" if form == "import_module" else ""
    source += {
        "getter": "items.attribute\n",
        "import": "import _molt_metadata_trigger\n",
        "opaque_call": "callback()\n",
    }[boundary]
    source += {
        "statement": "from . import child as result",
        "current_globals": "result = __import__('child', globals(), level=1)",
        "import_module": "result = importlib.import_module('.child', __package__)",
    }[form]
    exec(compile(source, "<statement-metadata-oracle>", "exec"), namespace)
    assert namespace["result"] is child
    assert events == [boundary]
    path = tmp_path / "entry.py"
    path.write_text(source, encoding="utf-8")
    resolver = LocalPythonModuleResolver((tmp_path,))
    snapshot = resolver.capture_source(path)
    owner = python_import_resolution.LocalPythonModuleSource("pkg.entry", path)
    policy = PythonImportPolicy(False, False, True, purpose="source_dependency")
    analysis = python_import_resolution.analyze_local_imports(
        snapshot, owner, policy, expected_nonliteral_dynamic_imports=1
    )
    assert len(analysis.unresolved_dynamic_imports) == 1
    with pytest.raises(ValueError, match="manifest drift"):
        python_import_resolution.analyze_local_imports(
            snapshot, owner, policy, expected_nonliteral_dynamic_imports=0
        )
    with pytest.raises(ValueError):
        python_import_resolution.analyze_local_imports(
            snapshot,
            owner,
            PythonImportPolicy(True, False, True, purpose="source_dependency"),
        )
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="pkg.entry"
    )
    projection = _source_import_scan._collect_imports_for_graph(
        parsed_admission.tree,
        "pkg.entry",
        ast_digest_admission=parsed_admission,
    )
    assert projection.requires_runtime_package_anchor


@pytest.mark.parametrize(
    "source",
    [
        "items.attribute\nfrom . import child\n",
        "def load():\n    from . import child\n",
        "__import__('child', {'__package__': __package__, '__name__': 'other.mod'}, globals().__delitem__('__package__'), [], 1)\n",
    ],
)
def test_local_uncertain_metadata_uses_existing_manifest_contract(tmp_path, source):
    path = tmp_path / "pkg" / "entry.py"
    path.parent.mkdir()
    path.write_text(source, encoding="utf-8")
    resolver = LocalPythonModuleResolver((tmp_path,))
    policy = PythonImportPolicy(False, True, True)
    with pytest.raises(ValueError):
        local_import_targets(path, resolver, policy)
    with pytest.raises(ValueError, match="manifest drift"):
        local_import_targets(
            path, resolver, policy, expected_nonliteral_dynamic_imports=0
        )
    targets = local_import_targets(
        path,
        resolver,
        policy,
        expected_nonliteral_dynamic_imports=1,
        nonliteral_dynamic_import_targets=("pkg.child",),
    )
    assert "pkg.child" in targets
    assert "other.child" not in targets


def test_module_only_uncertain_statement_cannot_silently_drop_dependency(tmp_path):
    path = tmp_path / "pkg" / "entry.py"
    path.parent.mkdir()
    path.write_text("from . import first\nfrom . import second\n", encoding="utf-8")
    with pytest.raises(ValueError):
        local_import_targets(
            path,
            LocalPythonModuleResolver((tmp_path,)),
            PythonImportPolicy(True, False, True),
        )


@pytest.mark.parametrize("module_only", [False, True])
@pytest.mark.parametrize(
    "prefix", ["import os\n", "items.attribute\n", "from . import first\n"]
)
def test_source_dependency_purpose_keeps_candidates_and_callback_obligations(
    tmp_path, module_only, prefix
):
    path = tmp_path / "pkg" / "entry.py"
    path.parent.mkdir()
    path.write_text(prefix + "from . import child\n", encoding="utf-8")
    resolver = LocalPythonModuleResolver((tmp_path,))
    source = resolver.capture_source(path)
    owner = python_import_resolution.LocalPythonModuleSource("pkg.entry", path)
    policy = PythonImportPolicy(module_only, False, True, purpose="source_dependency")
    if module_only:
        with pytest.raises(ValueError):
            python_import_resolution.analyze_local_imports(source, owner, policy)
    full_policy = PythonImportPolicy(False, False, True, purpose="source_dependency")
    analysis = python_import_resolution.analyze_local_imports(
        source, owner, full_policy, expected_nonliteral_dynamic_imports=1
    )
    assert len(analysis.unresolved_dynamic_imports) == 1
    assert any("pkg.child" in row.candidates for row in analysis.discovery_requests)
    assert all("pkg.child" not in row.candidates for row in analysis.requests)
    assert "pkg.child" in local_import_targets(
        path, resolver, full_policy, expected_nonliteral_dynamic_imports=1
    )
    strict = PythonImportPolicy(module_only, False, True)
    assert all(
        "pkg.child" not in row.candidates for row in analysis.requests_for(strict)
    )
    with pytest.raises(ValueError):
        local_import_targets(path, resolver, strict)


def test_deferred_source_dependency_purpose_retains_source_state_candidate(tmp_path):
    path = tmp_path / "pkg" / "entry.py"
    path.parent.mkdir()
    path.write_text(
        "import os\ndef load():\n    from . import child\n", encoding="utf-8"
    )
    resolver = LocalPythonModuleResolver((tmp_path,))
    assert "pkg.child" in local_import_targets(
        path,
        resolver,
        PythonImportPolicy(False, False, True, purpose="source_dependency"),
        expected_nonliteral_dynamic_imports=1,
    )
    assert "pkg.child" not in local_import_targets(
        path,
        resolver,
        PythonImportPolicy(True, False, True, purpose="source_dependency"),
    )


@pytest.mark.parametrize("module_only", [False, True])
def test_lexical_discovery_twin_cannot_fill_unknown_source_package(
    tmp_path, module_only
):
    path = tmp_path / "pkg" / "entry.py"
    path.parent.mkdir()
    path.write_text("__package__ = choose()\nfrom . import child\n", encoding="utf-8")
    tree_source = path.read_text(encoding="utf-8")
    tree = ast.parse(tree_source)
    projection = _source_import_scan._collect_imports_for_graph(
        tree,
        "pkg.entry",
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="pkg.entry"
        ),
    )
    assert "pkg.child" in projection.dynamic_relative_import_candidates
    assert "pkg.child" not in projection.imports
    assert projection.requires_runtime_package_anchor
    with pytest.raises(ValueError):
        local_import_targets(
            path,
            LocalPythonModuleResolver((tmp_path,)),
            PythonImportPolicy(module_only, False, True, purpose="source_dependency"),
        )


def test_module_only_dependencies_include_eager_regions_and_exclude_deferred_calls(
    tmp_path,
):
    path = tmp_path / "entry.py"
    path.write_text(
        "if flag:\n    import package.branch\n"
        "@__import__('package.decorator')\n"
        "def load(value=__import__('package.default')):\n    __import__('package.body')\n"
        "class Example(__import__('package.base')):\n"
        "    import package.class_body\n"
        "    def method(value=__import__('package.method_default')):\n"
        "        import package.method_body\n"
        "values = [__import__('package.eager_item') for x in items]\n"
        "lazy = (__import__('package.lazy_item') for x in __import__('package.outer'))\n",
        encoding="utf-8",
    )
    targets = local_import_targets(
        path,
        LocalPythonModuleResolver((tmp_path,)),
        PythonImportPolicy(True, False, True, purpose="source_dependency"),
    )
    assert targets == {
        "package.branch",
        "package.decorator",
        "package.default",
        "package.base",
        "package.class_body",
        "package.method_default",
        "package.eager_item",
        "package.outer",
    }


@pytest.mark.parametrize("version", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize("future", [False, True])
def test_eager_region_projection_respects_generic_and_lazy_annotations(version, future):
    from molt.compiler_analysis.python_lexical_scope import python_eager_nodes

    tree = ast.parse(
        ("from __future__ import annotations\n" if future else "")
        + "def normal(x: annotation() = default()) -> returns(): pass\n"
        "def generic[T: bound()](x: generic_annotation()): pass\n"
        "class Generic[T: class_bound()](base()):\n    value: variable_annotation()\n"
        "type Alias[T: alias_bound()] = alias_value()\n"
    )
    calls = {
        node.func.id
        for node in python_eager_nodes(tree, target_python=version)
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
    }
    expected = {"default", "base"}
    if version < (3, 14) and not future:
        expected |= {
            "annotation",
            "returns",
            "generic_annotation",
            "variable_annotation",
        }
    assert calls == expected


@pytest.mark.parametrize("rebound", [False, True])
def test_eager_dependency_guard_uses_binding_identity(tmp_path, rebound):
    path = tmp_path / "entry.py"
    path.write_text(
        "from typing import TYPE_CHECKING\n"
        + ("TYPE_CHECKING = True\n" if rebound else "")
        + "if TYPE_CHECKING:\n    import package.type_branch\n"
        "else:\n    import package.runtime_branch\n"
        "while False:\n    import package.dead_loop\n"
        "left = False and __import__('package.dead_bool')\n"
        "right = __import__('package.live_expr') if True else __import__('package.dead_expr')\n",
        encoding="utf-8",
    )
    targets = local_import_targets(
        path,
        LocalPythonModuleResolver((tmp_path,)),
        PythonImportPolicy(True, False, True, purpose="source_dependency"),
    )
    # The unresolved fromlist member remains a topology candidate regardless
    # of which branch its binding identity proves reachable.
    assert targets == {
        "typing",
        "typing.TYPE_CHECKING",
        "package.type_branch" if rebound else "package.runtime_branch",
        "package.live_expr",
    }


@pytest.mark.parametrize(
    "comprehension",
    [
        "[0 for __import__('package.target').sink in values]",
        "{0 for __import__('package.target').sink in values}",
        "{0: 1 for __import__('package.target').sink in values}",
    ],
)
def test_eager_dependency_comprehension_keeps_target_effects(tmp_path, comprehension):
    path = tmp_path / "entry.py"
    path.write_text(
        "eager = "
        + comprehension
        + "\n"
        + "lazy = (0 for __import__('package.deferred').sink in values)\n",
        encoding="utf-8",
    )
    assert local_import_targets(
        path,
        LocalPythonModuleResolver((tmp_path,)),
        PythonImportPolicy(True, False, True, purpose="source_dependency"),
    ) == {"package.target"}


@pytest.mark.parametrize("version", [(3, 12), (3, 13), (3, 14), (3, 15)])
def test_eager_relative_protocol_preserves_package_and_runtime_obligations(version):
    # CPython v3.15.0 d220409 Python/import.c:resolve_name, unchanged from
    # admitted targets: metadata candidates never erase callbacks or warnings.
    known = StaticMetadataValue.known
    for package, parent, module, error, runtime in (
        (known("pkg"), known("other"), "pkg.child", None, True),
        (NONE_VALUE, known("pkg"), "pkg.child", None, False),
        (INVALID_VALUE, known("pkg"), None, "invalid_package", False),
        (NONE_VALUE, INVALID_VALUE, None, "invalid_spec", False),
        (known("pkg"), python_imports.UNKNOWN_VALUE, "pkg.child", None, True),
        (NONE_VALUE, NONE_VALUE, "fallback.child", None, True),
    ):
        context = ModuleImportContext(
            "fallback.entry",
            False,
            target_python=version,
            state=ModuleImportState(package, parent, known("fallback.entry"), False),
        )
        result = resolve_relative_import("child", 1, context)
        assert (result.module, result.error, result.requires_runtime) == (
            module,
            error,
            runtime,
        )
        if module is not None:
            assert python_imports.effective_relative_package(context) == known(
                module.rpartition(".")[0]
            )


def test_cpython_eager_relative_protocol_callbacks_warnings_and_errors(monkeypatch):
    import sys
    import types
    import warnings

    for prefix in ("_molt_pkg", "_molt_other", "_molt_fallback"):
        module = types.ModuleType(prefix + ".child")
        module.marker = prefix
        monkeypatch.setitem(sys.modules, module.__name__, module)
    marker = ValueError("parent callback")
    events = []

    class Spec:
        def __init__(self, value):
            self.value = value

        @property
        def parent(self):
            events.append("parent")
            if self.value is marker:
                raise marker
            return self.value

    # Independent real __import__ oracle, harvested from the pinned 3.15
    # reference; no Molt resolver or policy supplies the expected observations.
    for package, spec, expected, error, categories, callbacks in (
        (
            "_molt_pkg",
            Spec("_molt_other"),
            "_molt_pkg",
            None,
            [DeprecationWarning],
            ["parent"],
        ),
        (None, Spec("_molt_pkg"), "_molt_pkg", None, [], ["parent"]),
        (42, Spec("_molt_pkg"), None, TypeError, [], []),
        (None, Spec(42), None, TypeError, [], ["parent"]),
        ("_molt_pkg", Spec(marker), None, ValueError, [], ["parent"]),
        (None, None, "_molt_fallback", None, [ImportWarning], []),
    ):
        events.clear()
        namespace = {
            "__package__": package,
            "__spec__": spec,
            "__name__": "_molt_fallback.entry",
        }
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            if error is None:
                result = __import__("child", namespace, None, ("marker",), 1)
                assert result.marker == expected
            else:
                with pytest.raises(error) as observed:
                    __import__("child", namespace, None, ("marker",), 1)
                assert type(observed.value) is error
                if error is ValueError:
                    assert observed.value is marker
        assert [warning.category for warning in caught] == categories
        assert events == callbacks


@pytest.mark.parametrize("source", ["import pkg", "from pkg import item"])
def test_import_fact_and_direct_visitor_gateways_preserve_syntax_admission(source):
    from molt.target_python_policy import SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS
    from molt.target_python import (
        TargetPythonVersion,
    )

    for version in ((3, 12), (3, 14), (3, 15), (4, 0)):
        for flag in (1, True, "lazy", -1):
            for dead in (False, True):
                tree = ast.parse("if False:\n    " + source if dead else source)
                statement = tree.body[0].body[0] if dead else tree.body[0]
                statement.is_lazy = flag
                # Model the 3.15 declared AST field on older parser hosts too.
                if "is_lazy" not in statement._fields:
                    statement._fields = (*statement._fields, "is_lazy")
                message = (
                    "invalid import is_lazy metadata"
                    if type(flag) not in (bool, int) or flag not in (0, 1)
                    else "lazy imports"
                )
                with pytest.raises(SyntaxError, match=message):
                    analyze_module_import_flow(
                        tree, ModuleImportContext("entry", False, target_python=version)
                    )
                with pytest.raises(SyntaxError, match=message):
                    _source_import_scan._collect_imports(
                        tree, "entry", target_python=TargetPythonVersion(*version, 0)
                    )
                if (
                    f"{version[0]}.{version[1]}"
                    not in SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS
                ):
                    with pytest.raises(
                        ValueError, match="outside the supported target set"
                    ):
                        SimpleTIRGenerator(target_python=version)
                    continue
                generator = SimpleTIRGenerator(
                    source_path="entry.py",
                    module_name="entry",
                    known_modules={"pkg"},
                    target_python=version,
                )
                before_ops = tuple(generator.current_ops)
                with pytest.raises(SyntaxError, match=message):
                    if isinstance(statement, ast.Import):
                        generator.visit_Import(statement)
                    else:
                        generator.visit_ImportFrom(statement)
                assert tuple(generator.current_ops) == before_ops
    for flag in (None, 0, False):
        tree = ast.parse(source)
        statement = tree.body[0]
        statement.is_lazy = flag
        if "is_lazy" not in statement._fields:
            statement._fields = (*statement._fields, "is_lazy")
        assert "pkg" in _source_import_scan._collect_imports(tree, "entry")


@pytest.mark.parametrize(
    "identity,arguments,role,position",
    [
        ("INTRINSIC_IMPORTLIB_IMPORT_OPTIONAL", "'pkg.leaf'", "name", 0),
        ("INTRINSIC_IMPORTLIB_IMPORT_REQUIRED", "'pkg.leaf'", "name", 0),
        (
            "INTRINSIC_IMPORTLIB_IMPORT_OR_FALLBACK",
            "'pkg.leaf', callback",
            "fallback",
            1,
        ),
        ("INTRINSIC_IMPORTLIB_FIND_SPEC", "'pkg.leaf', paths, target", "path", 1),
        (
            "INTRINSIC_IMPORTLIB_IMPORT_TRANSACTION",
            "'pkg.leaf', namespace, None, (), 0",
            "globals",
            1,
        ),
    ],
)
def test_import_callable_binder_preserves_intrinsic_positional_roles(
    identity, arguments, role, position
):
    from molt.compiler_analysis.python_identity_catalog_generated import (
        IMPORT_CALLABLES,
        PythonIdentity,
    )

    call = cast(ast.Call, ast.parse(f"load({arguments})", mode="eval").body)
    binding = python_imports.bind_static_import_call_arguments(
        call, IMPORT_CALLABLES[int(PythonIdentity[identity])]
    )
    assert binding is not None
    assert getattr(binding, role) is call.args[position]


@pytest.mark.parametrize(
    "identity,arguments",
    [
        ("INTRINSIC_IMPORTLIB_IMPORT_OPTIONAL", "module_name='pkg.leaf'"),
        (
            "INTRINSIC_IMPORTLIB_IMPORT_OR_FALLBACK",
            "module_name='pkg.leaf', fallback=callback",
        ),
        ("INTRINSIC_IMPORTLIB_FIND_SPEC", "name='pkg.leaf', path=None, target=None"),
        ("INTRINSIC_IMPORTLIB_IMPORT_OPTIONAL", "name='pkg.leaf'"),
        ("INTRINSIC_IMPORTLIB_IMPORT_REQUIRED", "name='pkg.leaf'"),
        ("INTRINSIC_IMPORTLIB_IMPORT_OR_FALLBACK", "name='pkg.leaf', globals=callback"),
        ("INTRINSIC_IMPORTLIB_IMPORT_OR_FALLBACK", "module_name='pkg.leaf'"),
        ("INTRINSIC_IMPORTLIB_FIND_SPEC", "name='pkg.leaf', package=None"),
        (
            "INTRINSIC_IMPORTLIB_IMPORT_TRANSACTION",
            "name='pkg.leaf', globals=namespace, locals=None, fromlist=(), level=0",
        ),
    ],
)
def test_import_callable_binder_rejects_wrong_native_signature_without_diagnostics(
    identity, arguments
):
    from molt.compiler_analysis.python_identity_catalog_generated import (
        IMPORT_CALLABLES,
        PythonIdentity,
    )

    call = cast(ast.Call, ast.parse(f"load({arguments})", mode="eval").body)
    assert (
        python_imports.bind_static_import_call_arguments(
            call, IMPORT_CALLABLES[int(PythonIdentity[identity])]
        )
        is None
    )


@pytest.mark.parametrize(
    "target,arguments,role,keyword",
    [
        (
            "__import__",
            "name='pkg.leaf', globals=namespace, fromlist=('child',)",
            "globals",
            "globals",
        ),
        (
            "importlib.import_module",
            "name='.leaf', package='pkg'",
            "package",
            "package",
        ),
        (
            "importlib.util.find_spec",
            "name='.leaf', package='pkg'",
            "package",
            "package",
        ),
    ],
)
def test_public_import_callable_keyword_contract_is_preserved(
    target, arguments, role, keyword
):
    call = cast(ast.Call, ast.parse(f"load({arguments})", mode="eval").body)
    binding = python_imports.bind_static_import_call_arguments(
        call, IMPORT_CALLABLES_BY_TARGET[target]
    )
    assert binding is not None
    assert getattr(binding, role) is next(
        value.value for value in call.keywords if value.arg == keyword
    )
