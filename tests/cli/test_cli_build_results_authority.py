from __future__ import annotations

from molt.compilation_target import admit_target

import inspect
import json
import subprocess
from collections.abc import Callable, Iterable, Iterator
from contextlib import contextmanager
from pathlib import Path

import pytest

import molt.cli as cli
from molt.capability_manifest import CapabilityManifest
from molt.cli import build_results, link_fingerprints, progress

_BUILD_RESULTS_NAMES = (
    "_attach_build_metadata",
    "_attach_process_output",
    "_build_cache_info",
    "_build_common_build_json_data",
    "_build_native_link_error_data",
    "_build_native_link_success_data",
    "_emit_build_result_json",
    "_emit_native_link_result",
    "_emit_non_native_build_result",
    "_post_link_strip",
)


@pytest.mark.parametrize("mutation", [None, "rewrite", "delete", "lock", "family_lock"])
def test_native_finalization_fences_source_after_signing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, mutation: str | None
) -> None:
    from molt.cli import atomic_io
    from molt import artifact_publication
    from molt.cli.module_source import _ModuleSourceCatalog, _ModuleSourceLease
    from tests.native_artifact_fixtures import signed_macho_image

    source = tmp_path / "app.py"
    source.write_text("value = 1\n", encoding="utf-8")
    catalog = _ModuleSourceCatalog({"app": _ModuleSourceLease.path_backed(source)})
    # A Mach-O image another tool wrote is re-signed as the published name,
    # the last step before publication.
    candidate = tmp_path / "candidate"
    program = bytes(signed_macho_image(candidate.name))
    candidate.write_bytes(program)
    output = tmp_path / "app"
    output.write_bytes(b"previous program")

    def sign(stage: Path, destination: Path) -> None:
        assert stage != output and destination == output
        assert output.read_bytes() == b"previous program"
        if mutation == "rewrite":
            source.write_text("value = 2\n", encoding="utf-8")
        elif mutation == "delete":
            source.unlink()

    selection = None
    if mutation == "family_lock":
        selection_output = tmp_path / "selection"
        selection_output.write_bytes(b"previous selection")
        selection_stage = artifact_publication.staged_output_path(selection_output)
        selection_stage.write_bytes(b"new selection")
        selection = (selection_stage, selection_output)

    if mutation in {"lock", "family_lock"}:
        lock_outputs = artifact_publication._publication_write_scope

        @contextmanager
        def edit_during_lock_admission(
            parents: set[Path],
            select_removals: Callable[[frozenset[Path]], Iterable[Path]] | None,
        ) -> Iterator[tuple[Path, ...]]:
            with lock_outputs(parents, select_removals) as removals:
                source.write_text("value = 2\n", encoding="utf-8")
                yield removals

        monkeypatch.setattr(
            artifact_publication, "_publication_write_scope", edit_during_lock_admission
        )

    monkeypatch.setattr(atomic_io, "_codesign_atomic_copy_temp", sign)
    monkeypatch.delenv("MOLT_BUILD_SMOKE_EXEC", raising=False)
    monkeypatch.delenv("MOLT_SKIP_BINARY_VALIDITY_CHECK", raising=False)
    error = build_results._finalize_native_link_candidate(
        candidate=candidate,
        output_binary=output,
        target_triple="aarch64-apple-darwin",
        strip=False,
        link_selection=selection,
        validate_inputs=catalog.validate,
    )
    if mutation is None:
        assert error is None
        assert output.read_bytes() == program
    else:
        assert error is not None and "source" in error
        assert output.read_bytes() == b"previous program"
    if selection is not None:
        assert selection[1].read_bytes() == b"previous selection"
    assert not candidate.exists()


@pytest.mark.parametrize("kind", ["output_alias", "hardlink", "symlink"])
def test_native_finalizer_does_not_reclaim_unadmitted_inputs(
    tmp_path: Path, kind: str
) -> None:
    import os

    output = tmp_path / "program"
    output.write_bytes(b"previous public binary")
    unrelated = tmp_path / "unrelated"
    unrelated.write_bytes(b"retained input")
    candidate = tmp_path / "candidate"
    if kind == "output_alias":
        candidate = output
    elif kind == "hardlink":
        os.link(unrelated, candidate)
    else:
        try:
            candidate.symlink_to(unrelated)
        except OSError as exc:
            if os.name == "nt" and getattr(exc, "winerror", None) == 1314:
                pytest.skip(
                    "Windows symlink creation requires the owning host privilege"
                )
            raise
    error = build_results._finalize_native_link_candidate(
        candidate=candidate,
        output_binary=output,
        target_triple="x86_64-unknown-linux-gnu",
        strip=False,
    )
    assert error is not None and "requires a private candidate" in error
    assert candidate.exists()
    assert output.read_bytes() == b"previous public binary"
    assert unrelated.read_bytes() == b"retained input"


_BUILD_RESULTS_DEFINITIONS = (
    "def _attach_build_metadata(",
    "def _attach_process_output(",
    "def _build_cache_info(",
    "def _build_common_build_json_data(",
    "def _build_native_link_error_data(",
    "def _build_native_link_success_data(",
    "def _emit_build_result_json(",
    "def _emit_native_link_result(",
    "def _emit_non_native_build_result(",
    "def _post_link_strip(",
)


def test_cli_build_results_authority_is_single_home() -> None:
    assert hasattr(link_fingerprints, "publish_link_outputs")
    assert not hasattr(link_fingerprints, "_write_link_fingerprint_if_needed")
    assert not hasattr(build_results, "_write_link_fingerprint_if_needed")
    assert not hasattr(cli, "_write_link_fingerprint_if_needed")
    for name in _BUILD_RESULTS_NAMES:
        assert hasattr(build_results, name)
        assert not hasattr(cli, name)

    cli_source = inspect.getsource(cli)
    for marker in _BUILD_RESULTS_DEFINITIONS:
        assert marker not in cli_source


def _emit_link_result(
    tmp_path: Path,
    process: subprocess.CompletedProcess[str],
    *,
    json_output: bool,
    finalize_inputs: Callable[[], None] | None = None,
) -> int:
    return build_results._emit_native_link_result(
        link_process=process,
        link_skipped=False,
        link_fingerprint=None,
        link_fingerprint_path=tmp_path / "link.json",
        cache=False,
        cache_hit=False,
        cache_key=None,
        function_cache_key=None,
        cache_path=None,
        function_cache_path=None,
        cache_hit_tier=None,
        backend_daemon_cached=None,
        backend_daemon_cache_tier=None,
        backend_daemon_config_digest=None,
        target=admit_target("native"),
        target_triple=None,
        source_path=tmp_path / "app.py",
        output_binary=tmp_path / "app.exe",
        deterministic=False,
        trusted=False,
        resolved_capability_policy=CapabilityManifest().resolve(),
        capabilities_source=None,
        sysroot_path=None,
        emit_mode="binary",
        profile="dev",
        native_arch_perf_enabled=False,
        output_obj=tmp_path / "app.lib",
        stub_path=tmp_path / "main_stub.c",
        runtime_lib=tmp_path / "runtime.lib",
        runtime_features=("no-default-features", "stdlib_micro"),
        external_native_artifacts=(),
        diagnostics_enabled=False,
        build_diagnostics_payload=lambda: (None, None),
        pgo_profile_payload=None,
        runtime_feedback_payload=None,
        emit_ir_path=None,
        stdlib_obj_path=None,
        warnings=[],
        json_output=json_output,
        resolved_diagnostics_verbosity="brief",
        finalize_inputs=finalize_inputs,
    )


@pytest.mark.parametrize(
    ("stdout", "stderr", "expected"),
    [
        (
            "driver detail",
            "lld-link: unresolved symbol\n",
            "driver detail\nlld-link: unresolved symbol\nLinking failed\n",
        ),
        ("driver-only diagnostic\n", "", "driver-only diagnostic\nLinking failed\n"),
    ],
)
def test_native_link_failure_text_preserves_captured_streams(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    stdout: str,
    stderr: str,
    expected: str,
) -> None:
    process = subprocess.CompletedProcess(["clang"], 1, stdout, stderr)
    assert _emit_link_result(tmp_path, process, json_output=False) == 1
    captured = capsys.readouterr()
    assert captured.out == ""
    assert captured.err == expected


def test_native_link_failure_json_keeps_structured_streams(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    process = subprocess.CompletedProcess(
        ["clang"], 1, "driver detail", "lld-link: unresolved symbol\n"
    )
    assert _emit_link_result(tmp_path, process, json_output=True) == 1
    captured = capsys.readouterr()
    assert captured.err == ""
    payload = json.loads(captured.out)
    assert payload["errors"] == ["Linking failed"]
    assert payload["data"]["stdout"] == process.stdout
    assert payload["data"]["stderr"] == process.stderr


def test_native_link_failure_keeps_diagnostics_in_quiet_mode(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    process = subprocess.CompletedProcess(
        ["clang"], 1, "", "lld-link: missing import\n"
    )
    with progress.BuildProgress(quiet=True):
        assert _emit_link_result(tmp_path, process, json_output=False) == 1
    captured = capsys.readouterr()
    assert captured.out == ""
    assert captured.err == "lld-link: missing import\nLinking failed\n"


def test_native_link_success_text_preserves_linker_warnings(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(build_results, "_assert_native_binary_valid", lambda *_: None)
    monkeypatch.setattr(
        build_results,
        "_native_artifact_binary_image_analysis_payload",
        lambda **_: {},
    )
    process = subprocess.CompletedProcess(
        ["clang"], 0, "driver warning\n", "lld-link: warning: weak symbol"
    )
    assert _emit_link_result(tmp_path, process, json_output=False) == 0
    captured = capsys.readouterr()
    assert captured.out == ""
    assert captured.err == (
        "driver warning\nlld-link: warning: weak symbol\n"
        f"Successfully built {tmp_path / 'app.exe'}\n"
    )


@pytest.mark.parametrize("target", ["native", "wasm"])
@pytest.mark.parametrize("json_output", [False, True])
def test_input_custody_failure_prevents_success_result(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
    target: str,
    json_output: bool,
) -> None:
    closed = []

    def finish_inputs() -> None:
        closed.append(True)
        raise ValueError("owned producer did not exit")

    monkeypatch.setattr(build_results, "_assert_native_binary_valid", lambda *_: None)
    if target == "native":
        result = _emit_link_result(
            tmp_path,
            subprocess.CompletedProcess(["clang"], 0, "", ""),
            json_output=json_output,
            finalize_inputs=finish_inputs,
        )
    else:
        result = build_results._emit_non_native_build_result(
            output=tmp_path / "app.wasm",
            consumer_output=None,
            bundle_root=None,
            cache=False,
            cache_hit=False,
            cache_key=None,
            function_cache_key=None,
            cache_path=None,
            function_cache_path=None,
            cache_hit_tier=None,
            backend_daemon_cached=None,
            backend_daemon_cache_tier=None,
            backend_daemon_config_digest=None,
            target=admit_target("wasm"),
            target_triple="wasm32-wasip1",
            source_path=tmp_path / "app.py",
            deterministic=False,
            trusted=False,
            resolved_capability_policy=CapabilityManifest().resolve(),
            capabilities_source=None,
            sysroot_path=None,
            emit_mode="binary",
            profile="dev",
            native_arch_perf_enabled=False,
            diagnostics_enabled=False,
            build_diagnostics_payload=lambda: (None, None),
            pgo_profile_payload=None,
            runtime_feedback_payload=None,
            emit_ir_path=None,
            warnings=[],
            json_output=json_output,
            resolved_diagnostics_verbosity="brief",
            success_messages=["Successfully built app.wasm"],
            finalize_inputs=finish_inputs,
        )
    assert result == 1
    assert closed == [True]
    captured = capsys.readouterr()
    if json_output:
        payload = json.loads(captured.out)
        assert payload["status"] == "error"
        assert payload["errors"] == [
            "Build input custody failed to close: owned producer did not exit"
        ]
        assert "messages" not in payload["data"]
    else:
        assert captured.out == ""
        assert "owned producer did not exit" in captured.err
        assert "Successfully built" not in captured.err


def test_cached_object_origin_preserves_its_condition_without_claiming_codegen(
    tmp_path: Path,
) -> None:
    import hashlib

    from molt.backend_protocol import (
        BackendAddressedProgramInput,
        BackendCodegenOrigin,
        BackendEmissionOrigin,
        BackendEmissionProducer,
    )
    from molt.build_record_schema_generated import LateTirFacts

    archive = tmp_path / "archive"
    archive.write_text("owned archive", encoding="utf-8")
    content = archive.read_bytes()
    origin = BackendEmissionOrigin(
        BackendEmissionProducer("daemon", 12345, None),
        BackendAddressedProgramInput("b" * 64, 17, ""),
        hashlib.sha256(content).hexdigest(),
        len(content),
        BackendCodegenOrigin(12345, ()),
        LateTirFacts(digest=bytes(32), passes_fired=()),
    )
    payload = origin.payload()
    payload["codegen"] = {"kind": "cached-object", "cache_key": "a" * 64}
    restored = BackendEmissionOrigin.from_payload(payload)
    assert restored.codegen.cached_object_key == "a" * 64
    assert restored.codegen.process_id is None
    assert restored.payload() == payload
    restored.verify_output(archive)

    payload["codegen"] = {"kind": "cached-object", "cache_key": "A" * 64}
    with pytest.raises(ValueError, match="codegen origin schema"):
        BackendEmissionOrigin.from_payload(payload)
    payload["codegen"] = {"kind": "cached-object", "cache_key": "a" * 64}
    payload["producer"] = {"kind": "daemon", "process_id": 12345, "scope": "b" * 64}
    with pytest.raises(ValueError, match="supervised emission requires fresh"):
        BackendEmissionOrigin.from_payload(payload)
