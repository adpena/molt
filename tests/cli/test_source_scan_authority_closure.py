from __future__ import annotations

from molt.compiler_analysis.python_import_scan import SourceImportPurpose


from molt.compiler_analysis import python_import_scan as _source_import_scan

import ast
from pathlib import Path


import pytest

from tests.namespace_summary_test_support import seeded_admission

from molt.cli import module_graph_cache as graph_cache
from molt.compiler_analysis.python_source_keys import python_node_source_key
from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.compiler_analysis.python_identity_catalog_generated import (
    PythonIdentity,
)
from molt.target_python import (
    _DEFAULT_TARGET_PYTHON_VERSION as PYTHON,
)
from tests.namespace_summary_test_support import analyze_source_bindings


# Synthetic fingerprints and cache-hit oracles need exclusive test cache state.
pytestmark = pytest.mark.usefixtures("isolated_molt_cache", "host_syntax_facts")


def _source(path: Path, source: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(source, encoding="utf-8")
    return path.resolve()


def test_persisted_import_inventory_separates_dynamic_relative_imports(
    tmp_path: Path,
) -> None:
    from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION

    source = _source(
        tmp_path / "pkg" / "owner.py",
        "import ssl\n__package__ = callback()\nfrom . import child\n",
    )
    counts = {}
    for _ in range(2):
        evidence = graph_cache._stdlib_intrinsic_source_facts(
            "pkg.owner",
            source,
            target_python=_DEFAULT_TARGET_PYTHON_VERSION,
            operation_counts=counts,
        ).import_evidence
        assert evidence.proven_modules == {"ssl"}
        (unresolved,) = evidence.unresolved_sites
        assert unresolved[1].fromlist == ("child",)
        assert unresolved[2].requires_runtime
    assert counts["intrinsic_source_hits"] == 1


def test_runtime_protocol_bit_tracks_activation_and_inventory() -> None:

    tree_source = "def invoke():\n    return __import__('leaf')\n"
    tree = ast.parse(tree_source)
    for mode in ("module_init", "full"):
        assert not _source_import_scan._collect_imports_for_graph(
            tree,
            "entry",
            import_scan_mode=mode,
            target_python=PYTHON,
            ast_digest_admission=seeded_admission(
                tree_source, tree, module_name="entry", target_python=PYTHON
            ),
        ).uses_runtime_import_protocol
    assert _source_import_scan._collect_imports_for_graph(
        tree,
        "entry",
        source_owner=python_node_source_key(tree.body[0]),
        import_scan_mode="module_init",
        target_python=PYTHON,
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="entry", target_python=PYTHON
        ),
    ).uses_runtime_import_protocol
    assert _source_import_scan._collect_imports_for_graph(
        tree,
        "entry",
        purpose=SourceImportPurpose.INVENTORY,
        target_python=PYTHON,
        ast_digest_admission=seeded_admission(
            tree_source, tree, module_name="entry", target_python=PYTHON
        ),
    ).uses_runtime_import_protocol
    parsed_admission = seeded_admission(
        "import leaf\n",
        ast.parse("import leaf\n"),
        module_name="entry",
        target_python=PYTHON,
    )
    assert not _source_import_scan._collect_imports_for_graph(
        parsed_admission.tree,
        "entry",
        target_python=PYTHON,
        ast_digest_admission=parsed_admission,
    ).uses_runtime_import_protocol


_NAMED_LAZY_CACHE = "    global Lazy\n    Lazy = 1\n    return Lazy\n"
_COMPUTED_LAZY_CACHE = "    globals()[name] = 1\n    return 1\n"


def test_synthetic_intrinsic_from_has_no_foreign_source_body_or_import_request() -> (
    None
):
    source = (
        "from pkg._intrinsics import require_intrinsic as take, _require_intrinsic, load_intrinsic, _load_intrinsic, runtime_active, unknown\n"
        "load=take('molt_importlib_import_module')\nload('leaf',None)\n"
    )
    tree = ast.parse(source)
    projection = _source_import_scan._collect_imports_for_graph(
        tree,
        module_name="entry",
        namespace_premise=PythonNamespacePremise((), 0, 0, ()),
        ast_digest_admission=seeded_admission(source, tree, module_name="entry"),
    )
    imports = list(projection.imports)
    assert not projection.source_bindings
    assert not any(name.startswith("pkg._intrinsics") for name in imports)
    assert imports == []
    assert projection.uses_runtime_import_protocol

    index = analyze_source_bindings(source)

    # Canonical callables carry local value provenance, even though synthetic
    # imports create no foreign source binding or deferred Python body.
    origins = index.expression_result(tree.body[1].value.func).source_origins
    callables = dict(index.source_callables)
    assert {callables[origin] for origin in origins} == {
        int(PythonIdentity.INTRINSICS_REQUIRE)
    }
    parsed_admission = seeded_admission(
        "import pkg._intrinsics\n",
        ast.parse("import pkg._intrinsics\n"),
        module_name="entry",
    )
    ordinary = _source_import_scan._collect_imports_for_graph(
        parsed_admission.tree,
        module_name="entry",
        ast_digest_admission=parsed_admission,
    ).imports
    assert "pkg._intrinsics" in ordinary
