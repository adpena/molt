from __future__ import annotations

from tests.artifact_targets import artifact_target as _target
from molt.compilation_target import admit_target

from tests.compiler_identity_helper import compiler_environment_inputs
from molt.process_environment import ProcessEnvironment
from molt.toolchain_identity import StableRegularFileObservation

from molt.cli.cache_keys import FunctionDigests

from tests.compiler_identity_helper import (
    compiler_build_admission,
    stub_compiler_admission,
    write_compiler_lock,
)

from molt.backend_environment import CodegenSelection
from molt.cli.native_link_manifest import read_native_link_flags

from tests.cli.backend_generation_test_support import publish_backend
from tests.cli.native_link_test_support import native_codegen_binding

from functools import partial

from molt.cli.backend_artifact_contract import resolve_backend_artifact_contract

import hashlib
import importlib
import os
import subprocess
from pathlib import Path
from tests.runtime_build_identity_helper import RuntimeFixtureRoot, runtime_cargo_plan

import molt.dx as molt_dx
import pytest
from molt.capability_manifest import CapabilityManifest
from molt.cli import backend_binary as cli_backend_binary
from molt.cli import backend_cache_setup as cli_backend_cache_setup
from molt.cli import backend_compile as cli_backend_compile
from molt.cli.build_request import BuildRequest, build_request_from_payload
from molt.cli import link_pipeline as cli_link_pipeline
from molt.cli import link_fingerprints as cli_link_fingerprints
from molt.cli.native_link_plan import (
    NativeLinkCapabilities,
    NativeLinkerKind,
    NativeLinkPlan,
    NativeLinkPolicy,
    NativeSymbolStrip,
)
from molt.native_target import (
    NativeArtifactKind,
    NativeTargetSpec,
    resolve_native_target_spec,
)
from tests.cli.native_link_test_support import (
    static_archive_bytes,
    write_test_native_link_manifest,
)
from molt.cli.source_extension_link_requirements import (
    SourceExtensionLinkRequirements,
)
from molt.cli.rust_cpu_policy import RustCpuPolicy
from molt.cli import artifact_state as cli_artifact_state
from molt.cli import models as cli_models
from molt.cli import runtime_paths as cli_runtime_paths
from molt.cli.external_native import _ExternalPackageNativeArtifact

COMPILER_METADATA = importlib.import_module("molt.cli.compiler_metadata")
RUNTIME_FEATURES = importlib.import_module("molt.cli.runtime_features")
RUNTIME_BUILD = importlib.import_module("molt.cli.runtime_native_build")
RUNTIME_FINGERPRINTS = importlib.import_module("molt.cli.runtime_fingerprints")
RUNTIME_SOURCE_CLOSURE = importlib.import_module("molt.cli.runtime_source_closure")
CARGO_EXECUTION = importlib.import_module("molt.cli.cargo_execution")
FILE_HASHING = importlib.import_module("molt.file_hashing")


ROOT = Path(__file__).resolve().parents[2]
_NATIVE_STATICLIBS_NOTE = "note: native-static-libs: -lc\n"


@pytest.fixture(autouse=True)
def _native_cargo_plan_authority(
    runtime_fixture_root: RuntimeFixtureRoot, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(
        RUNTIME_BUILD,
        "resolve_runtime_cargo_plan",
        partial(runtime_cargo_plan, fixture_root=runtime_fixture_root),
    )


def _source_fingerprint(hash_value: str) -> dict[str, object]:
    return {
        "hash": hashlib.sha256(hash_value.encode("utf-8")).hexdigest(),
        "inputs_digest": "2" * 64,
        "meta_digest": "3" * 64,
        "rustc": "rustc test toolchain",
    }


def _stub_backend_binary_ensure(monkeypatch, tmp_path: Path) -> Path:
    backend_bin = tmp_path / "target" / "dev-fast" / "molt-backend"
    monkeypatch.setattr(
        cli_backend_compile,
        "_backend_bin_path",
        lambda *args, **kwargs: backend_bin,
        raising=True,
    )

    def fake_ensure_backend_binary(*args, **kwargs):
        del args
        stage_timings_ms = kwargs.get("stage_timings_ms")
        if isinstance(stage_timings_ms, dict):
            stage_timings_ms["backend_binary_probe"] = 4.0
        generation = publish_backend(backend_bin, b"backend")
        return cli_backend_binary._backend_ensure_success(
            coordinate=backend_bin,
            observation=StableRegularFileObservation.capture(
                generation, label="test backend"
            ),
            fingerprint=_source_fingerprint("backend"),
        )

    monkeypatch.setattr(
        cli_backend_binary,
        "_ensure_backend_binary",
        fake_ensure_backend_binary,
        raising=True,
    )
    return backend_bin


def test_runtime_cargo_features_native_vs_wasm(monkeypatch) -> None:
    RUNTIME_FEATURES._runtime_cargo_features_cached.cache_clear()
    monkeypatch.delenv("MOLT_RUNTIME_TK_NATIVE", raising=False)
    monkeypatch.delenv("MOLT_RUNTIME_GPU_METAL", raising=False)
    monkeypatch.delenv("MOLT_RUNTIME_GPU_WEBGPU", raising=False)
    assert RUNTIME_FEATURES._runtime_cargo_features(_target(None)) == (
        "molt_tk_native",
    )
    monkeypatch.setenv("MOLT_RUNTIME_TK_NATIVE", "0")
    RUNTIME_FEATURES._runtime_cargo_features_cached.cache_clear()
    assert RUNTIME_FEATURES._runtime_cargo_features(_target(None)) == ()
    monkeypatch.setenv("MOLT_RUNTIME_TK_NATIVE", "1")
    RUNTIME_FEATURES._runtime_cargo_features_cached.cache_clear()
    assert RUNTIME_FEATURES._runtime_cargo_features(_target(None)) == (
        "molt_tk_native",
    )
    assert RUNTIME_FEATURES._runtime_cargo_features(
        _target("aarch64-apple-darwin")
    ) == ("molt_tk_native",)
    assert RUNTIME_FEATURES._runtime_cargo_features(_target("wasm32-wasip1")) == ()


def test_runtime_cargo_features_include_gpu_backend_flags(monkeypatch) -> None:
    RUNTIME_FEATURES._runtime_cargo_features_cached.cache_clear()
    monkeypatch.delenv("MOLT_RUNTIME_TK_NATIVE", raising=False)
    monkeypatch.setenv("MOLT_RUNTIME_GPU_METAL", "1")
    monkeypatch.delenv("MOLT_RUNTIME_GPU_WEBGPU", raising=False)
    monkeypatch.delenv("MOLT_RUNTIME_GPU_CUDA", raising=False)
    monkeypatch.delenv("MOLT_RUNTIME_GPU_HIP", raising=False)
    assert RUNTIME_FEATURES._runtime_cargo_features(_target(None)) == (
        "molt_tk_native",
        "molt_gpu_metal",
    )

    monkeypatch.setenv("MOLT_RUNTIME_GPU_WEBGPU", "1")
    RUNTIME_FEATURES._runtime_cargo_features_cached.cache_clear()
    assert RUNTIME_FEATURES._runtime_cargo_features(_target(None)) == (
        "molt_tk_native",
        "molt_gpu_metal",
        "molt_gpu_webgpu",
    )

    monkeypatch.setenv("MOLT_RUNTIME_GPU_CUDA", "1")
    monkeypatch.setenv("MOLT_RUNTIME_GPU_HIP", "1")
    RUNTIME_FEATURES._runtime_cargo_features_cached.cache_clear()
    assert RUNTIME_FEATURES._runtime_cargo_features(_target(None)) == (
        "molt_tk_native",
        "molt_gpu_metal",
        "molt_gpu_webgpu",
        "molt_gpu_cuda",
        "molt_gpu_hip",
    )
    assert RUNTIME_FEATURES._runtime_cargo_features(_target("wasm32-wasip1")) == ()


def test_builtin_features_from_import_graph_uses_native_micro_surface() -> None:
    json_features = RUNTIME_FEATURES._builtin_features_from_import_graph(
        {"json"},
        "micro",
        target=_target(None),
    )
    tkinter_features = RUNTIME_FEATURES._builtin_features_from_import_graph(
        {"tkinter.constants", "tkinter._support"},
        "micro",
        target=_target(None),
    )
    tinygrad_features = RUNTIME_FEATURES._builtin_features_from_import_graph(
        {"tinygrad.tensor", "tinygrad.nn"},
        "micro",
        target=_target(None),
    )

    assert json_features == tkinter_features == tinygrad_features
    assert set(json_features) == set(
        RUNTIME_FEATURES._ALL_BUILTIN_FEATURES
        + RUNTIME_FEATURES._MICRO_BASE_RUNTIME_FEATURES
    )
    assert "stdlib_tk" not in json_features
    assert "stdlib_net" not in json_features
    assert "stdlib_serial" not in json_features
    assert "molt_gpu_primitives" not in json_features


def test_wasm_runtime_feature_plan_requires_gpu_authority() -> None:
    builtin_features = RUNTIME_FEATURES._runtime_builtin_features_for_profile(
        "micro",
        target=_target("wasm32-wasip1"),
    )

    _no_defaults, cargo_features, fingerprint_features = (
        RUNTIME_FEATURES._wasm_runtime_feature_plan(
            stdlib_profile="micro",
            runtime_features=(),
            builtin_features=builtin_features,
            resolved_modules=frozenset(),
        )
    )

    assert "molt_gpu_primitives" not in cargo_features
    assert "molt_gpu_primitives" not in fingerprint_features
    assert "builtin_set" not in cargo_features
    assert "stdlib_crypto" not in cargo_features
    assert "stdlib_serial" not in cargo_features
    assert "stdlib_micro" in cargo_features

    _no_defaults, required_cargo, _required_fingerprint = (
        RUNTIME_FEATURES._wasm_runtime_feature_plan(
            stdlib_profile="micro",
            runtime_features=(),
            builtin_features=builtin_features,
            resolved_modules=frozenset(),
            required_link_features={"builtin_set", "molt_gpu_primitives"},
        )
    )
    _no_defaults, resolved_cargo, _resolved_fingerprint = (
        RUNTIME_FEATURES._wasm_runtime_feature_plan(
            stdlib_profile="micro",
            runtime_features=(),
            builtin_features=builtin_features,
            resolved_modules={"tinygrad.tensor"},
        )
    )

    assert "molt_gpu_primitives" in required_cargo
    assert "builtin_set" in required_cargo
    assert "molt_gpu_primitives" in resolved_cargo


def test_runtime_source_paths_follow_runtime_feature_closure() -> None:
    micro_paths = {
        path.relative_to(ROOT).as_posix()
        for path in RUNTIME_SOURCE_CLOSURE.runtime_source_paths(
            ROOT,
            runtime_features=("stdlib_micro", "no-default-features"),
        )
    }
    full_paths = {
        path.relative_to(ROOT).as_posix()
        for path in RUNTIME_SOURCE_CLOSURE.runtime_source_paths(
            ROOT,
            runtime_features=("stdlib_full", "default-features"),
        )
    }

    common_paths = {
        "runtime/molt-runtime",
        "runtime/molt-cpython-abi",
        "runtime/molt-obj-model",
        "runtime/molt-runtime-core",
        "runtime/molt-runtime-vfs",
        "runtime/build_support",
        "Cargo.toml",
        "Cargo.lock",
        "LICENSE",
    }
    assert common_paths.issubset(micro_paths)
    assert common_paths.issubset(full_paths)
    assert "runtime/molt-runtime-logging" in micro_paths
    assert "runtime/molt-runtime-collections" in micro_paths
    assert "runtime/molt-runtime-asyncio" in micro_paths
    assert "runtime/molt-runtime-stringprep" not in micro_paths
    assert "runtime/molt-runtime-http" not in micro_paths
    assert "runtime/molt-runtime-tk" not in micro_paths
    assert "runtime/molt-runtime-stringprep" in full_paths
    assert "runtime/molt-runtime-http" in full_paths
    assert "runtime/molt-runtime-tk" in full_paths
    assert "runtime/molt-runtime-serial" in full_paths
    assert all((ROOT / path).exists() for path in micro_paths | full_paths)


def test_micro_runtime_features_share_native_and_wasm_ladder() -> None:
    features = RUNTIME_FEATURES._runtime_builtin_features_for_profile(
        "micro",
        target=_target("wasm32-wasip1"),
    )
    native_features = RUNTIME_FEATURES._runtime_builtin_features_for_profile(
        "micro",
        target=_target("x86_64-unknown-linux-gnu"),
    )

    assert set(features) == set(native_features)
    assert "stdlib_tk" not in features
    assert "stdlib_net" not in features
    assert "stdlib_ast" not in features
    assert "stdlib_unicode_names" not in features
    assert "stdlib_logging_ext" in features
    assert "stdlib_serial" not in features
    assert "stdlib_crypto" not in features
    assert "stdlib_compression" not in features


def test_runtime_source_paths_follow_child_feature_activation() -> None:
    paths = {
        path.relative_to(ROOT).as_posix()
        for path in RUNTIME_SOURCE_CLOSURE.runtime_source_paths(
            ROOT,
            runtime_features=(
                "stdlib_micro",
                "molt_tk_native",
                "no-default-features",
            ),
        )
    }

    assert "runtime/molt-runtime-tk" in paths


def test_runtime_builtin_features_wasm_full_is_linked_wasm_surface() -> None:
    features = RUNTIME_FEATURES._runtime_builtin_features_for_profile(
        "full",
        target=_target("wasm32-wasip1"),
    )

    assert set(features) == set(
        RUNTIME_FEATURES._ALL_BUILTIN_FEATURES
    ) | RUNTIME_FEATURES.profile_link_features(
        "full",
        target=_target("wasm32-wasip1"),
    )
    assert "sqlite" not in features
    assert "stdlib_tk" not in features
    # Both the host-call socket provider and pinned Unicode names are available.
    assert "stdlib_net" in features
    assert "stdlib_unicode_names" in features
    assert "stdlib_crypto" in features
    assert "stdlib_compression" in features


def test_runtime_cargo_features_is_cached(monkeypatch) -> None:
    RUNTIME_FEATURES._runtime_cargo_features_cached.cache_clear()
    monkeypatch.setenv("MOLT_RUNTIME_TK_NATIVE", "1")

    first = RUNTIME_FEATURES._runtime_cargo_features(_target(None))
    second = RUNTIME_FEATURES._runtime_cargo_features(_target(None))

    info = RUNTIME_FEATURES._runtime_cargo_features_cached.cache_info()
    assert first == second == ("molt_tk_native",)
    assert info.hits >= 1
    assert info.currsize >= 1


def test_runtime_lib_path_is_stdlib_profile_qualified(
    tmp_path: Path, monkeypatch
) -> None:
    cli_runtime_paths._runtime_lib_path_cached.cache_clear()
    monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path / "target"))

    micro = cli_runtime_paths._runtime_lib_path(
        tmp_path,
        "dev-fast",
        None,
        stdlib_profile="micro",
    )
    full = cli_runtime_paths._runtime_lib_path(
        tmp_path,
        "dev-fast",
        None,
        stdlib_profile="full",
    )
    target_micro = cli_runtime_paths._runtime_lib_path(
        tmp_path,
        "dev-fast",
        "aarch64-apple-darwin",
        stdlib_profile="micro",
    )

    assert micro != full
    assert micro.name == cli_runtime_paths._runtime_lib_archive_name("micro", None)
    assert full.name == cli_runtime_paths._runtime_lib_archive_name("full", None)
    assert target_micro == (
        tmp_path
        / "target"
        / "aarch64-apple-darwin"
        / "dev-fast"
        / cli_runtime_paths._runtime_lib_archive_name("micro", "aarch64-apple-darwin")
    )


@pytest.mark.usefixtures("developer_host_context")
def test_cargo_target_root_ignores_removed_legacy_target_root_env(
    tmp_path: Path,
    monkeypatch,
) -> None:
    legacy_key = "MOLT" + "_TARGET_ROOT"
    monkeypatch.setenv(legacy_key, str(tmp_path / "legacy-target"))
    monkeypatch.setenv("MOLT_SESSION_ID", "alpha/session:beta")

    assert cli_runtime_paths._cargo_target_root(tmp_path) == (
        tmp_path / "target" / "sessions" / "alpha_session_b-575cb2aec94ffa27"
    )


@pytest.mark.usefixtures("developer_host_context")
def test_cargo_target_root_uses_dx_external_session_target_when_required(
    tmp_path: Path,
    monkeypatch,
) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    external_root = tmp_path / "external" / "Molt"
    monkeypatch.setenv("MOLT_EXT_ROOT", str(external_root))
    monkeypatch.setenv("MOLT_REQUIRE_EXTERNAL_ARTIFACTS", "1")
    monkeypatch.setenv("MOLT_SESSION_ID", "agent-one")

    # A shared artifact root keys Cargo intermediates by checkout, then session.
    checkout_target = (
        external_root.resolve()
        / "target"
        / "checkouts"
        / molt_dx.checkout_component(project_root.resolve())
    )
    assert cli_runtime_paths._cargo_target_root(project_root) == (
        checkout_target / "sessions" / "agent-one"
    )
    # Every consumer of the default target reads the same rule: build
    # control and the backend daemon find the state the build leaves.
    from molt.backend_daemon_custody import backend_daemon_root_from_env

    assert backend_daemon_root_from_env(os.environ, project_root=project_root) == (
        cli_runtime_paths._build_state_root(project_root) / "backend_daemon"
    )
    # A generated session never scopes it, as in `molt dx run`, and the
    # target stays outside the project.
    monkeypatch.setenv("MOLT_SESSION_ID_GENERATED", "1")
    assert cli_runtime_paths._cargo_target_root(project_root) == checkout_target
    monkeypatch.setenv("CARGO_TARGET_DIR", str(project_root / "target"))
    with pytest.raises(molt_dx.DxConfigError, match="CARGO_TARGET_DIR"):
        cli_runtime_paths._cargo_target_root(project_root)


@pytest.mark.usefixtures("developer_host_context")
def test_cargo_target_root_memo_tracks_every_environment_read_and_the_cwd(
    tmp_path: Path,
    monkeypatch,
) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    calls = 0
    resolve = cli_runtime_paths.project_cargo_target_dir

    def counted(root, environment):
        nonlocal calls
        calls += 1
        return resolve(root, environment)

    monkeypatch.setattr(cli_runtime_paths, "project_cargo_target_dir", counted)
    monkeypatch.setattr(cli_runtime_paths, "_CARGO_TARGET_ROOTS", {})
    for key in ("CARGO_TARGET_DIR", "MOLT_SESSION_ID", "MOLT_SESSION_ID_GENERATED"):
        monkeypatch.delenv(key, raising=False)

    def expect_direct() -> Path:
        target = cli_runtime_paths._cargo_target_root(project_root)
        assert target == resolve(project_root, os.environ)
        return target

    unscoped = expect_direct()
    assert expect_direct() == unscoped and calls == 1, "an unchanged read set hits"
    # A key read only on another path (the generated-session flag is read
    # once a session id exists) is recorded when that path runs.
    monkeypatch.setenv("MOLT_SESSION_ID", "agent-one")
    scoped = expect_direct()
    assert scoped != unscoped and calls == 2
    monkeypatch.setenv("MOLT_SESSION_ID_GENERATED", "1")
    assert expect_direct() == unscoped and calls == 3
    monkeypatch.setenv("CARGO_TARGET_DIR", "relative-target")
    monkeypatch.chdir(tmp_path)
    assert expect_direct() == tmp_path / "relative-target"
    monkeypatch.chdir(project_root)
    assert expect_direct() == project_root / "relative-target", "the cwd is a key"


def test_cargo_build_env_preserves_public_cargo_defaults_without_dev_request(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    from tests.kache_test_support import isolate_compiler_cache_environment

    isolate_compiler_cache_environment(monkeypatch, tmp_path)
    for key in (
        "MOLT_EXT_ROOT",
        "CARGO_TARGET_DIR",
        "MOLT_REQUIRE_EXTERNAL_ARTIFACTS",
        "MOLT_PREFER_EXTERNAL_ARTIFACTS",
    ):
        monkeypatch.delenv(key, raising=False)

    env = CARGO_EXECUTION._cargo_build_env()

    assert "MOLT_EXT_ROOT" not in env
    assert "CARGO_TARGET_DIR" not in env


def test_runtime_fingerprint_path_is_stdlib_profile_qualified(tmp_path: Path) -> None:
    target_root = tmp_path / "target" / "dev-fast"
    micro = target_root / "libmolt_runtime.stdlib_micro.a"
    full = target_root / "libmolt_runtime.stdlib_full.a"

    micro_fingerprint = cli_artifact_state._runtime_fingerprint_path(
        tmp_path,
        micro,
        "dev-fast",
        None,
    )
    full_fingerprint = cli_artifact_state._runtime_fingerprint_path(
        tmp_path,
        full,
        "dev-fast",
        None,
    )

    assert micro_fingerprint != full_fingerprint
    assert "libmolt_runtime.stdlib_micro.a" in micro_fingerprint.name
    assert "libmolt_runtime.stdlib_full.a" in full_fingerprint.name


@pytest.mark.parametrize("present", [False, True])
def test_artifact_needs_rebuild_checks_regular_artifact_once(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, present: bool
) -> None:
    artifact = tmp_path / "artifact.o"
    if present:
        artifact.write_bytes(b"obj")
    fingerprint = _source_fingerprint("current")
    original_stat = Path.stat
    calls = 0

    def wrapped_stat(self: Path, *, follow_symlinks: bool = True) -> os.stat_result:
        nonlocal calls
        calls += 1
        return original_stat(self, follow_symlinks=follow_symlinks)

    monkeypatch.setattr(Path, "stat", wrapped_stat)
    assert (
        RUNTIME_FINGERPRINTS._artifact_needs_rebuild(
            artifact, fingerprint, {"version": 5, **fingerprint}
        )
        is not present
    )
    assert calls == 1


def test_artifact_needs_rebuild_on_runtime_meta_digest_mismatch(tmp_path: Path) -> None:
    artifact = tmp_path / "libmolt_runtime.a"
    artifact.write_bytes(static_archive_bytes(b"fake-staticlib"))
    fingerprint = _source_fingerprint("current")
    assert RUNTIME_FINGERPRINTS._artifact_needs_rebuild(
        artifact, fingerprint, {"version": 5, **fingerprint, "meta_digest": "other"}
    )


@pytest.mark.parametrize("mutated", [False, True])
def test_runtime_artifact_match_reads_content_even_with_preserved_metadata(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, mutated: bool
) -> None:
    artifact = tmp_path / "libmolt_runtime.a"
    artifact.write_bytes(static_archive_bytes(b"original"))
    fingerprint_path = tmp_path / "runtime.fingerprint.json"
    fingerprint = _source_fingerprint("current")
    RUNTIME_FINGERPRINTS._write_runtime_fingerprint(
        fingerprint_path,
        fingerprint,
        artifact=artifact,
        cargo_environment=compiler_environment_inputs(),
    )
    stored = RUNTIME_FINGERPRINTS._read_runtime_fingerprint(fingerprint_path)
    assert stored is not None
    assert isinstance(stored["artifact_content_identity"], dict)
    metadata = artifact.stat()
    if mutated:
        artifact.write_bytes(static_archive_bytes(b"modified"))
        os.utime(artifact, ns=(metadata.st_atime_ns, metadata.st_mtime_ns))
    original_identity = RUNTIME_FINGERPRINTS.artifact_content_identity
    calls: list[Path] = []

    def capture(path: Path) -> dict[str, object]:
        calls.append(path)
        return original_identity(path)

    monkeypatch.setattr(RUNTIME_FINGERPRINTS, "artifact_content_identity", capture)
    assert (
        RUNTIME_FINGERPRINTS._runtime_artifact_fingerprint_matches(
            artifact,
            fingerprint,
            fingerprint_path,
            require_artifact_digest=True,
            environment=ProcessEnvironment(os.environ),
        )
        is not mutated
    )
    assert calls == [artifact]


def test_runtime_fingerprint_metadata_refresh_preserves_artifact_content_identity(
    tmp_path: Path,
) -> None:
    artifact = tmp_path / "libmolt_runtime.a"
    artifact.write_bytes(static_archive_bytes(b"runtime"))
    fingerprint_path = tmp_path / "runtime.fingerprint.json"
    fingerprint = _source_fingerprint("current")
    RUNTIME_FINGERPRINTS._write_runtime_fingerprint(
        fingerprint_path,
        fingerprint,
        artifact=artifact,
        cargo_environment=compiler_environment_inputs(),
    )
    before = RUNTIME_FINGERPRINTS._read_runtime_fingerprint(fingerprint_path)
    assert before is not None
    refreshed = {
        **fingerprint,
        "cargo_environment": before["cargo_environment"],
        "source_state": {"kind": "diagnostic-only"},
    }
    RUNTIME_FINGERPRINTS._refresh_runtime_fingerprint_metadata(
        fingerprint_path, refreshed
    )
    after = RUNTIME_FINGERPRINTS._read_runtime_fingerprint(fingerprint_path)
    assert after is not None
    assert after["source_state"] == refreshed["source_state"]
    assert after["cargo_environment"] == before["cargo_environment"]
    assert after["artifact_content_identity"] == before["artifact_content_identity"]


def test_prepare_native_link_preserves_codegen_runtime_for_stdlib_profile(
    tmp_path: Path, monkeypatch
) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    target_root = tmp_path / "target"
    monkeypatch.setenv("CARGO_TARGET_DIR", str(target_root))
    cli_runtime_paths._runtime_lib_path_cached.cache_clear()

    output_obj = tmp_path / "output.o"
    output_obj.write_bytes(static_archive_bytes())
    output_binary = tmp_path / "app"
    artifacts_root = tmp_path / "artifacts"
    artifacts_root.mkdir()
    captured_runtime_libs: list[Path] = []
    selected_target = resolve_native_target_spec(None)

    def fake_build_native_link_plan(
        *,
        output_obj: Path,
        stub_path: Path,
        runtime_lib: Path,
        output_binary: Path,
        target: NativeTargetSpec,
        sysroot_path: Path | None,
        profile: str,
        runtime_build_identity: object,
        runtime_codegen_binding: object,
        output_kind: NativeArtifactKind,
        stdlib_kind: NativeArtifactKind,
        stdlib_obj_path: Path | None = None,
        external_link_requirements: tuple[SourceExtensionLinkRequirements, ...] = (),
        bolt_requested: bool = False,
        runtime_image: Path | None = None,
        stdlib_image: object | None = None,
    ) -> NativeLinkPlan:
        del output_obj, stub_path, sysroot_path, profile
        assert runtime_image is None
        assert stdlib_image is None
        assert target is selected_target
        del stdlib_obj_path
        del bolt_requested
        assert runtime_build_identity is selected_identity
        assert runtime_codegen_binding is not None
        assert output_kind is NativeArtifactKind.ARCHIVE
        assert stdlib_kind is NativeArtifactKind.ARCHIVE
        assert all(
            not item.items and not item.retained_symbols
            for item in external_link_requirements
        )
        captured_runtime_libs.append(runtime_lib)
        return NativeLinkPlan(
            target=selected_target,
            capabilities=NativeLinkCapabilities(
                linker=NativeLinkerKind.SYSTEM,
                object_format=selected_target.object_format,
                explicit_no_icf_flag=None,
                # The fake command passes no -final_output flag.
                requests_adhoc_signature=False,
                strips_local_symbols=True,
            ),
            command=("clang", str(runtime_lib), "-o", str(output_binary)),
            runtime_inputs=read_native_link_flags(
                runtime_lib,
                target_triple=None,
                object_format=selected_target.object_format.value,
                runtime_build_identity=runtime_build_identity,
                runtime_codegen_binding=runtime_codegen_binding,
            ),
            linker_hint=None,
            normalized_target=None,
            policy=NativeLinkPolicy(
                preserve_function_identity=True,
                dead_strip=False,
                emit_relocations=False,
                symbol_strip=NativeSymbolStrip.NONE,
                bolt_requested=False,
            ),
        )

    monkeypatch.setattr(
        cli_link_pipeline,
        "_build_native_link_plan",
        fake_build_native_link_plan,
        raising=True,
    )
    monkeypatch.setattr(
        cli_link_fingerprints,
        "_link_fingerprint",
        lambda *args, **kwargs: {
            "hash": "link",
            "rustc": None,
            "inputs_digest": None,
        },
        raising=True,
    )
    monkeypatch.setattr(
        cli_link_fingerprints, "_read_link_fingerprint", lambda path: None
    )
    monkeypatch.setattr(
        cli_link_pipeline,
        "_run_native_link_command",
        lambda **kwargs: subprocess.CompletedProcess(kwargs["link_cmd"], 0, "", ""),
    )

    selected_runtime = cli_runtime_paths._runtime_lib_path(
        project_root, "dev-fast", None, stdlib_profile="full"
    )
    selected_runtime.parent.mkdir(parents=True, exist_ok=True)
    selected_runtime.write_bytes(static_archive_bytes())
    selected_identity = write_test_native_link_manifest(selected_runtime)
    binding = native_codegen_binding(selected_runtime, selected_identity)
    prepared, error = cli_link_pipeline._prepare_native_link(
        output_artifact=output_obj,
        resolved_capability_policy=CapabilityManifest().resolve(),
        artifacts_root=artifacts_root,
        json_output=True,
        output_binary=output_binary,
        runtime_codegen_binding=binding,
        target=selected_target,
        sysroot_path=None,
        profile="dev",
        project_root=project_root,
        diagnostics_enabled=False,
        phase_starts={},
        link_timeout=None,
        warnings=[],
    )

    expected = cli_runtime_paths._runtime_lib_path(
        project_root,
        "dev-fast",
        None,
        stdlib_profile="full",
    )
    assert error is None
    assert prepared is not None
    assert captured_runtime_libs == [expected]
    assert prepared.runtime_lib == expected
    assert str(expected) in prepared.link_cmd


def test_prepare_backend_setup_warms_native_runtime_with_requested_stdlib_profile(
    tmp_path: Path, monkeypatch
) -> None:
    runtime_state = cli_models._RuntimeArtifactState(
        runtime_lib=tmp_path / "libmolt_runtime.a"
    )
    cache_setup = cli_models._BackendCacheSetup(
        backend_environment={},
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_enabled=True,
        cache_key=None,
        function_cache_key=None,
        cache_path=None,
        function_cache_path=None,
        stdlib_object_path=None,
        stdlib_object_cache_key=None,
        stdlib_object_manifest=None,
        cache_candidates=(),
        cache_hit=False,
        cache_hit_tier=None,
    )
    warmed_profiles: list[str | None] = []
    _stub_backend_binary_ensure(monkeypatch, tmp_path)

    monkeypatch.setattr(
        cli_backend_compile,
        "_initialize_runtime_artifact_state",
        lambda *args, **kwargs: runtime_state,
        raising=True,
    )
    monkeypatch.setattr(
        cli_backend_cache_setup,
        "_prepare_backend_cache_setup",
        lambda *args, **kwargs: cache_setup,
        raising=True,
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_stage_runtime_callable_symbols_for_native_codegen",
        lambda *args, **kwargs: ("", None),
        raising=True,
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_maybe_start_native_runtime_lib_ready_async",
        lambda *args, **kwargs: warmed_profiles.append(kwargs["stdlib_profile"]),
        raising=True,
    )

    prepared, err = cli_backend_compile._prepare_backend_setup(
        function_digests=FunctionDigests(),
        split_runtime=False,
        is_wasm=False,
        emit_mode="bin",
        molt_root=tmp_path,
        runtime_cargo_profile="dev-fast",
        target_triple=None,
        json_output=True,
        cargo_timeout=1.0,
        target=admit_target("native"),
        profile="release",
        backend_cargo_profile="dev-fast",
        linked=False,
        project_root=tmp_path,
        cache_dir=None,
        output_artifact=tmp_path / "out",
        warnings=[],
        cache=True,
        ir={"functions": []},
        entry_module="__main__",
        module_graph_metadata=object(),  # type: ignore[arg-type]
        target_python="py312",
        stdlib_profile="full",
        resolved_modules={"molt_msgpack"},
        codegen=CodegenSelection(),
        rust_cpu=RustCpuPolicy.BASELINE,
    )

    assert err is None
    assert prepared is not None
    assert warmed_profiles == ["full"]


def test_prepare_backend_setup_records_backend_stage_timings(
    tmp_path: Path, monkeypatch
) -> None:
    runtime_state = cli_models._RuntimeArtifactState(
        runtime_lib=tmp_path / "libmolt_runtime.a"
    )
    cache_setup = cli_models._BackendCacheSetup(
        backend_environment={},
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_enabled=True,
        cache_key=None,
        function_cache_key=None,
        cache_path=None,
        function_cache_path=None,
        stdlib_object_path=None,
        stdlib_object_cache_key=None,
        stdlib_object_manifest=None,
        cache_candidates=(),
        cache_hit=False,
        cache_hit_tier=None,
    )
    stage_timings_ms: dict[str, float] = {}
    _stub_backend_binary_ensure(monkeypatch, tmp_path)

    monkeypatch.setattr(
        cli_backend_compile,
        "_initialize_runtime_artifact_state",
        lambda *args, **kwargs: runtime_state,
        raising=True,
    )

    def fake_prepare_backend_cache_setup(*args, **kwargs):
        del args
        assert kwargs["stage_timings_ms"] is stage_timings_ms
        assert kwargs["backend_compiler_fingerprint"]
        stage_timings_ms["backend_cache_module_key"] = 4.0
        return cache_setup

    monkeypatch.setattr(
        cli_backend_cache_setup,
        "_prepare_backend_cache_setup",
        fake_prepare_backend_cache_setup,
        raising=True,
    )

    def fake_stage_runtime_callable_symbols(*args, **kwargs):
        del args
        assert kwargs["stage_timings_ms"] is stage_timings_ms
        stage_timings_ms["runtime_callable_symbols_ensure_runtime_lib"] = 1.0
        stage_timings_ms["runtime_callable_symbols_file"] = 2.0
        stage_timings_ms["runtime_callable_symbols_digest"] = 3.0
        return "a" * 64, None

    monkeypatch.setattr(
        cli_backend_compile,
        "_stage_runtime_callable_symbols_for_native_codegen",
        fake_stage_runtime_callable_symbols,
        raising=True,
    )

    prepared, err = cli_backend_compile._prepare_backend_setup(
        function_digests=FunctionDigests(),
        split_runtime=False,
        is_wasm=False,
        emit_mode="bin",
        molt_root=tmp_path,
        runtime_cargo_profile="dev-fast",
        target_triple=None,
        json_output=True,
        cargo_timeout=1.0,
        target=admit_target("native"),
        profile="release",
        backend_cargo_profile="dev-fast",
        linked=False,
        project_root=tmp_path,
        cache_dir=None,
        output_artifact=tmp_path / "out",
        warnings=[],
        cache=True,
        ir={"functions": []},
        entry_module="__main__",
        module_graph_metadata=object(),  # type: ignore[arg-type]
        target_python="py312",
        stdlib_profile="full",
        resolved_modules={"molt_msgpack"},
        stage_timings_ms=stage_timings_ms,
        codegen=CodegenSelection(),
        rust_cpu=RustCpuPolicy.BASELINE,
    )

    assert err is None
    assert prepared is not None
    assert set(stage_timings_ms) == {
        "backend_setup_runtime_callable_symbols",
        "backend_setup_ensure_backend_binary",
        "backend_binary_probe",
        "backend_setup_prepare_cache",
        "backend_cache_module_key",
        "runtime_callable_symbols_ensure_runtime_lib",
        "runtime_callable_symbols_file",
        "runtime_callable_symbols_digest",
    }
    assert all(value >= 0.0 for value in stage_timings_ms.values())


def test_prepare_backend_setup_enables_source_loader_for_native_artifacts(
    tmp_path: Path, monkeypatch
) -> None:
    runtime_state = cli_models._RuntimeArtifactState(
        runtime_lib=tmp_path / "libmolt_runtime.a"
    )
    cache_setup = cli_models._BackendCacheSetup(
        backend_environment={},
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="obj"
        ),
        cache_enabled=True,
        cache_key=None,
        function_cache_key=None,
        cache_path=None,
        function_cache_path=None,
        stdlib_object_path=None,
        stdlib_object_cache_key=None,
        stdlib_object_manifest=None,
        cache_candidates=(),
        cache_hit=False,
        cache_hit_tier=None,
    )
    captured_extra_features: list[tuple[str, ...]] = []
    artifact = _ExternalPackageNativeArtifact(
        package="nativepkg",
        module="nativepkg._native",
        package_dir=tmp_path / "nativepkg",
        path=tmp_path / "nativepkg" / "_native.molt.a",
        manifest_path=tmp_path / "nativepkg" / "extension_manifest.json",
        extension_sha256="0" * 64,
        manifest_sha256="1" * 64,
        capabilities=("module.extension.exec",),
        abi_tag="molt_abi1",
        target_triple="x86_64-unknown-linux-gnu",
        platform_tag="x86_64_unknown_linux_gnu",
        runtime_linkage="static_link",
        artifact_kind="static_archive",
        link_requirements=SourceExtensionLinkRequirements("x86_64-unknown-linux-gnu"),
    )
    native_plan = cli_models._ExternalPackageNativeArtifactPlan(artifacts=(artifact,))
    _stub_backend_binary_ensure(monkeypatch, tmp_path)

    def fake_initialize_runtime_artifact_state(*args, **kwargs):
        del args
        captured_extra_features.append(tuple(kwargs.get("extra_runtime_features", ())))
        return runtime_state

    monkeypatch.setattr(
        cli_backend_compile,
        "_initialize_runtime_artifact_state",
        fake_initialize_runtime_artifact_state,
        raising=True,
    )
    monkeypatch.setattr(
        cli_backend_cache_setup,
        "_prepare_backend_cache_setup",
        lambda *args, **kwargs: cache_setup,
        raising=True,
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_stage_runtime_callable_symbols_for_native_codegen",
        lambda *args, **kwargs: ("", None),
        raising=True,
    )
    monkeypatch.setattr(
        cli_backend_compile,
        "_maybe_start_native_runtime_lib_ready_async",
        lambda *args, **kwargs: None,
        raising=True,
    )

    prepared, err = cli_backend_compile._prepare_backend_setup(
        function_digests=FunctionDigests(),
        split_runtime=False,
        is_wasm=False,
        emit_mode="bin",
        molt_root=tmp_path,
        runtime_cargo_profile="dev-fast",
        target_triple=None,
        json_output=True,
        cargo_timeout=1.0,
        target=admit_target("native"),
        profile="release",
        backend_cargo_profile="dev-fast",
        linked=False,
        project_root=tmp_path,
        cache_dir=None,
        output_artifact=tmp_path / "out",
        warnings=[],
        cache=True,
        ir={"functions": []},
        entry_module="__main__",
        module_graph_metadata=object(),  # type: ignore[arg-type]
        target_python="py312",
        stdlib_profile="full",
        native_artifact_plan=native_plan,
        resolved_modules={"nativepkg"},
        codegen=CodegenSelection(),
        rust_cpu=RustCpuPolicy.BASELINE,
    )

    assert err is None
    assert prepared is not None
    assert captured_extra_features == [("source_extension_loader",)]


def test_internal_batch_build_stdlib_profile_is_explicit_and_validated() -> None:
    assert BuildRequest(file_path=None).stdlib_profile is None
    assert build_request_from_payload({"file_path": None}).stdlib_profile is None
    assert (
        build_request_from_payload(
            {"file_path": None, "stdlib_profile": "standard"}
        ).stdlib_profile
        == "standard"
    )

    for invalid_profile in (1, "nonsense"):
        with pytest.raises(ValueError, match="stdlib_profile"):
            build_request_from_payload(
                {"file_path": None, "stdlib_profile": invalid_profile}
            )


def test_backend_fingerprint_reuses_stored_hash_when_inputs_unchanged(
    tmp_path: Path, monkeypatch
) -> None:
    stub_compiler_admission(monkeypatch)
    write_compiler_lock(tmp_path)
    source = tmp_path / "backend_source.rs"
    source.write_text("pub fn marker() {}\n", encoding="utf-8")
    monkeypatch.setattr(
        cli_backend_binary,
        "_backend_source_paths",
        lambda _project_root, _features=(), *, product: [source],
        raising=True,
    )

    baseline = cli_backend_binary._backend_fingerprint(
        tmp_path,
        cargo_profile="dev-fast",
        build_admission=compiler_build_admission(environment={"RUSTFLAGS": ""}),
        backend_features=(),
    )
    assert baseline is not None

    calls = 0
    original = FILE_HASHING._hash_source_tree_file

    def wrapped(path: Path, root: Path, hasher: object) -> None:
        nonlocal calls
        calls += 1
        original(path, root, hasher)

    monkeypatch.setattr(FILE_HASHING, "_hash_source_tree_file", wrapped, raising=True)
    reused = cli_backend_binary._backend_fingerprint(
        tmp_path,
        cargo_profile="dev-fast",
        build_admission=compiler_build_admission(environment={"RUSTFLAGS": ""}),
        backend_features=(),
        stored_fingerprint=baseline,
    )
    assert reused == baseline
    assert calls == 0


def test_backend_fingerprint_reuses_clean_source_state_without_metadata_scan(
    tmp_path: Path, monkeypatch
) -> None:
    stub_compiler_admission(monkeypatch)
    write_compiler_lock(tmp_path)
    source = tmp_path / "backend_source.rs"
    source.write_text("pub fn marker() {}\n", encoding="utf-8")
    source_state = {
        "schema_version": 1,
        "kind": "git-clean-head",
        "head": "abc123",
    }
    monkeypatch.setattr(
        cli_backend_binary,
        "_backend_source_paths",
        lambda _project_root, _features=(), *, product: [source],
        raising=True,
    )
    monkeypatch.setattr(
        cli_backend_binary,
        "_compiler_clean_source_state",
        lambda _project_root: dict(source_state),
        raising=True,
    )

    baseline = cli_backend_binary._backend_fingerprint(
        tmp_path,
        cargo_profile="dev-fast",
        build_admission=compiler_build_admission(environment={"RUSTFLAGS": ""}),
        backend_features=(),
    )
    assert baseline is not None
    assert baseline["source_state"] == source_state

    def fail_metadata_scan(*_args, **_kwargs):
        raise AssertionError("clean source state should skip metadata scan")

    monkeypatch.setattr(
        cli_backend_binary,
        "_hash_source_tree_metadata",
        fail_metadata_scan,
        raising=True,
    )
    monkeypatch.setattr(
        cli_backend_binary, "admitted_source_files", fail_metadata_scan, raising=True
    )
    reused = cli_backend_binary._backend_fingerprint(
        tmp_path,
        cargo_profile="dev-fast",
        build_admission=compiler_build_admission(environment={"RUSTFLAGS": ""}),
        backend_features=(),
        stored_fingerprint=baseline,
    )
    assert reused == baseline


def test_clean_source_state_rechecks_unguarded_git_status(
    tmp_path: Path, monkeypatch
) -> None:
    calls: list[dict[str, object]] = []

    def fake_run(
        cmd: list[str],
        **kwargs: object,
    ) -> subprocess.CompletedProcess[str]:
        calls.append({"cmd": cmd, **kwargs})
        return subprocess.CompletedProcess(
            cmd,
            0,
            "\n".join(
                [
                    "# branch.oid abc123",
                    "# branch.head main",
                    "# branch.upstream origin/main",
                    "# branch.ab +0 -0",
                ]
            ),
            "",
        )

    monkeypatch.setattr(
        COMPILER_METADATA, "_run_completed_command", fake_run, raising=True
    )

    state = COMPILER_METADATA._compiler_clean_source_state(tmp_path)
    again = COMPILER_METADATA._compiler_clean_source_state(tmp_path)
    assert state == {
        "schema_version": 1,
        "kind": "git-clean-head",
        "head": "abc123",
    }
    assert again == state
    assert len(calls) == 2
    assert calls[0]["cmd"] == [
        "git",
        "-C",
        str(tmp_path.resolve()),
        "status",
        "--porcelain=v2",
        "--branch",
        "--untracked-files=all",
    ]
    assert calls[0]["memory_guard_prefix"] is None
    assert calls[0]["timeout"] == 5.0


def test_clean_source_state_fails_closed_when_status_reports_changes(
    tmp_path: Path, monkeypatch
) -> None:

    def fake_run(
        cmd: list[str],
        **kwargs: object,
    ) -> subprocess.CompletedProcess[str]:
        del kwargs
        return subprocess.CompletedProcess(
            cmd,
            0,
            "\n".join(
                [
                    "# branch.oid abc123",
                    "# branch.head main",
                    "? untracked.py",
                ]
            ),
            "",
        )

    monkeypatch.setattr(
        COMPILER_METADATA, "_run_completed_command", fake_run, raising=True
    )

    state = COMPILER_METADATA._compiler_clean_source_state(tmp_path)
    assert state is None


def test_rustc_version_is_cached(tmp_path: Path, monkeypatch) -> None:
    COMPILER_METADATA._rustc_version.cache_clear()
    monkeypatch.setattr(
        COMPILER_METADATA,
        "_rustc_version_cache_path",
        lambda identity_digest: tmp_path / f"rustc-{identity_digest}.json",
        raising=True,
    )
    calls = 0

    def fake_run(*args, **kwargs) -> subprocess.CompletedProcess[str]:
        nonlocal calls
        del args, kwargs
        calls += 1
        return subprocess.CompletedProcess(
            ["rustc", "-Vv"],
            0,
            "release: 1.0.0\n",
            "",
        )

    monkeypatch.setattr(
        COMPILER_METADATA, "_run_completed_command", fake_run, raising=True
    )
    first = COMPILER_METADATA._rustc_version()
    second = COMPILER_METADATA._rustc_version()
    assert first == "release: 1.0.0"
    assert second == first
    assert calls == 1
    COMPILER_METADATA._rustc_version.cache_clear()
    third = COMPILER_METADATA._rustc_version()
    assert third == first
    assert calls == 1
    COMPILER_METADATA._rustc_version.cache_clear()


def test_runtime_fingerprint_read_observes_same_size_preserved_mtime_rewrite(
    tmp_path: Path,
) -> None:
    fingerprint_path = tmp_path / "runtime.fingerprint.json"
    first_fingerprint = _source_fingerprint("first")
    second_fingerprint = _source_fingerprint("other")
    RUNTIME_FINGERPRINTS._write_runtime_fingerprint(
        fingerprint_path,
        first_fingerprint,
        cargo_environment=compiler_environment_inputs(),
    )
    first = RUNTIME_FINGERPRINTS._read_runtime_fingerprint(fingerprint_path)
    metadata = fingerprint_path.stat()
    RUNTIME_FINGERPRINTS._write_runtime_fingerprint(
        fingerprint_path,
        second_fingerprint,
        cargo_environment=compiler_environment_inputs(),
    )
    assert fingerprint_path.stat().st_size == metadata.st_size
    os.utime(fingerprint_path, ns=(metadata.st_atime_ns, metadata.st_mtime_ns))
    second = RUNTIME_FINGERPRINTS._read_runtime_fingerprint(fingerprint_path)
    assert first == {
        "version": 5,
        **first_fingerprint,
        "cargo_environment": compiler_environment_inputs().to_dict(),
    }
    assert second == {
        "version": 5,
        **second_fingerprint,
        "cargo_environment": compiler_environment_inputs().to_dict(),
    }


def test_runtime_cargo_features_include_profiling_instruments(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The runtime-call census and the pc sampler (HF-198) are opt-in: each
    # adds its own cargo feature, so it keys its own runtime artifact, and a
    # wasm target ignores both.
    monkeypatch.setenv("MOLT_RUNTIME_TK_NATIVE", "0")
    for name in (
        "MOLT_RUNTIME_GPU_METAL",
        "MOLT_RUNTIME_GPU_WEBGPU",
        "MOLT_RUNTIME_GPU_CUDA",
        "MOLT_RUNTIME_GPU_HIP",
    ):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.delenv("MOLT_RUNTIME_PC_SAMPLER", raising=False)
    monkeypatch.setenv("MOLT_RUNTIME_CALL_CENSUS", "1")
    RUNTIME_FEATURES._runtime_cargo_features_cached.cache_clear()
    assert RUNTIME_FEATURES._runtime_cargo_features(_target(None)) == ("call-census",)

    monkeypatch.setenv("MOLT_RUNTIME_PC_SAMPLER", "yes")
    RUNTIME_FEATURES._runtime_cargo_features_cached.cache_clear()
    assert RUNTIME_FEATURES._runtime_cargo_features(_target(None)) == (
        "call-census",
        "pc-sampler",
    )

    monkeypatch.setenv("MOLT_RUNTIME_CALL_CENSUS", "0")
    monkeypatch.setenv("MOLT_RUNTIME_PC_SAMPLER", "")
    RUNTIME_FEATURES._runtime_cargo_features_cached.cache_clear()
    assert RUNTIME_FEATURES._runtime_cargo_features(_target(None)) == ()
    monkeypatch.setenv("MOLT_RUNTIME_CALL_CENSUS", "1")
    RUNTIME_FEATURES._runtime_cargo_features_cached.cache_clear()
    assert RUNTIME_FEATURES._runtime_cargo_features(_target("wasm32-wasip1")) == ()
