from __future__ import annotations

from molt.compiler_analysis.python_import_scan import SourceImportPurpose


from molt.compiler_analysis import python_import_scan as _source_import_scan

import ast
from pathlib import Path


import pytest

from tests.namespace_summary_test_support import seeded_admission

from molt.cli import module_graph_cache as graph_cache
from molt.cli.module_source import PythonSourceSnapshot
from molt.compiler_analysis.python_imports import (
    _ImportScanRequests,
)
from molt.compiler_analysis.python_source_keys import python_node_source_key
from tests.namespace_summary_test_support import rust_namespace_summary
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


def test_persisted_import_scan_roundtrip_preserves_dynamic_discovery_fact(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    source = _source(tmp_path / "pkg" / "owner.py", "pass\n")
    monkeypatch.setattr(
        graph_cache,
        "_import_scan_tooling_fingerprint",
        lambda: "dynamic-relative-imports",
    )
    expected = _ImportScanRequests(
        ("ssl",),
        (),
        (),
        ("pkg.child",),
        True,
        namespace_summary=rust_namespace_summary(source.read_text(encoding="utf-8")),
    )

    graph_cache._write_persisted_import_scan(
        source,
        module_name="pkg.owner",
        is_package=False,
        import_scan_mode="full",
        scan=expected,
        snapshot=PythonSourceSnapshot.capture(source),
    )

    assert (
        graph_cache._read_persisted_import_scan_record(
            source,
            module_name="pkg.owner",
            is_package=False,
            import_scan_mode="full",
        )
        == expected
    )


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
