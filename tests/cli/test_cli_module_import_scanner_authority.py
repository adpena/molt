from __future__ import annotations

from molt.compiler_analysis import python_import_scan as _source_import_scan

import ast
import inspect

import pytest

from tests.namespace_summary_test_support import seeded_admission

import molt.cli as cli
from molt.cli import module_graph
from molt.cli import module_import_scanner
from molt.compiler_analysis.python_imports import _StaticSourceExecutionRequest
from molt.compiler_analysis import python_binding_flow, python_source_keys
from molt.compiler_analysis.python_imports import UnresolvedStaticImportError
from molt.target_python import TargetPythonVersion

pytestmark = pytest.mark.usefixtures("host_syntax_facts")

_MODULE_IMPORT_SCANNER_NAMES = (
    "_IMPORT_SCAN_MODES",
    "_RUNTIME_IMPORT_PROTOCOL_IMPLEMENTATION_MODULES",
    "_RUNTIME_IMPORT_SUPPORT_ROOT_MODULES",
    "_DynamicRelativeImportDiscovery",
    "_collect_import_star_modules",
    "_collect_imports",
    "_collect_imports_for_graph",
    "_collect_import_scan_requests",
    "_collect_static_source_execution_requests",
    "_expand_static_package_all_star_children",
    "_complete_import_scan",
    "_module_graph_needs_runtime_import_support",
    "_module_init_scan_nodes",
    "_StaticImportCallPayload",
    "_static_module_all_exports",
    "_static_string_sequence",
    "_validate_import_scan_mode",
)

_MODULE_IMPORT_SCANNER_DEFINITIONS = (
    "_IMPORT_SCAN_MODES =",
    "_RUNTIME_IMPORT_PROTOCOL_IMPLEMENTATION_MODULES =",
    "_RUNTIME_IMPORT_SUPPORT_ROOT_MODULES =",
    "class _DynamicRelativeImportDiscovery:",
    "def _collect_import_star_modules(",
    "def _collect_imports(",
    "def _collect_imports_for_graph(",
    "def _collect_import_scan_requests(",
    "def _collect_static_source_execution_requests(",
    "def _expand_static_package_all_star_children(",
    "def _complete_import_scan(",
    "def _module_graph_needs_runtime_import_support(",
    "def _module_init_scan_nodes(",
    "class _StaticImportCallPayload:",
    "def _static_module_all_exports(",
    "def _static_string_sequence(",
    "def _validate_import_scan_mode(",
)


_SOURCE_IMPORT_NAMES = (
    "_DynamicRelativeImportDiscovery",
    "_IMPORT_SCAN_MODES",
    "_StaticImportCallPayload",
    "_collect_import_scan_requests",
    "_collect_import_star_modules",
    "_collect_imports",
    "_collect_imports_for_graph",
    "_collect_static_source_execution_requests",
    "_full_static_scan_nodes",
    "_module_import_scan_mode",
    "_module_init_scan_nodes",
    "_scan_nodes_for_import_mode",
    "_sealed_import_modules",
    "_source_body",
    "_source_expression_result",
    "_source_may_use_static_source_execution",
    "_source_parameter_bindings",
    "_static_module_all_exports",
    "_static_scan_nodes",
    "_static_string_sequence",
    "_validate_import_scan_mode",
)


def test_cli_module_import_scanner_authority_is_single_home() -> None:
    for name in _MODULE_IMPORT_SCANNER_NAMES:
        owner = (
            _source_import_scan
            if name in _SOURCE_IMPORT_NAMES
            else module_import_scanner
        )
        assert hasattr(owner, name)
        if owner is _source_import_scan:
            assert name not in vars(module_import_scanner)
        assert not hasattr(module_graph, name)
        assert not hasattr(cli, name)

    module_graph_source = inspect.getsource(module_graph)
    cli_source = inspect.getsource(cli)
    for marker in _MODULE_IMPORT_SCANNER_DEFINITIONS:
        assert marker not in module_graph_source
        assert marker not in cli_source


def test_default_argument_dunder_import_helper_is_in_static_closure() -> None:
    tree = ast.parse(
        "def load(name, importer=__import__):\n"
        "    return importer(name)\n"
        "load('pkg.leaf')\n"
    )

    assert "pkg.leaf" in _source_import_scan._collect_imports(tree)


def test_direct_synthetic_scans_retain_digest_fallback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    tree = ast.parse(
        "from pkg import *\n"
        "from importlib.util import spec_from_file_location\n"
        "spec_from_file_location('loaded', 'loaded.py')\n"
    )
    digest = python_source_keys.python_ast_digest
    calls = 0

    def record_digest(candidate: ast.AST) -> str:
        nonlocal calls
        calls += 1
        return digest(candidate)

    monkeypatch.setattr(python_source_keys, "python_ast_digest", record_digest)
    assert "pkg" in _source_import_scan._collect_imports(tree)
    assert _source_import_scan._collect_import_star_modules(tree) == ("pkg",)
    assert _source_import_scan._collect_static_source_execution_requests(
        tree, is_package=False
    ) == (_StaticSourceExecutionRequest("loaded", "loaded.py"),)
    assert calls == 3


def test_static_scan_uses_selected_target_annotation_policy() -> None:
    tree = ast.parse(
        "{}[(__package__ := 'target')]: "
        "globals().__setitem__('__package__', 'annotation')\n"
        "from . import *\n"
    )

    eager = _source_import_scan._collect_import_star_modules(
        tree,
        module_name="pkg.entry",
        target_python=TargetPythonVersion(3, 13, 0),
    )
    deferred = _source_import_scan._collect_import_star_modules(
        tree,
        module_name="pkg.entry",
        target_python=TargetPythonVersion(3, 14, 0),
    )

    assert eager == ("annotation",)
    assert deferred == ("target",)


@pytest.mark.parametrize(
    "iterable", ["['float96', 'float128']", "('float96',)", "'ab'"]
)
def test_iterating_a_constant_display_keeps_relative_imports_static(
    iterable: str,
) -> None:
    tree = ast.parse(f"for ta in {iterable}:\n    pass\nfrom . import lib\n")
    assert "pkg.lib" in _source_import_scan._collect_imports(
        tree, module_name="pkg", is_package=True, import_scan_mode="module_init"
    )


def test_constant_iteration_does_not_erase_body_callback_custody() -> None:
    # Retain the incoming NumPy-shaped witness, but not its old unsound static
    # expectation: getattr can execute a descriptor, and replacement/release
    # can call Python even though advancing the literal list cannot.

    static = ast.parse(
        "for ta in ['float96', 'float128']:\n"
        "    try:\n"
        "        globals()[ta] = getattr(_core, ta)\n"
        "    except AttributeError:\n"
        "        pass\n"
        "del ta\n"
        "from . import lib\n"
    )
    with pytest.raises(UnresolvedStaticImportError):
        _source_import_scan._collect_imports(
            static, module_name="pkg", is_package=True, import_scan_mode="module_init"
        )

    dynamic = ast.parse(
        "for ta in aliases():\n"
        "    globals()[ta] = getattr(_core, ta)\n"
        "from . import lib\n"
    )
    try:
        _source_import_scan._collect_imports(
            dynamic, module_name="pkg", is_package=True, import_scan_mode="module_init"
        )
    except UnresolvedStaticImportError:
        pass
    else:
        raise AssertionError("iteration over a call must keep runtime custody")


def test_iterating_a_name_bound_to_a_constant_display_stays_static() -> None:
    # Builtin kind survives a tracked builtin mutation, but not a callback that
    # can replace the module binding. No import-specific provenance set exists.
    tree = ast.parse(
        "env_added = []\n"
        "env_added.append('OPENBLAS_MAIN_FREE')\n"
        "for envkey in env_added:\n"
        "    pass\n"
        "from . import umath\n"
    )
    assert "pkg.umath" in _source_import_scan._collect_imports(
        tree, module_name="pkg", is_package=True, import_scan_mode="module_init"
    )


def test_body_reachability_rechecks_only_the_consumed_import_state() -> None:
    from dataclasses import replace

    from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise

    tree_source = (
        "from typing import TYPE_CHECKING as enabled\n"
        "if flag:\n    __package__ = 'other'\n"
        "def subject():\n    if enabled:\n        import widened\n"
    )
    tree = ast.parse(tree_source)
    owner = python_source_keys.python_node_source_key(tree.body[-1])
    closed = PythonNamespacePremise((), 0, 0, (), opaque_activation_sources=())

    def scan(
        premise: PythonNamespacePremise,
    ) -> _source_import_scan._ImportDiscoveryProjection:
        return _source_import_scan._collect_imports_for_graph(
            tree,
            "pkg.consumer",
            source_owner=owner,
            namespace_premise=premise,
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name="pkg.consumer"
            ),
        )

    with _source_import_scan.collect_scan_premise_reads(closed) as freeze:
        original = scan(closed)
    reads = freeze()

    # Writes of module metadata names meet names the fixpoint read, so the
    # read set refuses (a rescan, never a stale output) even though the
    # guarded import stays unreachable.
    metadata = replace(closed, foreign_writes=("__name__", "__package__", "__spec__"))
    assert original.imports == ()
    assert not reads.holds_under(metadata)
    assert scan(metadata) == original

    rebound = replace(closed, foreign_writes=("enabled",))
    assert not reads.holds_under(rebound)
    assert scan(rebound).imports == ("widened",)


def test_scan_reads_premise_only_through_recorded_questions() -> None:
    """Structural guard for the premise-read cutoff (HF-938 M1, I1): the
    import scan consults a namespace premise only through binding policies
    (recorded per fixpoint) and the recorded ``__all__`` export question, so
    no direct premise read can escape the read set."""
    import inspect

    source = inspect.getsource(_source_import_scan)
    tree = ast.parse(source)
    allowed = {"_all_export_answer", "holds_under"}
    leaks: list[tuple[str, int]] = []

    def visit(node: ast.AST, owner: str) -> None:
        for child in ast.iter_child_nodes(node):
            name = owner
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                name = child.name
            if (
                isinstance(child, ast.Attribute)
                and isinstance(child.value, ast.Name)
                and child.value.id in {"premise", "namespace_premise"}
                and child.attr != "scan_view"
                and name not in allowed
            ):
                leaks.append((name, child.lineno))
            visit(child, name)

    visit(tree, "<module>")
    assert leaks == []


def test_only_a_lexical_source_read_requests_the_discovery_projection() -> None:
    from unittest.mock import patch

    from molt.compiler_analysis.python_source_keys import python_node_source_key

    tree_source = (
        "def absolute():\n    import itertools\n"
        "def relative():\n    from .peer import one\n    from .peer import two\n"
    )
    tree = ast.parse(tree_source)
    with patch.object(
        _source_import_scan,
        "analyze_python_bindings",
        wraps=_source_import_scan.analyze_python_bindings,
    ) as analyses:
        absolute = _source_import_scan._collect_imports_for_graph(
            tree,
            "pkg.consumer",
            source_owner=python_node_source_key(tree.body[0]),
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name="pkg.consumer"
            ),
        )
        assert "itertools" in absolute.imports
        assert not any(
            call.kwargs["policy"].include_import_discovery
            for call in analyses.call_args_list
        )
        relative = _source_import_scan._collect_imports_for_graph(
            tree,
            "pkg.consumer",
            source_owner=python_node_source_key(tree.body[1]),
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name="pkg.consumer"
            ),
        )
        assert {"pkg.peer.one", "pkg.peer.two"} <= set(
            relative.dynamic_relative_import_candidates
        )
        assert (
            sum(
                call.kwargs["policy"].include_import_discovery
                for call in analyses.call_args_list
            )
            == 1
        )


def test_static_and_context_scans_share_one_binding_fixpoint(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    tree = ast.parse("if True:\n    from . import child\n")
    _source_import_scan._static_scan_nodes(tree, include_function_bodies=False)
    core = next(iter(flow._CORE_CACHE._ready.values()))
    assert not core.projections._ready
    for name in ("first", "second"):
        assert f"{name}.child" in _source_import_scan._collect_imports(
            tree, module_name=name, is_package=True, import_scan_mode="module_init"
        )
    assert flow.python_binding_core_computations() == 1
    assert len(core.projections._ready) == 2


def test_builtin_binding_does_not_survive_unknown_callbacks() -> None:
    # The incoming NumPy-shaped source crosses descriptor/comparison/call
    # boundaries. For example os.environ.__contains__ can replace env_added
    # with a custom iterator that changes __package__; list presence is not
    # custody of the later loaded binding.

    static = ast.parse(
        "env_added = []\n"
        "for envkey in ['OPENBLAS_MAIN_FREE']:\n"
        "    if envkey not in os.environ:\n"
        "        env_added.append(envkey)\n"
        "try:\n"
        "    from . import multiarray\n"
        "finally:\n"
        "    for envkey in env_added:\n"
        "        os.unsetenv(envkey)\n"
        "del envkey\n"
        "del env_added\n"
        "from . import umath\n"
    )
    with pytest.raises(UnresolvedStaticImportError):
        _source_import_scan._collect_imports(
            static, module_name="pkg", is_package=True, import_scan_mode="module_init"
        )

    rebound = ast.parse(
        "env_added = []\n"
        "env_added = discover()\n"
        "for envkey in env_added:\n"
        "    os.unsetenv(envkey)\n"
        "from . import umath\n"
    )
    try:
        _source_import_scan._collect_imports(
            rebound, module_name="pkg", is_package=True, import_scan_mode="module_init"
        )
    except UnresolvedStaticImportError:
        pass
    else:
        raise AssertionError("a name rebound to a call must keep runtime custody")


def test_callback_bearing_finally_retains_runtime_import_custody() -> None:
    # Keep the original incoming package-init shape. The same finally executes
    # on raised and normal paths; env_added is a live module binding across the
    # callback-bearing handler, not a permanently builtin import-scanner fact.

    raising = ast.parse(
        "env_added = []\n"
        "try:\n"
        "    from . import multiarray\n"
        "except ImportError as exc:\n"
        "    candidates = []\n"
        "    for path in __path__:\n"
        "        candidates.extend(f for f in os.listdir(path))\n"
        "    for f in discover():\n"
        "        candidates.append(f)\n"
        "    raise ImportError(candidates) from exc\n"
        "finally:\n"
        "    for envkey in env_added:\n"
        "        os.unsetenv(envkey)\n"
        "from . import umath\n"
    )
    with pytest.raises(UnresolvedStaticImportError):
        _source_import_scan._collect_imports(
            raising, module_name="pkg", is_package=True, import_scan_mode="module_init"
        )


def test_prior_import_requires_custody_even_when_its_handler_raises() -> None:
    raising_source = (
        "try:\n"
        "    from . import multiarray\n"
        "except ImportError:\n"
        "    for f in discover():\n"
        "        pass\n"
        "    raise\n"
        "from . import umath\n"
    )
    raising = ast.parse(raising_source)
    with pytest.raises(UnresolvedStaticImportError, match="runtime import custody"):
        _source_import_scan._collect_imports(
            raising, module_name="pkg", is_package=True, import_scan_mode="module_init"
        )
    projection = _source_import_scan._collect_imports_for_graph(
        raising,
        module_name="pkg",
        is_package=True,
        import_scan_mode="module_init",
        ast_digest_admission=seeded_admission(
            raising_source, raising, module_name="pkg", is_package=True
        ),
    )
    assert "pkg.multiarray" in projection.imports
    assert "pkg.umath" not in projection.imports
    assert "pkg.umath" in projection.dynamic_relative_import_candidates

    falls_through = ast.parse(
        "try:\n"
        "    from . import multiarray\n"
        "except ImportError:\n"
        "    for f in discover():\n"
        "        pass\n"
        "from . import umath\n"
    )
    try:
        _source_import_scan._collect_imports(
            falls_through,
            module_name="pkg",
            is_package=True,
            import_scan_mode="module_init",
        )
    except UnresolvedStaticImportError:
        pass
    else:
        raise AssertionError("a handler that completes normally still taints")


def test_rebound_package_path_is_not_builtin_iteration_provenance() -> None:
    tree = ast.parse(
        "__path__ = discover()\nfor path in __path__:\n    pass\nfrom . import child\n"
    )
    with pytest.raises(UnresolvedStaticImportError):
        _source_import_scan._collect_imports(
            tree, module_name="pkg", is_package=True, import_scan_mode="module_init"
        )


def test_callback_can_replace_a_previously_builtin_iterable() -> None:
    tree = ast.parse(
        "class Redirect:\n"
        "    def __iter__(self):\n"
        "        globals()['__package__'] = 'other'\n"
        "        return iter(())\n"
        "def replace():\n"
        "    global env_added\n"
        "    env_added = Redirect()\n"
        "env_added = []\n"
        "replace()\n"
        "for envkey in env_added:\n"
        "    pass\n"
        "from . import child\n"
    )
    with pytest.raises(UnresolvedStaticImportError):
        _source_import_scan._collect_imports(
            tree, module_name="pkg", is_package=True, import_scan_mode="module_init"
        )
