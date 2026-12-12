"""Warm source-request reuse must never retain filesystem-derived edges."""

from __future__ import annotations


from molt.compiler_analysis import python_import_scan as _source_import_scan
from molt.compiler_analysis.python_import_scan import ImportScanMode

import ast
import copy
import ntpath
import os
import posixpath
import sys
from pathlib import Path
from types import ModuleType
from unittest.mock import Mock

import pytest


from tests.namespace_summary_test_support import seeded_admission

from molt.cli import module_graph_cache as records
from molt.cli import module_import_scanner as scanner
from molt.cli.module_resolution import _ModuleResolutionCache
from molt.cli.module_source import PythonSourceSnapshot
from molt.target_python import TargetPythonVersion
from tests.source_record_test_support import replace_source_record, source_records

from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from tests.namespace_summary_test_support import analyze_source_bindings

pytestmark = pytest.mark.usefixtures("host_syntax_facts")

# The scanned module is the whole closed program, so no code holds a PEP 667
# frame-locals writer (HF-901) and callbacks leave its locals in SSA.
WHOLE_PROGRAM = PythonNamespacePremise((), 0, 0, ())


@pytest.fixture(autouse=True)
def tooling_identity(monkeypatch, isolated_molt_cache):
    monkeypatch.setattr(records, "_import_scan_tooling_fingerprint", lambda: "requests")


def write(path: Path, text: str = "pass\n") -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


@pytest.mark.parametrize(
    ("setup", "target"),
    [
        ("name, *options = '  spark ,opt=true'.split(',')", "name.strip()"),
        (
            "name, *options = '  spark '.split(sep=',', maxsplit=0)",
            "name.lstrip().rstrip()",
        ),
        (
            "name, *options = b' presto ,opt=true'.split(b',')\n"
            "if name == b' presto ':\n"
            "    kind = 'presto'\n"
            "else:\n"
            "    kind = 'other'",
            "kind",
        ),
    ],
)
def test_exact_text_operations_preserve_import_names(
    monkeypatch: pytest.MonkeyPatch, setup: str, target: str
) -> None:
    import importlib

    source = (
        f"import importlib\n{setup}\n"
        f"importlib.import_module(f'dialects.{{{target}}}')\n"
    )
    parsed_admission = seeded_admission(
        source, ast.parse(source), module_name="entry", is_package=False
    )
    imports = _source_import_scan._collect_imports_for_graph(
        parsed_admission.tree,
        "entry",
        import_scan_mode="module_init",
        ast_digest_admission=parsed_admission,
    ).imports
    observed = []
    with monkeypatch.context() as runtime:

        def import_module(name: str) -> ModuleType:
            observed.append(name)
            return ModuleType(name)

        runtime.setattr(importlib, "import_module", import_module)
        exec(compile(source, "<text-import-oracle>", "exec"), {})
    assert set(imports) == {"importlib", *observed}


def test_path_request_extraction_never_reads_filesystem(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    tree = ast.parse(
        "from pathlib import Path\nimport runpy\n"
        "ROOT = Path('link').resolve() / '..'\nrunpy.run_path(ROOT / 'loaded.py')\n"
    )

    def forbidden(*args, **kwargs):
        raise AssertionError("source-only extraction consulted the filesystem")

    with monkeypatch.context() as local:
        for operation in ("resolve", "absolute", "is_file", "is_dir"):
            local.setattr(Path, operation, forbidden)
        requests = _source_import_scan._collect_static_source_execution_requests(
            tree, is_package=False
        )
    assert requests


@pytest.mark.parametrize(
    ("module", "joiner"),
    [("os.path", os.path.join), ("posixpath", posixpath.join), ("ntpath", ntpath.join)],
)
@pytest.mark.parametrize("parts", [("a/b", "/reset", "leaf.py"), ("a", "b", "leaf.py")])
def test_explicit_join_flavor_matches_host_python(tmp_path, module, joiner, parts):
    tree = ast.parse(
        f"import {module}\nimport runpy\n"
        f"runpy.run_path({module}.join({', '.join(repr(p) for p in parts)}))\n"
    )
    source = tmp_path / "entry.py"
    requests = _source_import_scan._collect_static_source_execution_requests(
        tree, is_package=source.name == "__init__.py"
    )
    assert len(requests) == 1
    from molt.cli.python_import_topology import PythonImportTopology

    value = scanner._resolve_static_source_path(
        requests[0].path, source, PythonImportTopology()
    )
    assert value == joiner(*parts)


def test_resolver_ast_memo_distinguishes_source_generations(tmp_path):
    path = tmp_path / "entry.py"
    cache = _ModuleResolutionCache()
    first = cache.parse_module_ast(path, "a = 1", filename=str(path)).tree
    second = cache.parse_module_ast(path, "a = 2", filename=str(path)).tree
    assert ast.dump(first) != ast.dump(second)


def test_runtime_import_protocol_follows_the_namespace_premise() -> None:
    from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise

    # No import statement: only the guarded call can need the protocol, and the
    # premise decides whether the callback can rebind its guard.
    tree_source = "flag = 0\ncallback()\nif flag:\n    __import__('leaf')\n"
    tree = ast.parse(tree_source)

    def uses(premise: PythonNamespacePremise | None) -> bool:
        return _source_import_scan._collect_imports_for_graph(
            tree,
            "entry",
            False,
            namespace_premise=premise,
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name="entry", is_package=False
            ),
        ).uses_runtime_import_protocol

    assert uses(None)
    assert not uses(PythonNamespacePremise((), 0, 0, ()))
    assert uses(PythonNamespacePremise(("flag",), 0, 0, ()))


@pytest.mark.parametrize(
    "source,mode,expected",
    [
        ("values = [i for i in range(2)]\n", "full", False),
        ("import leaf\n", "full", False),
        ("import leaf\n__import__('leaf')\n", "full", True),
        ("raise RuntimeError()\nimport leaf\n", "full", False),
        ("from __future__ import annotations\n", "full", False),
        ("import _intrinsics\n", "full", False),
        ("from pkg._intrinsics import item\n", "full", False),
        ("from ._intrinsics import item\n", "full", False),
        ("import pkg._intrinsics\n", "full", False),
        ("loader = __import__ if flag else None\nloader('leaf')\n", "full", True),
        ("def __import__(*args):\n    pass\n__import__('leaf')\n", "full", False),
        ("def invoke():\n    import leaf\n", "module_init", False),
        ("def invoke():\n    __import__('leaf')\n", "module_init", False),
        ("def invoke():\n    __import__('leaf')\n", "full", False),
    ],
)
def test_protocol_and_import_demands_share_execution_regions(
    monkeypatch: pytest.MonkeyPatch, source: str, mode: ImportScanMode, expected: bool
) -> None:

    tree = ast.parse(source)
    admission = seeded_admission(source, tree, module_name="pkg.entry")
    original = _source_import_scan._collect_imports_for_graph(
        tree,
        "pkg.entry",
        import_scan_mode=mode,
        ast_digest_admission=admission,
    )
    assert original.uses_runtime_import_protocol is expected
    # Keep immutable binding/export facts warm. Count real execution traversal,
    # not a helper name, so moving or renaming a second walk cannot pass.
    observe = Mock(wraps=_source_import_scan.python_execution_regions)
    monkeypatch.setattr(_source_import_scan, "python_execution_regions", observe)
    assert (
        _source_import_scan._collect_imports_for_graph(
            tree,
            "pkg.entry",
            import_scan_mode=mode,
            ast_digest_admission=admission,
        )
        == original
    )
    assert observe.call_count == 1


def test_persisted_source_requests_bind_complete_namespace_premise(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.compiler_analysis.python_identity_catalog_generated import (
        ALL_INVALID_MEMBERS,
    )
    from molt.compiler_analysis.python_imports import _ImportScanRequests
    from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
    from tests.namespace_summary_test_support import rust_namespace_summary

    path = write(tmp_path / "entry.py", "pass\n")
    snapshot = PythonSourceSnapshot.capture(path)
    premises = (
        None,
        PythonNamespacePremise((), 0, 0, ()),
        PythonNamespacePremise(("callback",), 0, 0, ()),
        PythonNamespacePremise(None, 0, 0, ()),
        PythonNamespacePremise((), ALL_INVALID_MEMBERS, ALL_INVALID_MEMBERS, ()),
    )
    options = dict(module_name="entry", is_package=False, import_scan_mode="full")
    requests = []
    payloads = []
    paths = []
    for index, premise in enumerate(premises):
        request = _ImportScanRequests(
            (f"generation_{index}",),
            (),
            namespace_summary=rust_namespace_summary(snapshot.text),
        )
        records._write_persisted_import_scan(
            path,
            **options,
            namespace_premise=premise,
            scan=request,
            snapshot=snapshot,
        )
        requests.append(request)
        cache_key = records._import_scan_cache_key(
            path, **options, namespace_premise=premise
        )
        paths.append(cache_key)
        payloads.append(source_records("import-scan")[cache_key])
    assert len(set(paths)) == len(premises)
    for premise, request in zip(premises, requests):
        assert (
            records._read_persisted_import_scan_record(
                path, **options, namespace_premise=premise, snapshot=snapshot
            )
            == request
        )
    # The key alone names the premise view (missing and unknown included):
    # a row stores no copy of it (schema 51).
    assert all("namespace_premise" not in payload for payload in payloads)


def test_module_export_fact_is_shared_by_owner_arguments_and_star_consumer(
    tmp_path, monkeypatch
):
    from molt.compiler_analysis.python_source_keys import python_node_source_key

    source = (
        "__all__ = ['visible']\n"
        "def first(name):\n    return name\n"
        "def second(name):\n    return name\n"
    )
    package = write(tmp_path / "pkg/__init__.py", source)
    visible = write(tmp_path / "pkg/visible.py")
    namespace = {}
    exec(compile(source, str(package), "exec", dont_inherit=True), namespace)
    expected = tuple(namespace["__all__"])
    target = TargetPythonVersion(3, 12, 0)
    cache = _ModuleResolutionCache()
    parsed = cache.parse_module_ast(
        package, source, filename=str(package), target_python=target
    )
    from molt.cli.syntax_facts import default_syntax_facts_table

    default_syntax_facts_table().seed_namespace_summary(
        parsed.admission, source, target, package="pkg"
    )
    original = _source_import_scan.python_scope_declarations
    declarations = []

    def observe(*args, **kwargs):
        declarations.append(args[0])
        return original(*args, **kwargs)

    monkeypatch.setattr(_source_import_scan, "python_scope_declarations", observe)
    owners = [python_node_source_key(node) for node in parsed.tree.body[1:]]
    projections = [
        _source_import_scan._collect_imports_for_graph(
            parsed.tree,
            "pkg",
            is_package=True,
            import_scan_mode="module_init",
            source_owner=owner,
            source_arguments=arguments,
            target_python=target,
            ast_digest_admission=parsed.admission,
        )
        for owner, arguments in (
            (None, ()),
            (owners[0], ((0, "one"),)),
            (owners[0], ((0, "two"),)),
            (owners[1], ((0, "one"),)),
        )
    ]
    children, exports = scanner._expand_static_package_all_star_children(
        ("pkg",),
        resolution_cache=cache,
        target_python=target,
        module_graph={"pkg": package, "pkg.visible": visible},
    )
    assert all(projection.all_exports.names == expected for projection in projections)
    assert exports["pkg"].names == expected
    assert children == {"pkg": ("pkg.visible",)}
    # Only the two function declarations need the module-level export check;
    # changing an activated owner or its arguments must not repeat that walk.
    assert len(declarations) == 2


def test_module_export_fact_qualifies_target_and_namespace_premise():
    from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise

    source = "__all__ = ['visible']\nmarker: __all__\n"
    tree = ast.parse(source)
    from molt.cli.syntax_facts import default_syntax_facts_table

    admission = seeded_admission(source, tree)
    for minor in (12, 13, 14, 15):
        default_syntax_facts_table().seed_namespace_summary(
            admission, source, TargetPythonVersion(3, minor, 0), package=""
        )
    closed = PythonNamespacePremise((), 0, 0, ())

    def exports(minor, premise):
        return _source_import_scan._static_module_all_exports(
            tree,
            target_python=TargetPythonVersion(3, minor, 0),
            namespace_premise=premise,
            ast_digest_admission=admission,
        )

    # Before PEP 649's deferred annotations the mutable export list escapes
    # through __annotations__. From 3.14 that annotation has not executed.
    namespace = {}
    exec(compile(source, "exports.py", "exec", dont_inherit=True), namespace)
    if sys.version_info < (3, 14):
        assert namespace["__annotations__"]["marker"] is namespace["__all__"]
    assert exports(13, closed).status == "unknown"
    assert exports(14, closed).names == ("visible",)
    assert (
        exports(14, PythonNamespacePremise(("__all__",), 0, 0, ())).status == "unknown"
    )
    assert exports(14, PythonNamespacePremise(None, 0, 0, ())).status == "unknown"
    assert exports(14, closed).names == ("visible",)
    with pytest.raises(ValueError, match="different tree"):
        _source_import_scan._static_module_all_exports(
            ast.parse(source),
            target_python=TargetPythonVersion(3, 14, 0),
            ast_digest_admission=admission,
        )


@pytest.fixture
def module_cache_fact_record(tmp_path):
    from molt.compiler_analysis.python_imports import (
        _ImportScanRequests,
        _SourceValueSummary,
    )
    from molt.compiler_analysis.python_source_keys import python_node_source_key
    from tests.namespace_summary_test_support import rust_namespace_summary

    source = write(
        tmp_path / "cache_owner.py",
        "import sys\ndef provider():\n    return 1\n"
        "sys.modules['alias'] = provider\n"
        "loaded = sys.modules.get('alias', provider)\n",
    )
    snapshot = PythonSourceSnapshot.capture(source)
    tree = ast.parse(snapshot.content)
    provider = python_node_source_key(tree.body[1])
    write_source = python_node_source_key(tree.body[2].targets[0])
    read_source = python_node_source_key(tree.body[3].value)
    options = dict(
        module_name="cache_owner",
        is_package=False,
        import_scan_mode="full",
        target_sys_platform="linux",
    )

    def publish(keys=("alias", "other"), contained=False):
        values = _SourceValueSummary(
            cache_writes=(
                (write_source, keys, frozenset({provider}), frozenset({provider})),
            ),
            cache_reads=(
                (
                    read_source,
                    keys,
                    frozenset({provider}),
                    frozenset({provider}),
                    contained,
                ),
            ),
        )
        request = _ImportScanRequests(
            (),
            (),
            source_values=values,
            namespace_summary=rust_namespace_summary(snapshot.text),
        )
        records._write_persisted_import_scan(
            source, **options, scan=request, snapshot=snapshot
        )
        key = records._import_scan_cache_key(source, **options)
        return source, snapshot, options, key, request

    return publish


@pytest.mark.parametrize("keys", [None, ("",), ("alias", "other")])
@pytest.mark.parametrize("contained", [False, True])
def test_module_cache_source_values_roundtrip_canonical_storage_facts(
    module_cache_fact_record, keys, contained
):
    source, snapshot, options, key, request = module_cache_fact_record(keys, contained)
    payload = source_records("import-scan")[key]
    assert payload["target_sys_platform"] == "linux"
    raw = payload["source_values"]
    assert raw["cache_writes"][0][1] == (None if keys is None else list(keys))
    assert raw["cache_reads"][0][-1] is contained
    assert (
        records._read_persisted_import_scan_record(source, **options, snapshot=snapshot)
        == request
    )
    retired = copy.deepcopy(payload)
    retired["version"] = 36
    replace_source_record("import-scan", key, retired)
    assert (
        records._read_persisted_import_scan_record(source, **options, snapshot=snapshot)
        is None
    )
    replace_source_record("import-scan", key, payload)
    # Equal reads are source-only: the target generation and source-byte
    # admission remain the existing enclosing cache authority.
    assert (
        records._read_persisted_import_scan_record(
            source, **{**options, "target_sys_platform": "win32"}, snapshot=snapshot
        )
        is None
    )
    source.write_text("CHANGED = True\n", encoding="utf-8")
    assert records._read_persisted_import_scan_record(source, **options) is None


@pytest.mark.parametrize("field", ["cache_writes", "cache_reads"])
@pytest.mark.parametrize(
    "defect",
    [
        "missing",
        "container",
        "row-width",
        "source",
        "keys-container",
        "keys-empty",
        "keys-order",
        "keys-duplicate",
        "keys-type",
        "origins-container",
        "origin-source",
        "contained-origins-container",
        "contained-origin-source",
        "retired-width",
    ],
)
def test_module_cache_source_values_reject_malformed_storage_facts(
    module_cache_fact_record, field, defect
):
    source, snapshot, options, key, _request = module_cache_fact_record()
    payload = source_records("import-scan")[key]
    values = payload["source_values"]
    row = values[field][0]
    if defect == "missing":
        del values[field]
    elif defect == "container":
        values[field] = {}
    elif defect == "row-width":
        row.append(None)
    elif defect == "source":
        row[0] = [False, 0, 1, 0, "Subscript"]
    elif defect == "keys-container":
        row[1] = "alias"
    elif defect == "keys-empty":
        row[1] = []
    elif defect == "keys-order":
        row[1] = ["z", "a"]
    elif defect == "keys-duplicate":
        row[1] = ["alias", "alias"]
    elif defect == "keys-type":
        row[1] = [True]
    elif defect == "origins-container":
        row[2] = {}
    elif defect == "origin-source":
        row[2] = [[-1, 0, 1, 0, "FunctionDef"]]
    elif defect == "contained-origins-container":
        row[3] = {}
    elif defect == "contained-origin-source":
        row[3] = [[-1, 0, 1, 0, "FunctionDef"]]
    else:
        row.pop()
    replace_source_record("import-scan", key, payload)
    assert (
        records._read_persisted_import_scan_record(source, **options, snapshot=snapshot)
        is None
    )


@pytest.mark.parametrize("contained", [None, 0, 1, "false"])
def test_module_cache_read_containment_is_a_closed_boolean(
    module_cache_fact_record, contained
):
    source, snapshot, options, key, _request = module_cache_fact_record()
    payload = source_records("import-scan")[key]
    payload["source_values"]["cache_reads"][0][-1] = contained
    replace_source_record("import-scan", key, payload)
    assert (
        records._read_persisted_import_scan_record(source, **options, snapshot=snapshot)
        is None
    )


_CLASSED_HOOK = (
    "import importlib\n"
    "def __getattr__(name):\n"
    "    if name == 'tasks':\n        import tasks_leaf as mod\n"
    "    elif name in ('futures', 'events'):\n"
    "        mod = importlib.import_module(name + '_leaf')\n"
    "    else:\n"
    "        raise AttributeError(f'module has no attribute {name!r}')\n"
    "    globals()[name] = mod\n"
    "    return importlib.import_module(name)\n"
)
_UNCLASSED_HOOK = (
    "import importlib\n"
    "def __getattr__(name):\n"
    "    name += '_impl'\n"
    "    if name == 'log_impl':\n        return importlib.import_module(name)\n"
    "    raise AttributeError(f'{name}')\n"
)

# A positive test without a terminal else hides nothing: every argument reaches
# the import below it, so no class may collapse them.
_UNTERMINATED_HOOK = (
    "import importlib\n"
    "def __getattr__(name):\n"
    "    if name == 'x':\n        pass\n"
    "    return importlib.import_module(name)\n"
)


@pytest.mark.parametrize("opaque", [False, True])
@pytest.mark.parametrize("closed", [False, True])
def test_joined_activation_uses_existing_finite_cache_write_projection(
    monkeypatch: pytest.MonkeyPatch, opaque: bool, closed: bool
) -> None:
    from dataclasses import replace
    from molt.compiler_analysis.python_binding_facts import PythonStringAlternatives
    from molt.compiler_analysis.python_source_keys import python_node_source_key

    source = (
        "import sys\n"
        "def install(name, create):\n"
        "    alias = name\n"
        "    mod = create(name)\n"
        "    sys.modules[alias] = mod\n"
    )
    tree = ast.parse(source)
    owner = tree.body[1]
    assert isinstance(owner, ast.FunctionDef)
    domain = PythonStringAlternatives(
        frozenset({"asyncio.base_events", "asyncio.tasks"})
    )
    admission = seeded_admission(
        source,
        tree,
        module_name="sample",
        target_python=TargetPythonVersion(3, 15, 0),
    )
    policy = _source_import_scan._source_binding_policy(
        admission=admission,
        target_python=TargetPythonVersion(3, 15, 0),
        module_name="sample",
        namespace_premise=replace(
            WHOLE_PROGRAM,
            opaque_activation_sources=() if closed else None,
            code_rebinding=not closed,
        ),
        activation_argument_values=(
            (python_node_source_key(owner.args.args[0]), domain),
        ),
    )
    if opaque:
        policy = replace(policy, activation_argument_values=())
    bindings = analyze_source_bindings(source, policy=policy)
    # This prerequisite does not infer caller coverage. Supply the admitted
    # binding result at the scanner boundary to exercise its real key consumer.
    monkeypatch.setattr(
        _source_import_scan,
        "analyze_python_bindings",
        lambda *_args, **_kwargs: bindings,
    )
    scan = _source_import_scan._collect_imports_for_graph(
        tree,
        "sample",
        source_owner=python_node_source_key(owner),
        import_scan_mode="module_init",
        namespace_premise=replace(
            WHOLE_PROGRAM,
            opaque_activation_sources=() if closed else None,
            code_rebinding=not closed,
        ),
        target_python=TargetPythonVersion(3, 15, 0),
        ast_digest_admission=admission,
    )
    if closed:
        assert len(scan.source_values.cache_writes) == 1
        assert scan.source_values.cache_writes[0][1] == (
            None if opaque else tuple(sorted(domain.values))
        )
    else:
        # Finite local names cannot make an escaped activation's receiver exact.
        assert scan.source_values.cache_writes == ()
    # The registered name still participates; the joined argument grants no
    # exact constructor result or fresh-module substitution to either branch.
    creation = owner.body[1].value
    result = bindings.expression_result(creation)
    assert result.kind == "unknown" and not result.fresh_container


@pytest.mark.parametrize(
    "route", ["literal", "unknown", "escape", "empty", "keyword", "starred"]
)
def test_closed_local_literal_callers_remove_only_the_impossible_import(
    monkeypatch: pytest.MonkeyPatch, route: str
) -> None:
    import builtins
    from dataclasses import replace
    from types import ModuleType
    from molt.compiler_analysis import python_binding_flow as flow
    from molt.compiler_analysis.python_source_keys import (
        python_node_source_key,
    )

    calls = {
        "literal": "    helper('left')\n    helper('right')\n",
        "unknown": "    helper('left')\n    helper(value)\n",
        "escape": "    helper('left')\n    return helper\n",
        "empty": "    helper('left')\n    helper('')\n",
        "keyword": "    helper(name='left')\n    helper(name='right')\n",
        "starred": "    helper(*('left',))\n    helper('right')\n",
    }
    source = (
        "def outer(value=None):\n"
        "    def helper(name):\n"
        "        if name:\n            import chosen_leaf\n"
        "        else:\n            import fallback_leaf\n"
        + calls[route]
        + ("escaped = outer()\nescaped('')\n" if route == "escape" else "outer()\n")
    )
    tree = ast.parse(source)
    owner = tree.body[0].body[0]
    assert isinstance(owner, ast.FunctionDef)
    # This fixture is the complete closed program, with no external callback or
    # reflection. Both legs use the same admitted source and namespace custody.
    premise = replace(WHOLE_PROGRAM, opaque_activation_sources=())
    admission = seeded_admission(source, tree, module_name="entry")

    def scan() -> tuple[str, ...]:
        return _source_import_scan._collect_imports_for_graph(
            tree,
            "entry",
            source_owner=python_node_source_key(owner),
            import_scan_mode="module_init",
            namespace_premise=premise,
            ast_digest_admission=admission,
        ).imports

    # Isolate the existing core cache so each leg executes its real source scan.
    with monkeypatch.context() as baseline:
        baseline.setattr(flow, "_CORE_CACHE", flow._BindingCache())
        baseline.setattr(flow._Analyzer, "_local_literal_actuals", lambda *_args: {})
        before = scan()
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    after = scan()
    assert set(before) == {"chosen_leaf", "fallback_leaf"}
    assert set(after) == ({"chosen_leaf"} if route == "literal" else set(before))
    observed: list[str] = []
    with monkeypatch.context() as runtime:
        runtime.setattr(
            builtins,
            "__import__",
            lambda name, *_args, **_kwargs: (observed.append(name), ModuleType(name))[
                1
            ],
        )
        exec(compile(source, "<local-call-import-oracle>", "exec"), {})
    assert set(observed) <= set(after)
