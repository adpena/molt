from __future__ import annotations

from molt.cli.cache_keys import ObjectCacheFingerprints
from molt._wasm_abi_generated import compiled_execution_symbol

from tests.cli.native_link_test_support import native_codegen_binding

import os
import subprocess
from pathlib import Path

import pytest

from molt.capability_manifest import CapabilityManifest
from molt.cli import link_pipeline as cli_link_pipeline
from molt.cli import native_link_command
from molt.cli.native_link_plan import native_artifact_link_arguments
from molt.native_target import NativeArtifactKind, resolve_native_target_spec
from tests.cli.native_link_test_support import (
    static_archive_bytes,
    write_test_native_link_manifest,
    write_test_static_archive,
)
from tests.native_artifact_fixtures import native_relocatable_object
from molt import file_hashing as molt_file_hashing
from molt.cli import backend_cache as cli_backend_cache


@pytest.fixture(
    params=(
        "x86_64-pc-windows-msvc",
        "x86_64-pc-windows-gnu",
        "x86_64-unknown-linux-gnu",
        "aarch64-apple-darwin",
    )
)
def link_target(request: pytest.FixtureRequest, monkeypatch: pytest.MonkeyPatch) -> str:
    # Admission checks the archive by its real symbols. The in-process reader
    # reads every object format on every host, so no target cell skips.
    target_triple: str = request.param
    # Retain production link planning; these owned-archive tests do not discover or
    # execute a compiler, nor content-identify installed linker tools.
    monkeypatch.setattr(
        native_link_command,
        "_build_native_link_driver_command",
        lambda **kwargs: (["clang", "-target", target_triple], None, target_triple),
    )
    monkeypatch.setattr(
        cli_link_pipeline, "native_link_cache_tool_facts", lambda plan: []
    )
    return target_triple


@pytest.fixture
def stdlib_archive(link_target: str) -> bytes:
    return static_archive_bytes(
        native_relocatable_object(
            target_triple=link_target,
            symbols=(compiled_execution_symbol("pyinit.sys"),),
        )
    )


def _assert_owned_link_operand(
    command: list[str], *, owned: Path, excluded: Path, target_triple: str
) -> None:
    target = resolve_native_target_spec(target_triple)
    for path, expected in ((owned, True), (excluded, False)):
        operand = native_artifact_link_arguments(
            path, kind=NativeArtifactKind.ARCHIVE, target=target
        )
        occurrences = sum(
            tuple(command[index : index + len(operand)]) == operand
            for index in range(len(command) - len(operand) + 1)
        )
        assert occurrences == int(expected), (path, operand, command)


def _write_complete_stdlib_contract(
    stdlib_obj: Path, cache_key: str, target_triple: str
) -> str:
    manifest = cli_backend_cache._shared_stdlib_manifest(
        cache_key=cache_key,
        cache_variant="test",
        target_triple=target_triple,
        fingerprints=ObjectCacheFingerprints("test", "tooling"),
    )
    assert manifest is not None
    cli_backend_cache._stdlib_object_key_sidecar_path(stdlib_obj).write_text(
        f"{cache_key}\n", encoding="utf-8"
    )
    cli_backend_cache._stdlib_object_manifest_sidecar_path(stdlib_obj).write_text(
        manifest + "\n", encoding="utf-8"
    )
    cli_backend_cache._stdlib_object_partition_manifest_sidecar_path(
        stdlib_obj
    ).write_text(
        '{"body_hash":"test","function_count":1,"functions":["pyinit.sys"],"schema":"stdlib-partition-v3"}\n',
        encoding="utf-8",
    )
    cli_backend_cache._stdlib_object_digest_sidecar_path(stdlib_obj).write_text(
        molt_file_hashing._sha256_file(stdlib_obj) + "\n", encoding="utf-8"
    )
    return manifest


def test_prepare_native_link_keeps_current_keyed_stdlib_when_runtime_is_newer(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    link_target: str,
    stdlib_archive: bytes,
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    (project_root / "Cargo.toml").write_text("[workspace]\n", encoding="utf-8")

    output_obj = tmp_path / "output.a"
    write_test_static_archive(output_obj)
    runtime_lib = tmp_path / "explicit-target" / "release" / "libmolt_runtime.a"
    runtime_lib.parent.mkdir(parents=True)
    write_test_static_archive(runtime_lib)
    runtime_build_identity = write_test_native_link_manifest(
        runtime_lib, target_triple=link_target
    )
    output_binary = tmp_path / "app"
    from molt.cache_eviction import _prune, refresh_cache_entry_recency

    cache_key = "a" * 64
    cache_root = tmp_path / "cache"
    # The build links the shared-stdlib store entry in place: no build copy.
    stdlib_obj = cache_root / "shared-stdlib" / cache_key / "stdlib.a"
    stdlib_obj.parent.mkdir(parents=True)
    stdlib_obj.write_bytes(stdlib_archive)
    stdlib_manifest = _write_complete_stdlib_contract(
        stdlib_obj, cache_key, link_target
    )
    owned_files = [stdlib_obj] + [
        sidecar(stdlib_obj)
        for sidecar in (
            cli_backend_cache._stdlib_object_key_sidecar_path,
            cli_backend_cache._stdlib_object_manifest_sidecar_path,
            cli_backend_cache._stdlib_object_partition_manifest_sidecar_path,
            cli_backend_cache._stdlib_object_digest_sidecar_path,
        )
    ]
    owned_bytes = {path: path.read_bytes() for path in owned_files}
    # A use renews the entry; a byte-budget prune cannot revoke the reader
    # grace of an entry a build renewed.
    os.utime(stdlib_obj.parent, (1, 1))
    refresh_cache_entry_recency(stdlib_obj.parent)
    assert (
        _prune(cache_root, max_bytes=0, max_age_days=0, dry_run=False)[
            "entries_removed"
        ]
        == 0
    )
    assert stdlib_obj.exists()
    artifacts_root = tmp_path / "artifacts"
    artifacts_root.mkdir()

    monkeypatch.setenv("MOLT_SESSION_ID", "alpha/session:beta")
    monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path / "explicit-target"))

    os.utime(stdlib_obj, (2, 2))
    os.utime(runtime_lib, (3, 3))

    captured_link_cmd: list[str] = []

    def fake_run_native_link_command(
        *,
        link_cmd: list[str],
        json_output: bool,
        link_timeout: float | None,
    ) -> subprocess.CompletedProcess[str]:
        from molt.default_paths import shared_stdlib_publish_lock_path
        from molt.file_locks import _release_file_lock, _try_acquire_file_lock

        del json_output, link_timeout
        publish_lock = shared_stdlib_publish_lock_path(stdlib_obj)
        reader = _try_acquire_file_lock(publish_lock, shared=True)
        assert reader is not None
        _release_file_lock(reader)
        writer = _try_acquire_file_lock(publish_lock)
        if writer is not None:
            _release_file_lock(writer)
        assert writer is None
        captured_link_cmd[:] = link_cmd
        return subprocess.CompletedProcess(link_cmd, 0, "", "")

    monkeypatch.setattr(
        cli_link_pipeline.link_fingerprints, "_read_link_fingerprint", lambda path: None
    )
    monkeypatch.setattr(
        cli_link_pipeline, "_run_native_link_command", fake_run_native_link_command
    )

    prepared, error = cli_link_pipeline._prepare_native_link(
        output_artifact=output_obj,
        resolved_capability_policy=CapabilityManifest().resolve(),
        artifacts_root=artifacts_root,
        json_output=False,
        output_binary=output_binary,
        runtime_codegen_binding=native_codegen_binding(
            runtime_lib, runtime_build_identity
        ),
        target=resolve_native_target_spec(link_target),
        sysroot_path=None,
        profile="dev",
        project_root=project_root,
        diagnostics_enabled=False,
        phase_starts={},
        link_timeout=None,
        warnings=[],
        stdlib_obj_path=stdlib_obj,
        stdlib_object_cache_key=cache_key,
        stdlib_object_manifest=stdlib_manifest,
        source_digests=bytes(20),
    )

    assert error is None
    assert prepared is not None
    staged_stdlib = artifacts_root / "shared-stdlib-link" / stdlib_obj.name
    _assert_owned_link_operand(
        captured_link_cmd,
        owned=stdlib_obj,
        excluded=staged_stdlib,
        target_triple=link_target,
    )
    assert not staged_stdlib.exists()
    assert stdlib_obj.read_bytes() == stdlib_archive
    assert {path: path.read_bytes() for path in owned_files} == owned_bytes


def test_prepare_native_link_uses_owned_same_root_stdlib_input(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    link_target: str,
    stdlib_archive: bytes,
) -> None:
    project_root = tmp_path / "project"
    project_root.mkdir()
    (project_root / "Cargo.toml").write_text("[workspace]\n", encoding="utf-8")

    output_obj = tmp_path / "output.a"
    write_test_static_archive(output_obj)
    runtime_lib = tmp_path / "explicit-target" / "release" / "libmolt_runtime.a"
    runtime_lib.parent.mkdir(parents=True)
    write_test_static_archive(runtime_lib)
    runtime_build_identity = write_test_native_link_manifest(
        runtime_lib, target_triple=link_target
    )
    output_binary = tmp_path / "app"
    artifacts_root = tmp_path / "artifacts"
    artifacts_root.mkdir()
    stdlib_obj = artifacts_root / "stdlib_shared.a"
    stdlib_obj.write_bytes(stdlib_archive)
    stdlib_manifest = _write_complete_stdlib_contract(
        stdlib_obj, "stdlib-key", link_target
    )

    captured_link_cmd: list[str] = []

    def fake_run_native_link_command(
        *,
        link_cmd: list[str],
        json_output: bool,
        link_timeout: float | None,
    ) -> subprocess.CompletedProcess[str]:
        del json_output, link_timeout
        captured_link_cmd[:] = link_cmd
        return subprocess.CompletedProcess(link_cmd, 0, "", "")

    monkeypatch.setattr(
        cli_link_pipeline.link_fingerprints, "_read_link_fingerprint", lambda path: None
    )
    monkeypatch.setattr(
        cli_link_pipeline, "_run_native_link_command", fake_run_native_link_command
    )

    prepared, error = cli_link_pipeline._prepare_native_link(
        output_artifact=output_obj,
        resolved_capability_policy=CapabilityManifest().resolve(),
        artifacts_root=artifacts_root,
        json_output=False,
        output_binary=output_binary,
        runtime_codegen_binding=native_codegen_binding(
            runtime_lib, runtime_build_identity
        ),
        target=resolve_native_target_spec(link_target),
        sysroot_path=None,
        profile="dev",
        project_root=project_root,
        diagnostics_enabled=False,
        phase_starts={},
        link_timeout=None,
        warnings=[],
        stdlib_obj_path=stdlib_obj,
        stdlib_object_cache_key="stdlib-key",
        stdlib_object_manifest=stdlib_manifest,
        source_digests=bytes(20),
    )

    assert error is None
    assert prepared is not None
    staged_stdlib = artifacts_root / "shared-stdlib-link" / stdlib_obj.name
    _assert_owned_link_operand(
        captured_link_cmd,
        owned=stdlib_obj,
        excluded=staged_stdlib,
        target_triple=link_target,
    )
    assert not staged_stdlib.exists()
    assert stdlib_obj.read_bytes() == stdlib_archive
