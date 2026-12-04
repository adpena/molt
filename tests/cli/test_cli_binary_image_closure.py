from __future__ import annotations

from molt.compilation_target import admit_target

from molt.cli.build_request import BuildRequest
from molt.cli.models import ImportScanAdmission


import ast
import copy
import hashlib
import json
import shutil
import time
from dataclasses import asdict, replace
from pathlib import Path

import pytest

from molt.cli import build_inputs as cli_build_inputs
from molt.cli import backend_ir_analysis_cache as cli_backend_ir_analysis_cache
from molt.cli import binary_image_analysis as cli_binary_image_analysis
from molt.cli import frontend_pipeline as cli_frontend_pipeline
from molt.cli.import_graph_record import _ReplayLocations, _redirects
from molt.cli import module_graph as cli_module_graph
from molt.cli import module_resolution as cli_module_resolution
from molt.cli import wrapper_build as cli_wrapper_build
from molt.cli.cache_keys import FunctionDigests
from molt.cli import function_records
from molt.cli.config_resolution import resolve_include_modules
from molt.cli.models import _ExternalPackageNativeArtifactPlan, _ImportPlan
from molt.cli.external_native import _ExternalPackageNativeArtifact
from molt.cli.source_extension_link_requirements import (
    SourceExtensionLinkRequirements,
)
from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION
from molt.compiler_analysis.backend_ir import backend_ir_binary_image_analysis_payload
from molt.compiler_analysis.backend_ir import backend_ir_allocation_categories
from molt.compiler_analysis.python_import_redirects import (
    ImportWriter,
    import_redirects,
)
from molt.compiler_analysis.python_source_keys import (
    PythonSourceKey,
    PythonSourceLocations,
)


def test_replayed_redirects_require_every_coalesced_writer_site() -> None:
    source: PythonSourceKey = (4, 15, 4, 25, "Subscript")
    operand: PythonSourceKey = (4, 15, 4, 18, "Name")
    writer = ImportWriter(
        "provider:4", "write of builtins.None", (operand, source), unanchored=False
    )
    redirects = import_redirects(
        global_writers=(writer,),
        guarded=(("target.a", writer, ("provider",)), ("target.b", writer, ())),
        spec_writers=(("builtins", writer),),
        import_hook_writers=(writer,),
    )
    payload = json.loads(json.dumps(asdict(redirects)))
    current = _ReplayLocations()
    current.by_module["provider"] = PythonSourceLocations(
        {3: 3, 5: 6}, key_overrides={source: source, operand: operand}
    )
    assert _redirects(payload, current) == redirects

    current.by_module["provider"] = PythonSourceLocations(
        {3: 3, 5: 6}, key_overrides={source: source}
    )
    with pytest.raises(ValueError, match="source line outside the recorded AST"):
        _redirects(payload, current)

    current.by_module["provider"] = PythonSourceLocations(
        {3: 3, 5: 6}, key_overrides={source: source, operand: operand}
    )
    mixed = import_redirects(
        global_writers=(writer, ImportWriter(writer.site, writer.construct))
    )
    with pytest.raises(ValueError, match="source line outside the recorded AST"):
        _redirects(json.loads(json.dumps(asdict(mixed))), current)


def test_image_capture_events_use_shared_positive_local_operand_facts() -> None:
    for kind in ["add", "index", "get_attr_name", "future_callback"]:
        assert "heap_exposure" in backend_ir_allocation_categories(
            {"kind": kind, "args": ["obj"]}
        )
    for kind in ["inc_ref", "release", "copy", "is"]:
        assert "heap_exposure" not in backend_ir_allocation_categories(
            {"kind": kind, "args": ["obj"]}
        )
    assert "heap_exposure" not in backend_ir_allocation_categories(
        {"kind": "call", "args": []}
    )


def _resolve_entry(
    project_root: Path,
    *,
    file_path: str | None = None,
    module: str | None = None,
    build_config: dict[str, object] | None = None,
):
    return cli_build_inputs._resolve_build_entry(
        file_path=file_path,
        module=module,
        project_root=project_root,
        cwd_root=project_root,
        stdlib_root=cli_module_resolution._stdlib_root_path(),
        respect_pythonpath=False,
        json_output=False,
        build_config=build_config,
        source_cwd=project_root,
    )


def _materialize_plan(
    project_root: Path,
    entry_path: Path,
    entry_module: str,
    *,
    image_scope=None,
    include_modules: tuple[str, ...] = (),
):
    entry_tree = ast.parse(
        entry_path.read_text(encoding="utf-8"), filename=str(entry_path)
    )
    module_reasons: dict[str, set[str]] = {}
    prepared, error = cli_module_graph._prepare_entry_module_graph(
        source_path=entry_path,
        entry_module=entry_module,
        module_roots=[project_root],
        stdlib_root=cli_module_resolution._stdlib_root_path(),
        project_root=project_root,
        entry_tree=entry_tree,
        diagnostics_enabled=False,
        module_reasons=module_reasons,
        json_output=False,
        target=admit_target("native"),
        image_scope=image_scope,
        target_sys_platform=None,
        include_modules=include_modules,
    )
    assert error is None
    assert prepared is not None
    return cli_module_graph._materialize_import_plan(
        prepared_module_graph=prepared,
        module_reasons=module_reasons,
        stdlib_root=cli_module_resolution._stdlib_root_path(),
        artifacts_root=project_root / "tmp" / "closure-test",
        entry_module=entry_module,
        diagnostics_enabled=False,
    )


def _prepare_analysis_for_plan(project_root: Path, import_plan):
    analysis, error = cli_frontend_pipeline._prepare_frontend_analysis(
        module_graph=import_plan.module_graph,
        scan_authority=import_plan.scan_authority,
        module_graph_metadata=import_plan.module_graph_metadata,
        module_resolution_cache=import_plan.module_resolution_cache,
        roots=list(import_plan.roots),
        stdlib_root=import_plan.stdlib_root,
        stdlib_allowlist=set(import_plan.stdlib_allowlist),
        project_root=project_root,
        entry_module=import_plan.image_scope.entry_module,
        json_output=False,
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
        dependency_known_modules=import_plan.known_modules,
        runtime_import_scan_custody=import_plan.runtime_import_scan_custody,
    )
    assert error is None
    assert analysis is not None
    return analysis


def test_production_import_query_closure_matches_clean_and_cached_graphs(
    tmp_path: Path,
) -> None:
    entry = tmp_path / "app.py"
    entry.write_text(
        "import importlib\nimport peer\nprint(importlib.import_module('peer').value)\n",
        encoding="utf-8",
    )
    (tmp_path / "peer.py").write_text("value = 7\n", encoding="utf-8")
    cold = _materialize_plan(tmp_path, entry, "app")
    warm = _materialize_plan(tmp_path, entry, "app")
    assert cold.module_graph == warm.module_graph
    assert cold.scan_authority == warm.scan_authority
    assert cold.runtime_import_scan_custody == warm.runtime_import_scan_custody
    assert cold.import_query_closure is not None
    assert warm.import_query_closure is not None
    cold_rows = {
        row.query: row.result for row in cold.import_query_closure.observations
    }
    warm_rows = {
        row.query: row.result for row in warm.import_query_closure.observations
    }
    assert cold_rows == warm_rows
    assert {"app", "peer"} <= {query.module_name for query in cold_rows}
    assert all(query.source_lease is not None for query in cold_rows)
    admissions = {
        admission
        for row in warm.import_query_closure.observations
        for admission in row.admissions
    }
    assert ImportScanAdmission.PERSISTED in admissions
    assert any(query.runtime_custody is not None for query in cold_rows)
    cold.import_query_closure.validate()
    warm.import_query_closure.validate()
    missing_peer = replace(
        warm.import_query_closure,
        observations=tuple(
            row
            for row in warm.import_query_closure.observations
            if row.query.module_name != "peer"
        ),
    )
    with pytest.raises(ValueError, match="lost source authority: 'peer'"):
        missing_peer.validate(warm.scan_authority)


def test_retained_graph_revalidates_rust_callable_publications(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.cli import import_graph_record, module_stdlib_policy
    from molt.cli.frontend_record_files import FrontendRecordFiles
    from molt.cli.models import _ImportAdmissionPolicy, RuntimeImportMachinery

    entry = tmp_path / "app.py"
    entry.write_text(
        "import peer\nprint(peer.inspect_box(peer.make()))\n", encoding="utf-8"
    )
    peer = tmp_path / "peer.py"
    source = (
        "class Box:\n"
        "    def value(self): return 7\n"
        "def make(): return Box()\n"
        "def inspect_box(obj): return obj.value()\n"
    )
    peer.write_text(source, encoding="utf-8")
    resolved, error = _resolve_entry(tmp_path, file_path=str(entry))
    assert error is None and resolved is not None
    context = import_graph_record.ImportGraphContext(
        resolved,
        _ImportAdmissionPolicy(),
        admit_target("native"),
        _DEFAULT_TARGET_PYTHON_VERSION,
        None,
        cli_module_resolution._stdlib_root_path(),
        "standard",
        (),
        RuntimeImportMachinery.PYTHON,
        frozenset(module_stdlib_policy._stdlib_allowlist()),
        0,
    )
    files = FrontendRecordFiles(tmp_path / "publication-cache")
    monkeypatch.setattr(import_graph_record, "frontend_record_files", lambda: files)
    fresh = _materialize_plan(tmp_path, entry, "app", image_scope=resolved.image_scope)
    used = fresh.module_resolution_cache.import_publications
    assert {entry, peer} <= {path for path, _ in used}
    import_graph_record.publish_import_graph(fresh, context)
    unchanged = import_graph_record.replay_import_graph(context)
    assert unchanged is not None
    assert unchanged.scan_authority == fresh.scan_authority

    peer.write_text("\n" + source, encoding="utf-8")
    moved = import_graph_record.replay_import_graph(context)
    assert moved is not None
    fresh_moved = _materialize_plan(
        tmp_path, entry, "app", image_scope=resolved.image_scope
    )
    assert moved.closure_payload() == fresh_moved.closure_payload()
    assert any(
        path == peer for path, _ in moved.module_resolution_cache.import_publications
    )

    peer.write_text("\n" + source + "inspect_box = print\n", encoding="utf-8")
    assert import_graph_record.replay_import_graph(context) is None


@pytest.mark.slow
def test_persisted_import_graph_replays_body_edit_and_refuses_new_demand(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import json

    from molt.cli import (
        import_graph_record,
        module_graph_discovery,
        module_stdlib_policy,
    )
    from molt.cli.frontend_record_files import FrontendRecordFiles, record_digest
    from molt.exact_json import encode_frontend_payload
    from molt.cli.models import _ImportAdmissionPolicy, RuntimeImportMachinery
    from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION

    entry = tmp_path / "app.py"
    entry.write_text(
        "import peer\nprint(peer.compute())\npeer.late_label = 11\n",
        encoding="utf-8",
    )
    peer = tmp_path / "peer.py"
    peer_source = (
        "import sys\n"
        "def compute():\n"
        "    sys.modules['relocated_victim'] = sys\n"
        "    return {{'old_label': {} }}\n"
    )
    peer.write_text(peer_source.format(5), encoding="utf-8")
    resolved, error = _resolve_entry(tmp_path, file_path=str(entry))
    assert error is None and resolved is not None
    context = import_graph_record.ImportGraphContext(
        resolved,
        _ImportAdmissionPolicy(),
        admit_target("native"),
        _DEFAULT_TARGET_PYTHON_VERSION,
        None,
        cli_module_resolution._stdlib_root_path(),
        "standard",
        (),
        RuntimeImportMachinery.PYTHON,
        frozenset(module_stdlib_policy._stdlib_allowlist()),
        0,
    )
    cold = _materialize_plan(tmp_path, entry, "app", image_scope=resolved.image_scope)
    files = FrontendRecordFiles(tmp_path / "graph-cache")
    monkeypatch.setattr(import_graph_record, "frontend_record_files", lambda: files)
    key = record_digest(
        encode_frontend_payload(context.payload(), sort_keys=True, allow_nan=False)
    )

    def refuse_publication(*args: object, **kwargs: object) -> None:
        raise OSError("unavailable cache store")

    with monkeypatch.context() as patch:
        patch.setattr(FrontendRecordFiles, "put", refuse_publication)
        import_graph_record.publish_import_graph(cold, context)
        assert import_graph_record.replay_import_graph(context) is None

    import_graph_record.publish_import_graph(cold, context)
    stored = files.get("import-graph", key, max_bytes=16 * 1024 * 1024)
    assert stored is not None
    assert (
        import_graph_record.replay_import_graph(
            replace(
                context, stdlib_allowlist=context.stdlib_allowlist | {"new_policy_name"}
            )
        )
        is None
    )
    assert (
        import_graph_record.replay_import_graph(
            replace(context, normal_none_intrinsics=1)
        )
        is None
    )
    for defect in (
        "schema",
        "producer",
        "context",
        "topology",
        "observers",
        "digest",
        "source_index",
        "source_size",
        "authority_premise",
    ):
        damaged = json.loads(stored.payload)
        if defect == "schema":
            damaged["schema"] -= 1
        elif defect == "producer":
            damaged["producer"] = "obsolete producer"
        elif defect == "context":
            damaged["context"]["roots"].append(str(tmp_path / "other"))
        elif defect == "topology":
            damaged["topology"]["probes"] *= 2
        elif defect == "digest":
            damaged["result_digests"][0] = "invalid"
        elif defect == "source_index":
            damaged["queries"][0][0] = len(damaged["query_sources"])
        elif defect == "source_size":
            damaged["query_sources"][0][2] += 1
        elif defect == "authority_premise":
            damaged["authority"][0]["namespace_premise"] = -1
        else:
            peers = {
                index
                for index, row in enumerate(damaged["query_sources"])
                if row[3] == "peer"
            }
            assert peers
            damaged["queries"] = [
                row for row in damaged["queries"] if row[0] not in peers
            ]
        assert files.put("import-graph", key, json.dumps(damaged).encode())
        assert import_graph_record.replay_import_graph(context) is None, defect

    assert files.put("import-graph", key, stored.payload)
    with monkeypatch.context() as patch:
        # The Rust syntax facts producer decides the premises; another one
        # re-derives them (HF-900: a producer change replayed stale reflection).
        patch.setattr(
            import_graph_record.SyntaxFactsTable,
            "producer_fingerprint",
            lambda self: "another syntax facts producer",
        )
        assert import_graph_record.replay_import_graph(context) is None
    peer.write_text(peer_source.format(7), encoding="utf-8")
    edit_work = cli_module_resolution._ImportScanDiagnostics()
    replayed = import_graph_record.replay_import_graph(
        replace(context, scan_diagnostics=edit_work)
    )
    assert replayed is not None
    assert edit_work.graph_stage_sec.keys() == {"replay", "publication"}
    assert all(seconds > 0 for seconds in edit_work.graph_stage_sec.values())
    peer_work = edit_work.payload(replayed.import_query_closure)["peer"]
    assert peer_work["loads"]
    assert peer_work["load_seconds"] > 0
    assert peer_work["load_seconds_by_admission"].keys() == peer_work["loads"].keys()
    assert sum(peer_work["load_seconds_by_admission"].values()) == pytest.approx(
        peer_work["load_seconds"]
    )
    fresh = _materialize_plan(tmp_path, entry, "app", image_scope=resolved.image_scope)
    assert replayed.closure_payload() == fresh.closure_payload()
    assert replayed.scan_authority == fresh.scan_authority

    def unexpected_rebuild(*args: object, **kwargs: object) -> None:
        pytest.fail("equivalent replay rescanned a body or unexpectedly republished")

    with monkeypatch.context() as patch:
        patch.setattr(FrontendRecordFiles, "put", unexpected_rebuild)
        patch.setattr(
            module_graph_discovery, "_load_module_import_scan", unexpected_rebuild
        )
        again = import_graph_record.replay_import_graph(context)
        assert again is not None
        assert again.closure_payload() == fresh.closure_payload()

    # Move a demanded body and its end position without changing syntax.
    moved_source = "\n" + peer_source.replace("compute():\n", "compute():\n\n")
    peer.write_text(moved_source.format(7), encoding="utf-8")
    move_work = cli_module_resolution._ImportScanDiagnostics()
    with monkeypatch.context() as patch:
        patch.setattr(
            module_graph_discovery, "_load_module_import_scan", unexpected_rebuild
        )
        moved = import_graph_record.replay_import_graph(
            replace(context, scan_diagnostics=move_work)
        )
    assert moved is not None
    peer_work = move_work.payload(moved.import_query_closure)["peer"]
    assert peer_work["loads"] == {}
    assert peer_work["observations"] > 0
    fresh_moved = _materialize_plan(
        tmp_path, entry, "app", image_scope=resolved.image_scope
    )
    assert moved.closure_payload() == fresh_moved.closure_payload()
    assert moved.scan_authority == fresh_moved.scan_authority
    assert moved.scan_authority != fresh.scan_authority
    original_writers = fresh.settled_graph.namespace_import_redirects.redirect(
        "relocated_victim"
    )
    moved_writers = moved.settled_graph.namespace_import_redirects.redirect(
        "relocated_victim"
    )
    assert any(writer.site == "peer:3" for writer in original_writers)
    assert any(writer.site == "peer:5" for writer in moved_writers)

    # A second relocation uses the republished record and its current lease.
    moved_source = "\n" + moved_source
    peer.write_text(moved_source.format(7), encoding="utf-8")
    with monkeypatch.context() as patch:
        patch.setattr(
            module_graph_discovery, "_load_module_import_scan", unexpected_rebuild
        )
        moved_again = import_graph_record.replay_import_graph(context)
    assert moved_again is not None
    moved_again.import_query_closure.validate(moved_again.scan_authority)
    assert any(
        writer.site == "peer:6"
        for writer in moved_again.settled_graph.namespace_import_redirects.redirect(
            "relocated_victim"
        )
    )
    # A value edit can still compare freshly scanned results in that layout.
    # A new spelling with no foreign writer can shift the source columns
    # without changing any graph-facing result.
    peer.write_text(
        moved_source.format(123456).replace("old_label", "longer_result_label"),
        encoding="utf-8",
    )
    edited_after_move = import_graph_record.replay_import_graph(context)
    assert edited_after_move is not None
    fresh_edited = _materialize_plan(
        tmp_path, entry, "app", image_scope=resolved.image_scope
    )
    assert edited_after_move.scan_authority == fresh_edited.scan_authority

    assert (
        "late_label"
        in fresh_edited.module_resolution_cache.import_foreign_writes["peer"]
    )
    peer.write_text(
        moved_source.format(123456).replace("old_label", "late_label"),
        encoding="utf-8",
    )
    assert import_graph_record.replay_import_graph(context) is None

    peer.write_text(
        "\ndef compute():\n    import new_demand\n    return 7\n", encoding="utf-8"
    )
    (tmp_path / "new_demand.py").write_text("VALUE = 1\n", encoding="utf-8")
    assert import_graph_record.replay_import_graph(context) is None
    changed = _materialize_plan(
        tmp_path, entry, "app", image_scope=resolved.image_scope
    )
    assert "new_demand" in changed.module_graph
    peer.write_text(peer_source.format(7), encoding="utf-8")
    package = tmp_path / "peer"
    package.mkdir()
    provider = package / "__init__.py"
    provider.write_text("def compute():\n    return 9\n", encoding="utf-8")
    assert import_graph_record.replay_import_graph(context) is None
    shadowed = _materialize_plan(
        tmp_path, entry, "app", image_scope=resolved.image_scope
    )
    assert shadowed.module_graph["peer"] == provider
    import_graph_record.publish_import_graph(shadowed, context)
    provider.unlink()
    package.rmdir()
    assert import_graph_record.replay_import_graph(context) is None
    unshadowed = _materialize_plan(
        tmp_path, entry, "app", image_scope=resolved.image_scope
    )
    assert unshadowed.module_graph["peer"] == peer


@pytest.mark.parametrize(
    "change",
    ["expression", "rebound", "new_import", "owner_padding", "owner_withdrawal"],
)
def test_discovery_edit_validates_new_effects_and_withdraws_source_generation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, change: str
) -> None:
    from molt.cli import import_graph_record, module_stdlib_policy
    from molt.cli.frontend_record_files import FrontendRecordFiles
    from molt.cli.models import _ImportAdmissionPolicy, RuntimeImportMachinery
    from molt.cli.syntax_facts import default_syntax_facts_table

    entry = tmp_path / "app.py"
    provider = tmp_path / "provider.py"
    provider_source = (
        "def result():\n"
        + ("    if 1:\n        import late\n" if change == "owner_withdrawal" else "")
        + "    return 42\n"
        + "def hook(name):\n    print(__import__(name).value)\n"
    )
    provider.write_text(provider_source, encoding="utf-8")
    (tmp_path / "late.py").write_text("value = 'LATE'\n", encoding="utf-8")
    original = (
        "from provider import result\n"
        + ("from provider import hook as observe\n" if change == "rebound" else "")
        + "def main():\n    print(result())\n"
        + "if __name__ == '__main__':\n    main()\n"
    )
    entry.write_text(original, encoding="utf-8")
    resolved, error = _resolve_entry(tmp_path, file_path=str(entry))
    assert error is None and resolved is not None
    context = import_graph_record.ImportGraphContext(
        resolved,
        _ImportAdmissionPolicy(),
        admit_target("native"),
        _DEFAULT_TARGET_PYTHON_VERSION,
        None,
        cli_module_resolution._stdlib_root_path(),
        "standard",
        (),
        RuntimeImportMachinery.PYTHON,
        frozenset(module_stdlib_policy._stdlib_allowlist()),
        0,
        syntax_facts=default_syntax_facts_table(),
    )
    files = FrontendRecordFiles(tmp_path / "graph-cache")
    monkeypatch.setattr(import_graph_record, "frontend_record_files", lambda: files)

    def fresh() -> _ImportPlan:
        return _materialize_plan(
            tmp_path, entry, "app", image_scope=resolved.image_scope
        )

    initial = fresh()
    assert ("late" in initial.module_graph) == (change == "owner_withdrawal")
    import_graph_record.publish_import_graph(initial, context)
    if change == "owner_padding":
        provider.write_text(
            provider_source.replace("    return 42", "    pass\n    return 42"),
            encoding="utf-8",
        )
    elif change == "owner_withdrawal":
        provider.write_text(
            provider_source.replace("    if 1:", "    if 0:"), encoding="utf-8"
        )
    else:
        inserted = {
            "expression": "print('marker')",
            "rebound": "observe('late')",
            "new_import": "import late\nprint(late.value)",
        }[change]
        entry.write_text(
            original.replace("if __name__", inserted + "\n\nif __name__"),
            encoding="utf-8",
        )
    replayed = import_graph_record.replay_import_graph(context)
    current = fresh()
    if change in {"expression", "owner_padding"}:
        assert replayed is not None
        assert replayed.scan_authority == current.scan_authority
        assert replayed.closure_payload() == current.closure_payload()
    else:
        assert replayed is None
        assert ("late" in current.module_graph) == (change != "owner_withdrawal")
        import_graph_record.publish_import_graph(current, context)

    entry.write_text(original, encoding="utf-8")
    provider.write_text(provider_source, encoding="utf-8")
    restored = import_graph_record.replay_import_graph(context)
    assert restored is not None
    assert restored.scan_authority == initial.scan_authority
    assert restored.closure_payload() == initial.closure_payload()


def test_project_config_entry_file_defines_binary_image_scope(tmp_path: Path) -> None:
    entry = tmp_path / "app.py"
    entry.write_text("value = 1\n", encoding="utf-8")

    resolved, error = _resolve_entry(
        tmp_path,
        build_config={"entry-file": "app.py"},
    )

    assert error is None
    assert resolved is not None
    assert resolved.entry_module == "app"
    assert resolved.image_scope is not None
    assert resolved.image_scope.kind == "project_entry_script"
    assert resolved.image_scope.selector_source == "config:entry-file"
    assert resolved.image_scope.diagnostic_payload()["root_modules"] == ["app"]


def test_project_config_entry_module_package_defines_binary_image_scope(
    tmp_path: Path,
) -> None:
    package = tmp_path / "pkg"
    package.mkdir()
    (package / "__init__.py").write_text("value = 1\n", encoding="utf-8")
    (package / "__main__.py").write_text("from . import value\n", encoding="utf-8")

    resolved, error = _resolve_entry(
        tmp_path,
        build_config={"entry-module": "pkg"},
    )

    assert error is None
    assert resolved is not None
    assert resolved.entry_module == "pkg.__main__"
    assert resolved.image_scope is not None
    assert resolved.image_scope.kind == "project_entry_package"
    assert resolved.image_scope.selector_source == "config:entry-module"


def test_cli_entry_overrides_project_config_entry(tmp_path: Path) -> None:
    config_entry = tmp_path / "configured.py"
    cli_entry = tmp_path / "chosen.py"
    config_entry.write_text("value = 'config'\n", encoding="utf-8")
    cli_entry.write_text("value = 'cli'\n", encoding="utf-8")

    resolved, error = _resolve_entry(
        tmp_path,
        file_path=str(cli_entry),
        build_config={"entry-file": "configured.py"},
    )

    assert error is None
    assert resolved is not None
    assert resolved.entry_module == "chosen"
    assert resolved.image_scope is not None
    assert resolved.image_scope.kind == "entry_script"
    assert resolved.image_scope.selector_source == "cli:file"


def test_project_config_rejects_ambiguous_entry_selectors(tmp_path: Path) -> None:
    (tmp_path / "app.py").write_text("value = 1\n", encoding="utf-8")
    selector, selector_error = cli_build_inputs._resolve_build_entry_selector(
        file_path=None,
        module=None,
        project_root=tmp_path,
        build_config={"entry-file": "app.py", "entry-module": "pkg"},
    )

    resolved, error = _resolve_entry(
        tmp_path,
        build_config={"entry-file": "app.py", "entry-module": "pkg"},
    )

    assert selector is None
    assert selector_error is not None
    assert "multiple entry selectors" in selector_error
    assert resolved is None
    assert error is not None


def test_import_plan_classifies_binary_image_closure(tmp_path: Path) -> None:
    entry = tmp_path / "app.py"
    helper = tmp_path / "helper.py"
    entry.write_text("import helper\nvalue = helper.VALUE\n", encoding="utf-8")
    helper.write_text("VALUE = 7\n", encoding="utf-8")

    import_plan = _materialize_plan(tmp_path, entry, "app")
    payload = import_plan.closure_payload()

    assert "app" in import_plan.declared_root_modules
    assert "helper" not in import_plan.declared_root_modules
    assert {"app", "helper"}.issubset(import_plan.entry_reachable_modules)
    assert import_plan.direct_call_modules == frozenset(import_plan.module_graph)
    assert payload["image"]["entry_module"] == "app"
    assert {"app", "helper"}.issubset(payload["known_modules"])
    assert payload["compile_modules"] == sorted(import_plan.module_graph)
    assert "direct_call_modules" not in payload
    assert "helper" not in payload["declared_root_modules"]


def test_project_config_include_module_keeps_compile_scope_in_image_closure(
    tmp_path: Path,
) -> None:
    entry = tmp_path / "app.py"
    helper = tmp_path / "helper.py"
    package = tmp_path / "pkg"
    runtime = package / "runtime"
    runtime.mkdir(parents=True)
    entry.write_text("import helper\nprint('APP', helper.VALUE)\n", encoding="utf-8")
    helper.write_text("VALUE = 42\n", encoding="utf-8")
    (package / "__init__.py").write_text("value = 'pkg'\n", encoding="utf-8")
    (runtime / "__init__.py").write_text("value = 'runtime'\n", encoding="utf-8")
    (runtime / "ops_cpu.py").write_text(
        "import base64\nENCODE = base64.b64encode\n", encoding="utf-8"
    )
    (tmp_path / "unreferenced.py").write_text("VALUE = 'dead'\n", encoding="utf-8")
    build_config = {"entry-file": "app.py", "include-modules": ["pkg.runtime.ops_cpu"]}

    resolved, error = _resolve_entry(tmp_path, build_config=build_config)
    assert error is None
    assert resolved is not None
    assert resolved.image_scope is not None

    import_plan = _materialize_plan(
        tmp_path,
        entry,
        resolved.entry_module,
        image_scope=resolved.image_scope,
        include_modules=resolve_include_modules(flag=(), build_cfg=build_config),
    )

    assert import_plan.image_scope.kind == "project_entry_script"
    assert import_plan.image_scope.selector_source == "config:entry-file"
    assert import_plan.image_scope.diagnostic_payload()["root_modules"] == [
        "app",
        "pkg.runtime.ops_cpu",
    ]
    # The include module's package parents are compiled with it (R4).
    assert {
        "app",
        "helper",
        "pkg",
        "pkg.runtime",
        "pkg.runtime.ops_cpu",
        "base64",
    }.issubset(import_plan.direct_call_modules)
    assert "pkg.runtime.ops_cpu" in import_plan.declared_root_modules
    assert "unreferenced" not in import_plan.known_modules
    assert import_plan.direct_call_modules <= import_plan.known_modules


def test_wrapper_build_cache_input_uses_include_module_closure_plan(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        cli_wrapper_build, "_cache_fingerprint", lambda **_kwargs: "compiler"
    )
    monkeypatch.setattr(
        cli_wrapper_build, "_cache_tooling_fingerprint", lambda: "tooling"
    )
    entry = tmp_path / "app.py"
    package = tmp_path / "pkg"
    runtime = package / "runtime"
    runtime.mkdir(parents=True)
    entry.write_text("value = 'entry'\n", encoding="utf-8")
    (package / "__init__.py").write_text("value = 'pkg'\n", encoding="utf-8")
    (runtime / "__init__.py").write_text("value = 'runtime'\n", encoding="utf-8")
    (runtime / "ops_cpu.py").write_text(
        "import base64\nVALUE = base64.b64encode\n", encoding="utf-8"
    )
    resolved, error = _resolve_entry(tmp_path, file_path=str(entry))
    assert error is None
    assert resolved is not None

    cache_input = cli_wrapper_build._wrapper_build_cache_input(
        request=BuildRequest(
            file_path=None,
            stdlib_profile="auto",
            python_version=resolved.target_python.short,
            include_modules=("pkg.runtime.ops_cpu",),
        ),
        resolved_build_entry=resolved,
        build_args=["--target", "native", "--include-module=pkg.runtime.ops_cpu"],
        env={},
        project_root=tmp_path,
    )

    assert cache_input is not None
    payload, _cache_key = cache_input
    modules = {
        item["module"]
        for item in payload["module_sources"]
        if item["kind"] == "python_source"
    }
    assert {"app", "pkg.runtime.ops_cpu", "base64"}.issubset(modules)
    assert payload["binary_image"]["entry_module"] == "app"
    closure = payload["binary_image_closure"]
    assert closure["image"] == payload["binary_image"]
    assert closure["image"]["root_modules"] == ["app", "pkg.runtime.ops_cpu"]
    assert {"app", "pkg.runtime.ops_cpu", "base64"}.issubset(closure["known_modules"])
    assert closure["compile_modules"] == closure["known_modules"]
    assert "pkg.runtime.ops_cpu" in closure["declared_root_modules"]


@pytest.mark.parametrize(
    "policy_env",
    [
        {"MOLT_CAPABILITIES": "fs.read"},
        {"MOLT_RESOURCE_MAX_MEMORY": "1MB"},
        {"MOLT_AUDIT_ENABLED": "1", "MOLT_AUDIT_SINK": "jsonl"},
        {"MOLT_IO_MODE": "virtual"},
    ],
)
def test_wrapper_complete_binary_cache_tracks_policy_with_same_source_graph(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    policy_env: dict[str, str],
) -> None:
    monkeypatch.setattr(
        cli_wrapper_build, "_cache_fingerprint", lambda **_kwargs: "compiler"
    )
    monkeypatch.setattr(
        cli_wrapper_build, "_cache_tooling_fingerprint", lambda: "tooling"
    )
    entry = tmp_path / "app.py"
    entry.write_text("value = 7\n", encoding="utf-8")
    resolved, error = _resolve_entry(tmp_path, file_path=str(entry))
    assert error is None and resolved is not None
    base_env = {"MOLT_CAPABILITY_TIER": "none", "MOLT_CAPABILITIES": ""}
    common = dict(
        request=BuildRequest(file_path=None, stdlib_profile="auto"),
        resolved_build_entry=resolved,
        build_args=["--target", "native"],
        project_root=tmp_path,
    )
    base = cli_wrapper_build._wrapper_build_cache_input(env=base_env, **common)
    changed = cli_wrapper_build._wrapper_build_cache_input(
        env={**base_env, **policy_env}, **common
    )
    assert base is not None and changed is not None
    base_payload, base_key = base
    changed_payload, changed_key = changed
    assert base_payload["module_sources"] == changed_payload["module_sources"]
    assert (
        base_payload["binary_image_closure"] == changed_payload["binary_image_closure"]
    )
    assert base_key != changed_key


def test_build_diagnostics_emits_final_binary_image_closure(
    tmp_path: Path,
) -> None:
    entry = tmp_path / "app.py"
    helper = tmp_path / "helper.py"
    entry.write_text("import helper\nvalue = helper.VALUE\n", encoding="utf-8")
    helper.write_text("VALUE = 7\n", encoding="utf-8")
    import_plan = _materialize_plan(tmp_path, entry, "app")
    # A compiled set smaller than the known set exercises the analysis split.
    narrowed_plan = replace(import_plan, direct_call_modules=frozenset({"app"}))
    callbacks = cli_frontend_pipeline._prepare_build_callbacks(
        frontend_module_timings=[],
        frontend_timing_enabled=False,
        frontend_timing_raw="",
        frontend_timing_threshold=0.0,
        json_output=False,
        diagnostics_enabled=True,
        diagnostics_start=time.perf_counter(),
        phase_starts={},
        module_graph=import_plan.module_graph,
        module_graph_operation_counts=dict(import_plan.module_graph_operation_counts),
        module_reasons={"app": {"entry_root"}, "helper": {"entry_closure"}},
        allocation_diagnostics_enabled=False,
        frontend_parallel_details={},
        profile="dev",
        backend_daemon_health=None,
        backend_daemon_cached=None,
        backend_daemon_cache_tier=None,
        backend_daemon_config_digest=None,
        diagnostics_path_spec="",
        artifacts_root=tmp_path / "tmp" / "diagnostics",
        image_scope=import_plan.image_scope,
        entry_module="app",
        entry_path=entry,
    )
    callbacks.set_binary_image_closure_payload(narrowed_plan.closure_payload())
    callbacks.record_binary_image_analysis(
        "frontend",
        {"source_ast": {"compile_module_count": 1}},
    )

    payload, diagnostics_path = callbacks.build_diagnostics_payload()

    assert diagnostics_path is None
    assert payload is not None
    assert payload["binary_image"] == payload["binary_image_closure"]["image"]
    assert payload["entry"] == {"module": "app", "path": str(entry)}
    assert payload["binary_image"]["root_modules"] == ["app"]
    assert payload["known_module_count"] == len(import_plan.known_modules)
    assert payload["compile_module_count"] == 1
    assert payload["binary_image_closure"]["known_modules"] == sorted(
        import_plan.known_modules
    )
    assert payload["binary_image_closure"]["compile_modules"] == ["app"]
    assert (
        payload["binary_image_analysis"]["frontend"]["source_ast"][
            "compile_module_count"
        ]
        == 1
    )


def test_frontend_binary_image_analysis_bridges_ast_schedule_and_lowering(
    tmp_path: Path,
) -> None:
    entry = tmp_path / "app.py"
    helper = tmp_path / "helper.py"
    entry.write_text(
        "import helper\n\ndef run():\n    return helper.VALUE\n", encoding="utf-8"
    )
    helper.write_text("VALUE = 7\n", encoding="utf-8")
    import_plan = _materialize_plan(tmp_path, entry, "app")
    analysis = _prepare_analysis_for_plan(tmp_path, import_plan)
    # A compiled set smaller than the known set exercises the analysis split.
    narrowed_plan = replace(import_plan, direct_call_modules=frozenset({"app"}))

    payload = cli_binary_image_analysis._frontend_binary_image_analysis_payload(
        import_plan=narrowed_plan,
        frontend_analysis=analysis,
        frontend_module_costs={"app": 3.0, "helper": 1.0},
        known_classes={},
        enable_phi=True,
        module_chunking=False,
        module_chunk_max_ops=100,
        type_facts_present=False,
        compile_module_order=["app"],
        compile_module_layers=[["app"]],
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
    )

    assert payload["source_ast"]["known_module_count"] == len(import_plan.known_modules)
    assert payload["source_ast"]["compile_module_count"] == 1
    assert payload["source_ast"]["compile"]["function_defs"] == 1
    assert payload["source_ast"]["compile"]["import_statements"] == 1
    assert payload["source_identity"]["semantic_identity_digest"]
    assert payload["source_identity"]["module_count"] == len(import_plan.known_modules)
    assert payload["source_identity"]["compile_module_count"] == 1
    app_identity = next(
        module
        for module in payload["source_identity"]["modules"]
        if module["module"] == "app"
    )
    assert {"compile", "declared_root", "known"}.issubset(app_identity["roles"])
    assert app_identity["site_count"] >= 3
    assert app_identity["source_sha256"]
    assert app_identity["site_digest"]
    assert payload["module_schedule"]["compile_order_len"] == 1
    assert payload["module_schedule"]["dependency_edge_count"] >= 1
    assert payload["lowering"]["target_python"] == _DEFAULT_TARGET_PYTHON_VERSION.tag
    assert payload["lowering"]["compile_equals_known"] is False


def test_frontend_binary_image_analysis_omits_source_sites_when_not_full(
    tmp_path: Path,
) -> None:
    entry = tmp_path / "app.py"
    helper = tmp_path / "helper.py"
    entry.write_text(
        "import helper\n\ndef run():\n    return helper.VALUE\n", encoding="utf-8"
    )
    helper.write_text("VALUE = 7\n", encoding="utf-8")
    import_plan = _materialize_plan(tmp_path, entry, "app")
    analysis = _prepare_analysis_for_plan(tmp_path, import_plan)
    # A compiled set smaller than the known set exercises the analysis split.
    narrowed_plan = replace(import_plan, direct_call_modules=frozenset({"app"}))

    payload = cli_binary_image_analysis._frontend_binary_image_analysis_payload(
        import_plan=narrowed_plan,
        frontend_analysis=analysis,
        frontend_module_costs={"app": 3.0, "helper": 1.0},
        known_classes={},
        enable_phi=True,
        module_chunking=False,
        module_chunk_max_ops=100,
        type_facts_present=False,
        compile_module_order=["app"],
        compile_module_layers=[["app"]],
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
        include_source_details=False,
    )

    assert payload["source_identity"]["detail"] == "omitted"
    assert payload["source_identity"]["closure_identity_digest"]
    assert "modules" not in payload["source_identity"]
    assert payload["source_ast"]["detail"] == "omitted"
    assert "known" not in payload["source_ast"]
    assert payload["module_schedule"]["compile_order_len"] == 1
    assert payload["lowering"]["frontend_cost_top"] == [{"module": "app", "cost": 3.0}]


def test_frontend_binary_image_analysis_labels_external_native_known_modules(
    tmp_path: Path,
) -> None:
    entry = tmp_path / "app.py"
    entry.write_text("VALUE = 1\n", encoding="utf-8")
    import_plan = _materialize_plan(tmp_path, entry, "app")
    analysis = _prepare_analysis_for_plan(tmp_path, import_plan)
    native_plan = _ExternalPackageNativeArtifactPlan(
        artifacts=(
            _ExternalPackageNativeArtifact(
                package="scipy",
                module="scipy.ndimage._nd_image",
                package_dir=tmp_path / "scipy",
                path=tmp_path / "scipy" / "ndimage" / "_nd_image.molt.wasm",
                manifest_path=tmp_path
                / "scipy"
                / "ndimage"
                / "_nd_image.molt.wasm.extension_manifest.json",
                extension_sha256="0" * 64,
                manifest_sha256="1" * 64,
                capabilities=(),
                abi_tag="molt-wasm-cpython-abi-v1",
                target_triple="wasm32-wasip1",
                platform_tag="wasm32-wasip1",
                runtime_linkage="static_link",
                artifact_kind="wasm_relocatable_object",
                link_requirements=SourceExtensionLinkRequirements("wasm32-wasip1"),
                python_exports=("scipy.ndimage.distance_transform_edt",),
            ),
        )
    )
    external_known_modules = native_plan.native_module_names()
    known_modules = frozenset(import_plan.known_modules | external_known_modules)
    external_plan = replace(
        import_plan,
        direct_call_modules=frozenset({"app"}),
        known_modules=known_modules,
        known_modules_sorted=tuple(sorted(known_modules)),
        native_artifact_plan=native_plan,
    )

    payload = cli_binary_image_analysis._frontend_binary_image_analysis_payload(
        import_plan=external_plan,
        frontend_analysis=analysis,
        frontend_module_costs={"app": 1.0},
        known_classes={},
        enable_phi=True,
        module_chunking=False,
        module_chunk_max_ops=100,
        type_facts_present=False,
        compile_module_order=["app"],
        compile_module_layers=[["app"]],
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
    )

    assert payload["source_identity"]["module_count"] == len(known_modules)
    scipy_identity = next(
        module
        for module in payload["source_identity"]["modules"]
        if module["module"] == "scipy"
    )
    assert scipy_identity["logical_path"] == "<external-native:scipy>"
    assert {"known", "native_artifact", "source_graph_absent"}.issubset(
        scipy_identity["roles"]
    )
    assert scipy_identity["site_count"] == 0
    changed_native_plan = _ExternalPackageNativeArtifactPlan(
        artifacts=(
            replace(
                native_plan.artifacts[0],
                extension_sha256="2" * 64,
            ),
        )
    )
    changed_payload = cli_binary_image_analysis._frontend_binary_image_analysis_payload(
        import_plan=replace(external_plan, native_artifact_plan=changed_native_plan),
        frontend_analysis=analysis,
        frontend_module_costs={"app": 1.0},
        known_classes={},
        enable_phi=True,
        module_chunking=False,
        module_chunk_max_ops=100,
        type_facts_present=False,
        compile_module_order=["app"],
        compile_module_layers=[["app"]],
        target_python=_DEFAULT_TARGET_PYTHON_VERSION,
    )
    assert (
        changed_payload["source_identity"]["semantic_identity_digest"]
        != payload["source_identity"]["semantic_identity_digest"]
    )


def test_backend_ir_and_artifact_analysis_attach_to_same_contract(
    tmp_path: Path,
) -> None:
    ir_payload = backend_ir_binary_image_analysis_payload(
        {
            "functions": [
                {
                    "name": "app__run",
                    "source_file": "app.py",
                    "ops": [
                        {
                            "kind": "const",
                            "source_line": 3,
                            "col_offset": 11,
                            "end_col_offset": 12,
                        },
                        {
                            "kind": "call",
                            "s_value": "helper__value",
                            "args": ["input"],
                            "source_line": 4,
                        },
                        {
                            "kind": "object_new_bound",
                            "source_line": 5,
                            "defines_del": True,
                        },
                        {"kind": "borrow", "source_line": 6},
                        {"kind": "release", "source_line": 7},
                        {"kind": "stack_alloc", "source_line": 8},
                    ],
                }
            ]
        }
    )
    binary = tmp_path / "app_molt"
    obj = tmp_path / "app.o"
    runtime = tmp_path / "libmolt_runtime.a"
    binary.write_bytes(b"binary")
    obj.write_bytes(b"object")
    runtime.write_bytes(b"runtime")
    artifact_payload = (
        cli_binary_image_analysis._native_artifact_binary_image_analysis_payload(
            output_binary=binary,
            output_obj=obj,
            runtime_lib=runtime,
            stdlib_obj_path=None,
            link_skipped=False,
            link_fingerprint={"hash": "abc"},
            link_fingerprint_path=tmp_path / "link.json",
            external_native_artifact_count=0,
        )
    )
    diagnostics: dict[str, object] = {}
    cli_binary_image_analysis._merge_binary_image_analysis_stage(
        diagnostics, "backend_ir", ir_payload
    )
    cli_binary_image_analysis._merge_binary_image_analysis_stage(
        diagnostics, "artifacts", artifact_payload
    )

    analysis_payload = diagnostics["binary_image_analysis"]
    assert analysis_payload["backend_ir"]["backend_ir"]["function_count"] == 1
    assert analysis_payload["backend_ir"]["backend_ir"]["op_count"] == 6
    assert analysis_payload["backend_ir"]["source_sites"]["attributed_op_count"] == 6
    assert analysis_payload["backend_ir"]["source_sites"]["coverage_ratio"] == 1.0
    assert analysis_payload["backend_ir"]["source_sites"]["source_site_digest"]
    assert (
        analysis_payload["backend_ir"]["source_sites"]["top_source_lines_by_ops"][0][
            "source_file"
        ]
        == "app.py"
    )

    allocation = analysis_payload["backend_ir"]["allocation_ownership"]
    assert allocation["source_coverage_ratio"] == 1.0
    assert allocation["events_by_category"]["heap_alloc_root"] == 1
    assert allocation["events_by_category"]["stack_alloc_root"] == 1
    assert "frame_candidate" not in allocation["events_by_category"]
    assert allocation["events_by_category"]["ref_retain"] == 1
    assert allocation["events_by_category"]["ref_release"] == 1
    assert allocation["events_by_category"]["heap_exposure"] == 1
    assert "arena_eligible" not in allocation["events_by_category"]
    assert allocation["events_by_category"]["finalizer_sensitive"] == 1
    assert allocation["allocation_ownership_digest"]
    assert allocation["top_source_lines_by_events"][0]["source_file"] == "app.py"
    assert analysis_payload["backend_ir"]["tir_boundary"]["carrier"] == (
        "backend_ir_json"
    )
    assert analysis_payload["artifacts"]["output_binary"]["size_bytes"] == 6
    assert analysis_payload["artifacts"]["link"]["fingerprint_hash"] == "abc"


def test_backend_ir_analysis_cache_reuses_identical_ir_payload(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ir = {
        "functions": [
            {
                "name": "app__run",
                "source_file": "app.py",
                "ops": [
                    {"kind": "const", "source_line": 3},
                    {"kind": "call", "source_line": 4},
                    {"kind": "object_new_bound", "source_line": 5},
                ],
            }
        ]
    }
    build_state = tmp_path / "build-state"
    shutil.rmtree(build_state, ignore_errors=True)
    monkeypatch.setenv("MOLT_BUILD_STATE_DIR", str(build_state))

    from molt.compiler_analysis import backend_ir as analysis

    original_hash = analysis.stable_payload_hash

    def bounded_hash(payload):
        assert not (isinstance(payload, dict) and "ir" in payload), (
            "analysis reserializes the complete IR instead of reusing body digests"
        )
        return original_hash(payload)

    monkeypatch.setattr(analysis, "stable_payload_hash", bounded_hash)
    monkeypatch.setattr(
        cli_backend_ir_analysis_cache, "stable_payload_hash", bounded_hash
    )
    monkeypatch.delenv("MOLT_VERIFY_FUNCTION_DIGESTS", raising=False)
    _, seeds = function_records.encode_lowering_record(b"", ir["functions"])
    owner = FunctionDigests(seeds)

    def unexpected_encode(_function):
        pytest.fail("analysis encoded an admitted function body again")

    monkeypatch.setattr(function_records, "encode_function_body", unexpected_encode)

    first = (
        cli_backend_ir_analysis_cache._cached_backend_ir_binary_image_analysis_payload(
            project_root=tmp_path,
            ir=ir,
            function_digests=owner,
        )
    )
    second = (
        cli_backend_ir_analysis_cache._cached_backend_ir_binary_image_analysis_payload(
            project_root=tmp_path,
            ir=ir,
            function_digests=owner,
        )
    )

    assert first.cache_hit is False
    assert second.cache_hit is True
    assert second.cache_key == first.cache_key
    assert second.cache_path == first.cache_path
    assert second.cache_path.exists()
    assert second.payload == first.payload


def test_backend_ir_analysis_cache_preserves_order_source_and_header_inputs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("MOLT_BUILD_STATE_DIR", str(tmp_path / "state"))
    first = {
        "name": "first",
        "source_file": "app.py",
        "ops": [{"kind": "call", "args": ["value"], "source_line": 3}],
    }
    second = {"name": "second", "ops": []}
    variants = [
        {"functions": [first, second]},
        {"functions": [second, first]},
        {"functions": [first, second], "profile": {}},
        {"functions": [first, second], "runtime_feedback": {}},
        {"functions": [{**first, "source_file": "changed.py"}, second]},
        {
            "functions": [
                {**first, "ops": [{**first["ops"][0], "source_line": 4}]},
                second,
            ]
        },
        {
            "functions": [
                {**first, "ops": [{"kind": "const", "source_line": 3}]},
                second,
            ]
        },
    ]
    owner = FunctionDigests()
    keys = set()
    for ir in variants:
        result = cli_backend_ir_analysis_cache._cached_backend_ir_binary_image_analysis_payload(
            project_root=tmp_path, ir=ir, function_digests=owner
        )
        assert not result.cache_hit
        keys.add(result.cache_key)
        expected_order = [function["name"] for function in ir["functions"]]
        expected_hash = hashlib.sha256(
            json.dumps(expected_order, separators=(",", ":")).encode()
        ).hexdigest()
        assert result.payload["backend_ir"]["function_order_hash"] == expected_hash
        assert result.payload["backend_ir"]["profile_attached"] == ("profile" in ir)
        assert result.payload["backend_ir"]["runtime_feedback_attached"] == (
            "runtime_feedback" in ir
        )
        # New objects with equal content must read the same cached observation.
        replay = cli_backend_ir_analysis_cache._cached_backend_ir_binary_image_analysis_payload(
            project_root=tmp_path,
            ir=copy.deepcopy(ir),
            function_digests=FunctionDigests(),
        )
        assert replay.cache_hit and replay.payload == result.payload
    assert len(keys) == len(variants)

    # Analysis facts, independently of IR bytes, also invalidate the cache.
    monkeypatch.setattr(
        cli_backend_ir_analysis_cache,
        "backend_ir_binary_image_analysis_authority_hash",
        lambda: "changed-analysis-authority",
    )
    changed = (
        cli_backend_ir_analysis_cache._cached_backend_ir_binary_image_analysis_payload(
            project_root=tmp_path, ir=variants[0], function_digests=owner
        )
    )
    assert not changed.cache_hit and changed.cache_key not in keys
