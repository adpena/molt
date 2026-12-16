from __future__ import annotations


from molt.compiler_analysis.native_support_slice import ModuleBodySelection
from molt.compiler_analysis.python_imports import (
    ImportScanMode,
    _ImportScanRequests,
)

import json
import os
from pathlib import Path

from typing import Mapping, NoReturn, TypedDict

import pytest

from tests.namespace_summary_test_support import collect_imports_for_graph_from_source

from molt.cli import cache_fingerprints as fingerprints
from molt.cli import module_graph_cache as scans
from molt.cli import module_cache
from molt.cli import module_resolution
from molt.cli import module_source
from molt.cli.module_source import PythonSourceSnapshot
from tests.source_record_test_support import source_records
from tests.cli.test_installed_compiler import installation as installation
from molt.compiler_analysis.python_namespace_graph import (
    PythonNamespacePremise,
)


pytestmark = pytest.mark.usefixtures("isolated_molt_cache", "host_syntax_facts")


def test_resolver_caches_bytes_for_decode_errors_and_recovers_missing_sources(
    tmp_path: Path,
) -> None:
    source = tmp_path / "provider.py"
    resolver = module_resolution._ModuleResolutionCache()
    with pytest.raises(FileNotFoundError):
        resolver.read_module_source(source)

    rejected = b"\xef\xbb\xbf\xff"
    source.write_bytes(rejected)
    with pytest.raises(SyntaxError) as first:
        resolver.read_module_source(source)
    snapshot = resolver.source_cache[source.resolve()]
    assert snapshot.content == rejected

    with pytest.raises(SyntaxError) as retained:
        resolver.read_module_source(source)
    assert retained.value.args == first.value.args

    source.write_bytes(b"VALUE = 42\n")
    with pytest.raises(module_source.PythonSourceChangedError):
        resolver.read_module_source(source)
    assert module_resolution._ModuleResolutionCache().read_module_source(source) == (
        "VALUE = 42\n"
    )


@pytest.fixture
def compiler_sources(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> Path:
    root = tmp_path / "compiler"
    driver = root / "src" / "molt" / "cli" / "module_source.py"
    driver.parent.mkdir(parents=True)
    driver.write_text("VALUE = 1\n", encoding="utf-8")
    package = driver.parents[1]
    (package / "__init__.py").touch()
    analysis = package / "compiler_analysis"
    analysis.mkdir()
    (analysis / "__init__.py").touch()
    (analysis / "python_import_scan.py").write_text(
        "from molt.compiler_analysis.python_binding_flow import VALUE\n",
        encoding="utf-8",
    )
    (analysis / "python_binding_flow.py").write_text("VALUE = 1\n", encoding="utf-8")
    driver.with_name("module_graph_cache.py").write_text(
        "SCHEMA = 1\n", encoding="utf-8"
    )

    def compiler_root() -> Path:
        return root

    def no_clean_signature(_root: Path, _path_keys: tuple[str, ...]) -> None:
        return None

    monkeypatch.setattr(fingerprints, "_compiler_root", compiler_root)
    # Exercise the content authority, independent of the enclosing checkout.
    monkeypatch.setattr(
        fingerprints, "_source_tree_clean_pathspec_signature", no_clean_signature
    )
    return driver


def _count_semantic_work(monkeypatch: pytest.MonkeyPatch) -> dict[str, int]:
    counts = {"paths": 0, "bytes": 0}
    sources = fingerprints._frontend_semantic_tooling_sources
    content = fingerprints._source_tree_content_signature

    def source_inputs(root: Path) -> fingerprints._SourceFingerprintInputs:
        counts["paths"] += 1
        return sources(root)

    def content_signature(
        root: Path,
        path_keys: tuple[str, ...],
        source_sha256: Mapping[Path, str],
    ) -> tuple[str, ...]:
        counts["bytes"] += 1
        return content(root, path_keys, source_sha256)

    monkeypatch.setattr(
        fingerprints, "_frontend_semantic_tooling_sources", source_inputs
    )
    monkeypatch.setattr(
        fingerprints, "_source_tree_content_signature", content_signature
    )
    return counts


def test_semantic_snapshot_precedes_source_and_digest_work(
    monkeypatch: pytest.MonkeyPatch, compiler_sources: Path
) -> None:
    counts = _count_semantic_work(monkeypatch)
    with fingerprints._source_tree_fingerprint_transaction():
        snapshot = fingerprints._frontend_semantic_tooling_snapshot()
        with fingerprints._source_tree_fingerprint_transaction():
            for _ in range(5):
                assert fingerprints._frontend_semantic_tooling_snapshot() is snapshot
                assert (
                    fingerprints._frontend_semantic_tooling_fingerprint()
                    == snapshot.fingerprint
                )
    assert compiler_sources in snapshot.source_paths
    assert counts == {"paths": 1, "bytes": 1}
    assert fingerprints._SOURCE_TREE_FINGERPRINT_TRANSACTION.get() is None


@pytest.mark.parametrize("change", ["same_stat_bytes", "missing_module"])
def test_next_operation_recaptures_semantic_bytes_and_new_sources(
    change: str, compiler_sources: Path
) -> None:
    # A declared producer (cli/module_graph.py), not an undeclared helper.
    helper = compiler_sources.with_name("module_graph.py")
    if change == "same_stat_bytes":
        helper.write_text("VALUE = 1\n", encoding="utf-8")
    with fingerprints._source_tree_fingerprint_transaction():
        before = fingerprints._frontend_semantic_tooling_snapshot()
    if change == "same_stat_bytes":
        stat = helper.stat()
        helper.write_text("VALUE = 2\n", encoding="utf-8")
        os.utime(helper, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        assert helper.stat().st_size == stat.st_size
        assert helper.stat().st_mtime_ns == stat.st_mtime_ns
    else:
        assert helper not in before.source_paths
        helper.write_text("VALUE = 1\n", encoding="utf-8")
    with fingerprints._source_tree_fingerprint_transaction():
        after = fingerprints._frontend_semantic_tooling_snapshot()
    assert after is not before
    assert helper in after.source_paths
    assert after.fingerprint != before.fingerprint


def test_installed_semantic_snapshot_uses_admitted_release_without_graph(
    monkeypatch: pytest.MonkeyPatch, installation: Path
) -> None:
    from molt import compiler_distribution
    from molt.cli import compiler_identity
    from molt.toolchain_identity import StableRegularFileObservation

    calls = {"sources": 0, "executing": 0, "capture": 0, "recheck": 0}
    installed_type = compiler_distribution.InstalledCompiler
    verify_sources = installed_type.verify_sources
    verify_executing = installed_type.verify_executing_package
    selection = compiler_distribution.InstalledExecutableSelection
    capture = selection.capture
    recheck = selection.verify

    # Keep strict release-manifest and live file admission real. The shared
    # fixture's synthetic executable bytes are never execution evidence.
    def sources(compiler):
        calls["sources"] += 1
        return verify_sources(compiler)

    def executing(compiler):
        calls["executing"] += 1
        return verify_executing(compiler)

    def capture_binary(
        selected: compiler_distribution.InstalledExecutableSelection,
    ) -> StableRegularFileObservation:
        calls["capture"] += 1
        return capture(selected)

    def recheck_binary(
        selected: compiler_distribution.InstalledExecutableSelection,
        observed: StableRegularFileObservation,
    ) -> None:
        calls["recheck"] += 1
        recheck(selected, observed)

    def forbidden(root: Path) -> NoReturn:
        raise AssertionError(
            "admitted installed source must not walk the developer graph"
        )

    monkeypatch.setattr(installed_type, "verify_sources", sources)
    monkeypatch.setattr(installed_type, "verify_executing_package", executing)
    monkeypatch.setattr(selection, "capture", capture_binary)
    monkeypatch.setattr(selection, "verify", recheck_binary)
    monkeypatch.setattr(fingerprints, "_compiler_root", lambda: installation)
    monkeypatch.setattr(fingerprints, "_frontend_semantic_tooling_sources", forbidden)
    with fingerprints._source_tree_fingerprint_transaction():
        first = fingerprints._frontend_semantic_tooling_snapshot()
        assert fingerprints._frontend_semantic_tooling_snapshot() is first
        broad = fingerprints._cache_tooling_fingerprint()
    assert first.source_paths == ()
    assert first.fingerprint != broad  # Explicit consumer namespace separation.
    assert calls == {"sources": 1, "executing": 1, "capture": 1, "recheck": 1}

    manifest = installation / compiler_distribution.MANIFEST_NAME
    payload = json.loads(manifest.read_text(encoding="utf-8"))
    payload["git"]["commit"] = "b" * 40
    payload["runtime"]["source"]["commit"] = "b" * 40
    manifest.write_text(json.dumps(payload), encoding="utf-8")
    with fingerprints._source_tree_fingerprint_transaction():
        second = fingerprints._frontend_semantic_tooling_snapshot()
    assert second.fingerprint != first.fingerprint

    (installation / "Cargo.toml").write_bytes(b"changed source generation")
    with fingerprints._source_tree_fingerprint_transaction():
        with pytest.raises(
            compiler_identity.CompilerIdentityError, match="content changed"
        ):
            fingerprints._frontend_semantic_tooling_snapshot()


def test_next_operation_keys_a_symlinked_producer_by_its_target_bytes(
    compiler_sources: Path, tmp_path: Path
) -> None:
    owned = compiler_sources.with_name("owned.py")
    owned.write_text("VALUE = 1\n", encoding="utf-8")
    outside = tmp_path / "outside.py"
    outside.write_text("VALUE = 2\n", encoding="utf-8")
    # A declared producer that Python imports through a link.
    alias = compiler_sources.with_name("module_graph.py")
    try:
        alias.symlink_to(owned)
    except OSError as exc:
        pytest.skip(f"file symlinks unavailable: {exc}")
    with fingerprints._source_tree_fingerprint_transaction():
        before = fingerprints._frontend_semantic_tooling_snapshot()
    assert alias in before.source_paths
    alias.unlink()
    alias.symlink_to(outside)
    with fingerprints._source_tree_fingerprint_transaction():
        retargeted = fingerprints._frontend_semantic_tooling_snapshot()
    assert retargeted.fingerprint != before.fingerprint
    alias.unlink()
    alias.symlink_to(owned)
    with fingerprints._source_tree_fingerprint_transaction():
        assert (
            fingerprints._frontend_semantic_tooling_fingerprint() == before.fingerprint
        )


class _ImportScanOptions(TypedDict):
    module_name: str
    is_package: bool
    import_scan_mode: ImportScanMode
    namespace_premise: PythonNamespacePremise | None


def _scan_options(
    module_name: str, mode: ImportScanMode = "full"
) -> _ImportScanOptions:
    return {
        "module_name": module_name,
        "is_package": False,
        "import_scan_mode": mode,
        "namespace_premise": None,
    }


def test_direct_scan_operations_share_identity_but_not_application_bytes(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, compiler_sources: Path
) -> None:
    source = tmp_path / "entry.py"
    source.write_text("VALUE = 1\n", encoding="utf-8")
    counts = _count_semantic_work(monkeypatch)
    options = _scan_options("entry")
    scans._write_persisted_import_scan(
        source,
        scan=_ImportScanRequests(
            **collect_imports_for_graph_from_source(
                source.read_text(encoding="utf-8"),
                "entry",
                import_scan_mode="full",
            )._asdict(),
            source_executions=(),
        ),
        snapshot=PythonSourceSnapshot.capture(source),
        **options,
    )
    assert counts == {"paths": 0, "bytes": 1}
    counts.update(paths=0, bytes=0)
    assert scans._read_persisted_import_scan_record(source, **options) is not None
    assert counts == {"paths": 0, "bytes": 1}
    with fingerprints._source_tree_fingerprint_transaction():
        assert scans._read_persisted_import_scan_record(source, **options) is not None
        stat = source.stat()
        source.write_text("VALUE = 2\n", encoding="utf-8")
        os.utime(source, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        # Only compiler tooling is frozen, never the scanned application.
        assert scans._read_persisted_import_scan_record(source, **options) is None


@pytest.mark.parametrize("newline", [b"\n", b"\r\n"])
def test_gpu_reference_capture_is_lazy_and_generation_bound(
    monkeypatch: pytest.MonkeyPatch,
    compiler_sources: Path,
    newline: bytes,
) -> None:
    root = compiler_sources.parents[3]
    reference = root / "src/molt/gpu/__init__.py"
    reference.parent.mkdir(parents=True)
    first = b"VALUE = 1" + newline
    second = b"VALUE = 2" + newline
    reference.write_bytes(first)
    with fingerprints._source_tree_fingerprint_transaction():
        snapshot = fingerprints._frontend_semantic_tooling_snapshot()
        assert snapshot.reference_sources == {}
        captured = snapshot.reference_source("gpu/__init__.py")
        reference.write_bytes(second)
        assert snapshot.reference_source("gpu/__init__.py") is captured
        assert captured.content == first
    with fingerprints._source_tree_fingerprint_transaction():
        next_generation = fingerprints._frontend_semantic_tooling_snapshot()
        assert next_generation.fingerprint != snapshot.fingerprint
        assert next_generation.reference_source("gpu/__init__.py").content == second
    with fingerprints._source_tree_fingerprint_transaction():
        changed_before_capture = fingerprints._frontend_semantic_tooling_snapshot()
        reference.write_bytes(b"VALUE = 3" + newline)
        with pytest.raises(ValueError, match="changed after semantic generation"):
            changed_before_capture.reference_source("gpu/__init__.py")
        assert changed_before_capture.reference_sources == {}


@pytest.mark.parametrize("change", ["same-stat", "remove"])
def test_lowering_cache_cannot_publish_or_serve_a_different_source_generation(
    tmp_path, monkeypatch, compiler_sources, change
):
    import contextlib
    from molt.cli.source_record_store import shared_source_records

    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / "cache"))
    path = tmp_path / "owner.py"
    path.write_bytes(b"VALUE = 1\n")
    metadata = path.stat()
    lease = module_source._ModuleSourceLease.path_backed(path)
    digest = "a" * 64
    result = {
        "body_selection": {"kind": "complete_source", "roots": []},
        "functions": [],
        "function_metadata": {},
    }
    MC = module_cache
    MC._write_persisted_module_lowering(
        path, module_name="m", source_lease=lease, context_digest=digest, result=result
    )

    def observation():
        record = shared_source_records().get(
            "module-lowering",
            digest,
            generation=MC._frontend_semantic_tooling_fingerprint(),
            max_bytes=None,
        )
        assert record is not None
        return record

    before = observation()
    assert (
        source_records("module-lowering")[digest]["source_sha256"]
        == lease.source_sha256
    )
    loaded = MC._read_persisted_module_lowering(
        path,
        body_selection=ModuleBodySelection("complete_source"),
        source_lease=lease,
        module_name="owner",
        context_digest=digest,
    )
    assert loaded is not None and loaded.pop("function_digest_seeds") == ()
    assert loaded == result
    if change == "same-stat":
        path.write_bytes(b"VALUE = 2\n")
        os.utime(path, ns=(metadata.st_atime_ns, metadata.st_mtime_ns))
    else:
        path.unlink()
    with pytest.raises(module_source.PythonSourceChangedError):
        with contextlib.suppress(OSError):
            MC._write_persisted_module_lowering(
                path,
                module_name="m",
                source_lease=lease,
                context_digest=digest,
                result={**result, "functions": [{"name": "stale"}]},
            )
    assert observation().payload == before.payload
    assert observation().revision == before.revision
    with pytest.raises(module_source.PythonSourceChangedError):
        MC._read_persisted_module_lowering(
            path,
            body_selection=ModuleBodySelection("complete_source"),
            source_lease=lease,
            module_name="owner",
            context_digest=digest,
        )
    assert observation().payload == before.payload
    assert observation().revision == before.revision
