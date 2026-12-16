from __future__ import annotations

from tests.runtime_build_identity_helper import runtime_cargo_environment_inputs

from tests.compiler_identity_helper import (
    compiler_build_admission,
    stub_compiler_admission,
    write_compiler_lock,
)

from functools import partial

import importlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Literal
from molt._wasm_runtime_exports import wasm_split_runtime_export_rename_map
from molt.cli import wasm_link_inputs
from molt.cli.build_request import BuildProfile
from molt.wasi_sysroot import normalize_wasi_sysroot
from molt.cli.models import _RuntimeArtifactState
from molt.cli.product_store import ProductStore
from molt.cli.runtime_artifact_selection import RuntimeCrateType
from molt.cli.runtime_wasm_generation import (
    RuntimeWasmCodegenUse,
    RuntimeWasmGeneration,
    bind_runtime_wasm_codegen,
    publish_stored_runtime_wasm_generation,
)
from molt.cli import runtime_wasm_pair_build as RUNTIME_WASM_PAIR
from molt.cli import artifact_state as ARTIFACT_STATE
from molt.cli import runtime_identity_schema as RUNTIME_SCHEMA
from tests.runtime_build_identity_helper import (
    RuntimeFixtureRoot,
    bind_runtime_wasm_specs,
    publication_executor,
    runtime_cargo_plan,
    runtime_wasi_c_abi_plan,
    runtime_build_identity as make_runtime_build_identity,
)

import pytest

import molt.wasm_artifact as wasm_artifact
from molt.cli import backend_binary as cli_backend_binary
from molt.cli import entrypoint_dispatch, entrypoint_parser, runtime_build
from tests.cli.process_guard import run_cli_test_process
from molt.cli import command_runtime as cli_command_runtime
from molt.cargo_execution_policy import default_nested_process_timeout_seconds
from tests.process_guard_common import GuardedProcessRole

RUNTIME_FINGERPRINTS = importlib.import_module("molt.cli.runtime_fingerprints")
RUNTIME_BUILD = importlib.import_module("molt.cli.runtime_build")
RUNTIME_WASM_BUILD = importlib.import_module("molt.cli.runtime_wasm_build")
RUNTIME_WASM_BUILD_SPEC = importlib.import_module("molt.cli.runtime_wasm_build_spec")
RUNTIME_WASM_BUILD_SUPPORT = importlib.import_module(
    "molt.cli.runtime_wasm_build_support"
)
RUNTIME_WASM_FAILURE = importlib.import_module("molt.cli.runtime_wasm_failure")
RUNTIME_WASM_VALIDATION = importlib.import_module("molt.cli.runtime_wasm_validation")
WASM_TOOLCHAIN = importlib.import_module("molt.cli.wasm_toolchain")
WASM_LINK_ARGS = importlib.import_module("molt.cli.wasm_link_args")

_TEST_RUNTIME_FINGERPRINT_HASH = "ab" * 32


@pytest.fixture(autouse=True)
def admitted_validator_for_artifact_controls(monkeypatch, tmp_path):
    from tests.runtime_build_identity_helper import wasm_validator_discovery

    # Tool installation is outside these artifact/custody controls. Dedicated
    # readiness controls below replace this boundary with the actual refusal.
    discovery = wasm_validator_discovery(tmp_path)
    monkeypatch.setattr(
        RUNTIME_WASM_VALIDATION, "require_pinned_tool", lambda _name: discovery
    )
    return discovery


def _valid_wasm_bytes(label: bytes = b"") -> bytes:
    if not label:
        return wasm_artifact._build_wasm_sections([])
    payload = wasm_artifact._write_wasm_string("molt.test") + label
    return wasm_artifact._build_wasm_sections([(0, payload)])


@pytest.mark.parametrize("provider", ["runtime", "cpython-abi"])
@pytest.mark.parametrize("ending", ["\n", "\r\n"])
def test_cargo_artifact_selection_preserves_literal_unicode_filename_separators(
    tmp_path: Path, provider: str, ending: str
) -> None:
    target_root = tmp_path / "target"
    directory = target_root / "dep\u2028info\u0085state\u2029"
    runtime = provider == "runtime"
    package = "molt-runtime" if runtime else "molt-lang-cpython-abi"
    target_name = "molt_runtime" if runtime else "molt_cpython_abi"
    names = (
        ("molt_runtime.wasm", "libmolt_runtime.a")
        if runtime
        else ("libmolt_cpython_abi.a",)
    )
    paths = [directory / name for name in names]

    def report(*, package_name=package, target=target_name, filenames=paths):
        return {
            "reason": "compiler-artifact",
            "package_id": f"path+file:///workspace/{package_name}#{package_name}@1.0.0",
            "target": {"name": target},
            "filenames": list(map(str, filenames)),
        }

    def transcript(records):
        return ending.join(
            json.dumps(record, ensure_ascii=False)
            for record in [*records, {"reason": "build-finished", "success": True}]
        )

    def selected(stdout):
        if runtime:
            return RUNTIME_WASM_BUILD_SUPPORT._reported_runtime_artifacts_from_cargo_stdout(
                stdout, target_root=target_root
            )
        return RUNTIME_WASM_BUILD_SUPPORT._reported_cpython_abi_staticlib_from_cargo_stdout(
            stdout, target_root=target_root
        )

    unrelated = [
        report(package_name="unrelated-package"),
        report(target="unrelated_target"),
        report(filenames=[tmp_path / "outside\u2028target" / name for name in names]),
        {**report(), "reason": "compiler-message"},
    ]
    expected = (
        {RuntimeCrateType.CDYLIB: paths[0], RuntimeCrateType.STATICLIB: paths[1]}
        if runtime
        else paths[0]
    )
    assert selected(transcript([report(), *unrelated])) == expected
    assert selected(transcript(unrelated)) == ({} if runtime else None)


@pytest.fixture(autouse=True)
def _isolated_runtime_wasm_cache(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("MOLT_CACHE", str(tmp_path / "runtime-cache"))
    from molt import default_paths

    default_paths._default_user_state_cached.cache_clear()


@pytest.mark.parametrize(
    "required_features", [frozenset(), frozenset({"molt_gpu_primitives"})]
)
@pytest.mark.parametrize(
    ("profile", "requested"), [("dev", "dev-fast"), ("release", "release")]
)
@pytest.mark.parametrize(
    ("kind", "expected_use", "expected_binding", "expected_members"),
    [
        ("shared", RuntimeWasmCodegenUse.DEPLOYED_RUNTIME, False, {"shared"}),
        ("both", RuntimeWasmCodegenUse.DEPLOYED_RUNTIME, False, {"shared", "reloc"}),
        ("reloc", RuntimeWasmCodegenUse.LINKED, True, {"reloc"}),
    ],
)
def test_prebuild_runtime_wasm_routes_through_runtime_artifact_state(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    required_features: frozenset[str],
    profile: BuildProfile,
    requested: str,
    kind: Literal["shared", "reloc", "both"],
    expected_use: RuntimeWasmCodegenUse,
    expected_binding: bool,
    expected_members: set[str],
) -> None:
    monkeypatch.delenv("MOLT_DEV_CARGO_PROFILE", raising=False)
    monkeypatch.delenv("MOLT_RELEASE_CARGO_PROFILE", raising=False)
    calls: list[tuple[str, float | None, str | None, Path]] = []
    published: dict[str, str] = {}

    def fake_ensure_runtime_wasm_both(
        runtime_state: _RuntimeArtifactState,
        *,
        build_profile: BuildProfile,
        json_output: bool,
        cargo_profile: str,
        cargo_timeout: float | None,
        project_root: Path,
        simd_enabled: bool,
        freestanding: bool,
        stdlib_profile: str | None,
        resolved_modules: set[str] | frozenset[str] | None,
        required_exports: set[str] | frozenset[str] | None,
        required_link_features: frozenset[str],
        bind_for_codegen: bool,
        codegen_use: RuntimeWasmCodegenUse,
    ) -> bool:
        assert build_profile == profile
        assert json_output and simd_enabled and not freestanding
        assert resolved_modules is None and required_exports is None
        assert required_link_features == required_features
        assert bind_for_codegen is expected_binding
        assert codegen_use is expected_use
        assert runtime_state.runtime_wasm_pair is None
        assert runtime_state.runtime_wasm_codegen_binding is None
        reloc_only = kind == "reloc"
        source_shared = None if reloc_only else tmp_path / "shared.wasm"
        source_reloc = tmp_path / "reloc.wasm"
        if source_shared is not None:
            source_shared.write_bytes(_valid_wasm_bytes(b"shared"))
        source_reloc.write_bytes(_valid_wasm_bytes(b"reloc"))
        generation = publish_stored_runtime_wasm_generation(
            ProductStore(tmp_path / "store" / "wasm-runtime"),
            shared_identity=None
            if reloc_only
            else make_runtime_build_identity("shared"),
            reloc_identity=make_runtime_build_identity("reloc", reloc_only=reloc_only),
            cargo_environment=runtime_cargo_environment_inputs(),
            source_shared=source_shared,
            source_reloc=source_reloc,
        )
        runtime_state.runtime_wasm_pair = generation
        published.update(
            generation=str(generation.manifest), reloc=str(generation.reloc)
        )
        if isinstance(generation, RuntimeWasmGeneration):
            published["shared"] = str(generation.shared)
        if bind_for_codegen:
            runtime_state.runtime_wasm_codegen_binding = bind_runtime_wasm_codegen(
                generation, required_exports, use=codegen_use
            )
        calls.append((cargo_profile, cargo_timeout, stdlib_profile, project_root))
        return True

    monkeypatch.setattr(
        RUNTIME_BUILD,
        "_ensure_runtime_wasm_both",
        fake_ensure_runtime_wasm_both,
        raising=True,
    )

    assert (
        RUNTIME_BUILD._prebuild_runtime_wasm(
            project_root=tmp_path,
            kind=kind,
            json_output=True,
            build_profile=profile,
            cargo_timeout=1200.0,
            simd_enabled=True,
            freestanding=False,
            stdlib_profile="micro",
            required_link_features=required_features,
        )
        == 0
    )

    assert calls == [(requested, 1200.0, "micro", tmp_path)]
    payload = json.loads(capsys.readouterr().out)
    assert payload["artifacts"] == {
        member: published[member] for member in expected_members | {"generation"}
    }


def test_prebuild_runtime_wasm_json_failure_is_machine_readable(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setattr(
        RUNTIME_BUILD,
        "_ensure_runtime_wasm_both",
        lambda *_args, **_kwargs: False,
        raising=True,
    )

    assert (
        RUNTIME_BUILD._prebuild_runtime_wasm(
            project_root=tmp_path,
            kind="shared",
            json_output=True,
            build_profile="dev",
            cargo_timeout=1200.0,
        )
        == 1
    )

    assert json.loads(capsys.readouterr().out) == {
        "error": "Runtime WASM prebuild failed.",
        "status": "error",
    }


def test_prebuild_runtime_wasm_json_preserves_exact_failure_authority(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    def fail_with_evidence(runtime_state, **_kwargs):  # noqa: ANN001, ANN003
        return RUNTIME_WASM_FAILURE.record_runtime_wasm_failure(
            runtime_state,
            project_root=tmp_path,
            stage="identity-provisioning",
            summary="Runtime WASM identity provisioning failed: poisoned sysroot",
        )

    monkeypatch.setattr(
        RUNTIME_BUILD,
        "_ensure_runtime_wasm_both",
        fail_with_evidence,
        raising=True,
    )

    assert (
        RUNTIME_BUILD._prebuild_runtime_wasm(
            project_root=tmp_path,
            kind="shared",
            json_output=True,
            build_profile="dev",
            cargo_timeout=1200.0,
        )
        == 1
    )

    captured = capsys.readouterr()
    assert "poisoned sysroot" in captured.err
    payload = json.loads(captured.out)
    assert payload["status"] == "error"
    assert payload["failure"]["stage"] == "identity-provisioning"
    assert "poisoned sysroot" in payload["failure"]["summary"]
    evidence_path = Path(payload["failure"]["evidence_path"])
    assert json.loads(evidence_path.read_text(encoding="utf-8"))["schema"] == (
        "molt.runtime-wasm-build-failure.v1"
    )


def test_internal_runtime_wasm_build_cli_routes_to_runtime_prebuild(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls: list[dict[str, object]] = []

    def fake_prebuild_runtime_wasm(**kwargs: object) -> int:
        calls.append(kwargs)
        return 0

    monkeypatch.setattr(
        runtime_build,
        "_prebuild_runtime_wasm",
        fake_prebuild_runtime_wasm,
        raising=True,
    )

    parser = entrypoint_parser._build_entrypoint_parser()
    args = parser.parse_args(
        [
            "internal-runtime-wasm-build",
            "--build-profile",
            "dev",
            "--kind",
            "shared",
            "--cargo-timeout",
            "1200",
            "--runtime-feature",
            "molt_gpu_primitives",
            "--json",
        ]
    )

    assert (
        entrypoint_dispatch._dispatch_entrypoint_command(
            args,
            parser=parser,
            build_fn=lambda _request: 0,
            config_root=tmp_path,
            config={},
            build_cfg={},
            run_cfg={},
            compare_cfg={},
            test_cfg={},
            diff_cfg={},
            extension_cfg={},
            publish_cfg={},
            cfg_capabilities=None,
        )
        == 0
    )
    assert calls[0]["required_link_features"] == frozenset({"molt_gpu_primitives"})
    assert calls == [
        {
            "project_root": tmp_path,
            "kind": "shared",
            "required_link_features": frozenset({"molt_gpu_primitives"}),
            "json_output": True,
            "build_profile": "dev",
            "cargo_timeout": 1200.0,
            "simd_enabled": True,
            "freestanding": False,
            "stdlib_profile": None,
            "verbose": False,
        }
    ]


def test_is_valid_wasm_binary_accepts_structural_empty_module(
    tmp_path: Path,
) -> None:
    artifact = tmp_path / "ok.wasm"
    artifact.write_bytes(_valid_wasm_bytes())
    assert wasm_artifact.inspect_wasm_binary(artifact) == "valid"
    assert wasm_artifact.is_valid_wasm_binary(artifact)


def test_is_valid_wasm_binary_rejects_trailing_junk(tmp_path: Path) -> None:
    artifact = tmp_path / "junk.wasm"
    artifact.write_bytes(b"\x00asm\x01\x00\x00\x00rest")
    assert wasm_artifact.inspect_wasm_binary(artifact) == "invalid"
    assert not wasm_artifact.is_valid_wasm_binary(artifact)


def test_is_valid_wasm_binary_rejects_zero_filled_file(tmp_path: Path) -> None:
    artifact = tmp_path / "bad.wasm"
    artifact.write_bytes(b"\x00" * 32)
    assert wasm_artifact.inspect_wasm_binary(artifact) == "invalid"
    assert not wasm_artifact.is_valid_wasm_binary(artifact)


def test_inspect_wasm_binary_reports_missing(tmp_path: Path) -> None:
    artifact = tmp_path / "missing.wasm"
    assert wasm_artifact.inspect_wasm_binary(artifact) == "missing"


@pytest.mark.slow
def test_ensure_runtime_reloc_wasm_exports_wasi_clock_ids(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    if shutil.which("cargo") is None:
        pytest.skip("cargo required")
    wasm_objdump = shutil.which("wasm-objdump")
    if wasm_objdump is None:
        pytest.skip("wasm-objdump required")

    project_root = Path(__file__).resolve().parents[2]
    # The product store holds one pair per input identity, so a warm runtime
    # is admitted instead of rebuilt cold per run.
    monkeypatch.setenv("MOLT_BACKEND_DAEMON", "0")

    runtime_state = _RuntimeArtifactState()
    # This empty private target uses the canonical cold-build envelope.
    assert RUNTIME_WASM_PAIR._ensure_runtime_wasm_both(
        runtime_state,
        build_profile="release",
        json_output=True,
        cargo_profile="dev-fast",
        cargo_timeout=default_nested_process_timeout_seconds(
            GuardedProcessRole.BUILD.value
        ),
        project_root=project_root,
        simd_enabled=True,
        freestanding=False,
        stdlib_profile="full",
        resolved_modules=None,
        required_exports=None,
    )
    assert runtime_state.runtime_wasm_pair is not None
    runtime_reloc = runtime_state.runtime_wasm_pair.reloc

    result = run_cli_test_process(
        [wasm_objdump, "-x", str(runtime_reloc)],
        text=True,
        cwd=project_root,
        check=True,
    )
    exports = result.stdout or ""
    assert "D <_CLOCK_PROCESS_CPUTIME_ID> [ undefined" not in exports
    assert "D <_CLOCK_THREAD_CPUTIME_ID> [ undefined" not in exports
    assert "D <_CLOCK_PROCESS_CPUTIME_ID>" in exports
    assert "D <_CLOCK_THREAD_CPUTIME_ID>" in exports


def test_run_subprocess_captured_to_tempfiles_respects_cwd(tmp_path: Path) -> None:
    workdir = tmp_path / "work"
    workdir.mkdir()
    result = cli_command_runtime._run_subprocess_captured_to_tempfiles(
        [
            sys.executable,
            "-c",
            "import os,sys; sys.stdout.write(os.getcwd())",
        ],
        cwd=workdir,
    )
    assert result.returncode == 0
    assert os.path.samefile(result.stdout.decode("utf-8"), workdir)


def test_backend_fingerprint_recomputes_when_rustflags_change(
    tmp_path: Path, monkeypatch
) -> None:
    stub_compiler_admission(monkeypatch)
    project_root = tmp_path / "repo"
    project_root.mkdir()
    write_compiler_lock(project_root)

    monkeypatch.setattr(
        cli_backend_binary,
        "_backend_source_paths",
        lambda *_args, product: (),
        raising=True,
    )
    monkeypatch.setattr(
        cli_backend_binary,
        "_hash_source_tree_metadata",
        lambda *args, **kwargs: ("same-inputs", 0),
        raising=True,
    )

    first = cli_backend_binary._backend_fingerprint(
        project_root,
        cargo_profile="dev-fast",
        build_admission=compiler_build_admission(
            environment={"RUSTFLAGS": "-C link-arg=--export-if-defined=molt_a"}
        ),
        backend_features=("probe-backend",),
        stored_fingerprint=None,
    )
    assert first is not None

    second = cli_backend_binary._backend_fingerprint(
        project_root,
        cargo_profile="dev-fast",
        build_admission=compiler_build_admission(
            environment={"RUSTFLAGS": "-C link-arg=--export-if-defined=molt_b"}
        ),
        backend_features=("probe-backend",),
        stored_fingerprint=first,
    )
    assert second is not None
    assert second["hash"] != first["hash"]


def test_wasm_link_args_response_file_path_is_absolute(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.chdir(tmp_path)

    response_path = WASM_LINK_ARGS.write_wasm_link_args_response_file(
        Path("relative") / ".molt_link_args",
        label="molt runtime reloc",
        link_args=["--export-if-defined=molt_required_export"],
    )

    assert response_path.is_absolute()
    assert response_path.read_text(encoding="utf-8") == (
        "--export-if-defined=molt_required_export\n"
    )


def test_link_runtime_staticlib_to_reloc_wasm_uses_absolute_paths(
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.chdir(tmp_path)
    staticlib = Path("target") / "wasm32-wasip1" / "release" / "libmolt_runtime.a"
    libc = Path("toolchain") / "wasm32-wasip1" / "libc.a"
    staticlib.parent.mkdir(parents=True)
    libc.parent.mkdir(parents=True)
    staticlib.write_bytes(b"archive")
    libc.write_bytes(b"libc")
    captured: dict[str, object] = {}

    monkeypatch.setattr(
        WASM_TOOLCHAIN,
        "resolve_wasm_linker",
        lambda _compiler_root: WASM_TOOLCHAIN.WasmLinkerIdentity(
            Path("wasm-ld"), "22.1.8", None, "a" * 64
        ),
        raising=True,
    )
    monkeypatch.setattr(
        wasm_link_inputs, "wasm_wasi_libc_archive", lambda: libc, raising=True
    )
    monkeypatch.setattr(
        RUNTIME_WASM_BUILD_SUPPORT,
        "_is_valid_runtime_wasm_artifact",
        lambda path: True,
        raising=True,
    )

    def fake_run_completed_command(
        cmd: list[str],
        *,
        cwd: Path,
        env: dict[str, str] | None,
        capture_output: bool,
        memory_guard_prefix: str | None = None,
        timeout: float | None = None,
    ) -> subprocess.CompletedProcess[str]:
        del env, capture_output, memory_guard_prefix, timeout
        captured["cmd"] = list(cmd)
        captured["cwd"] = cwd
        output_path = Path(cmd[cmd.index("-o") + 1])
        output_path.parent.mkdir(parents=True, exist_ok=True)
        output_path.write_bytes(_valid_wasm_bytes(b"reloc"))
        return subprocess.CompletedProcess(cmd, 0, "", "")

    monkeypatch.setattr(
        RUNTIME_WASM_BUILD_SUPPORT,
        "_run_completed_command",
        fake_run_completed_command,
        raising=True,
    )

    output = Path("runtime") / "molt_runtime_reloc.wasm"
    assert RUNTIME_WASM_BUILD_SUPPORT._link_runtime_staticlib_to_reloc_wasm(
        staticlib_path=staticlib,
        output_path=output,
        json_output=True,
        link_timeout=5.0,
        cargo_plan=runtime_cargo_plan(
            tmp_path,
            fixture_root=runtime_fixture_root,
            env={},
            cargo_command=("cargo",),
            requested_target="wasm32-wasip1",
        ),
        publication=RUNTIME_WASM_BUILD_SUPPORT.runtime_reloc_publication_action(
            ("-C", "link-arg=--export-if-defined=molt_required"),
            module_name=output.name,
            executor=publication_executor(
                RUNTIME_SCHEMA.RuntimePublicationTransform.RELOC
            ),
        ),
    )

    cmd = captured["cmd"]
    response_arg = next(arg for arg in cmd if arg.startswith("@"))
    assert [arg for arg in cmd if arg.startswith("--soname=")] == [
        "--soname=molt_runtime_reloc.wasm"
    ]
    assert Path(cmd[cmd.index("-o") + 1]).name != output.name
    assert Path(response_arg[1:]).is_absolute()
    assert Path(response_arg[1:]).read_text(encoding="utf-8").splitlines() == [
        "--export-if-defined=molt_required"
    ]
    assert Path(cmd[cmd.index("-o") + 1]).is_absolute()
    assert Path(cmd[cmd.index("--whole-archive") + 1]).is_absolute()
    assert Path(cmd[cmd.index("--no-whole-archive") + 1]).is_absolute()
    assert captured["cwd"] == output.resolve(strict=False).parent
    assert output.exists()


def test_wasi_sysroot_python_resolver_accepts_distro_target_include_layout(
    tmp_path: Path,
) -> None:
    root = tmp_path / "usr"
    host_include = root / "include"
    target_include = host_include / "wasm32-wasi"
    target_lib = root / "lib" / "wasm32-wasi"
    host_include.mkdir(parents=True)
    target_include.mkdir(parents=True)
    target_lib.mkdir(parents=True)
    (host_include / "errno.h").write_text("#define HOST_ERRNO 1\n", encoding="utf-8")
    (target_include / "errno.h").write_text("#define WASI_ERRNO 1\n", encoding="utf-8")

    assert normalize_wasi_sysroot(root) == root.resolve(strict=False)
    assert normalize_wasi_sysroot(target_include) == root.resolve(strict=False)


def test_runtime_build_scripts_share_wasi_sysroot_authority() -> None:
    repo_root = Path(__file__).resolve().parents[2]
    shared = repo_root / "runtime" / "build_support" / "wasi_sysroot.rs"
    runtime_build = repo_root / "runtime" / "molt-runtime" / "build.rs"
    abi_build = repo_root / "runtime" / "molt-cpython-abi" / "build.rs"

    shared_text = shared.read_text(encoding="utf-8")
    runtime_text = runtime_build.read_text(encoding="utf-8")
    abi_text = abi_build.read_text(encoding="utf-8")

    protocol = repo_root / "src/molt/wasi_c_abi_protocol.txt"
    assert protocol.is_file()
    assert 'include_str!("../../src/molt/wasi_c_abi_protocol.txt")' in shared_text
    assert '"MOLT_WASI_C_ABI_PLAN"' in shared_text
    assert "mod wasi_sysroot" in runtime_text and "mod wasi_sysroot" in abi_text
    assert "WasiCAbiPlan::from_environment()" in runtime_text
    assert "WasiCAbiPlan::from_environment()" in abi_text
    # The provider owns both choices. Builder calls may be chained in either order.
    assert ".target(provider.c_target())" in abi_text
    assert ".compiler(&provider.driver)" in abi_text
    for retired in (
        "/usr/share/wasi-sysroot",
        "WASI_SDK_PREFIX",
        "MOLT_TARGET_ROOT",
        "vendor/wasm-builtins",
    ):
        assert retired not in shared_text
    assert "std::fs::copy" not in runtime_text


def test_link_runtime_staticlib_to_reloc_wasm_does_not_whole_archive_libc(
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    staticlib = tmp_path / "libmolt_runtime.a"
    staticlib.write_bytes(b"archive")
    runtime_wasm = tmp_path / "molt_runtime_reloc.wasm"
    libc_archive = tmp_path / "libc.a"
    libc_archive.write_bytes(b"libc")
    export_link_args = (
        "-C",
        "link-arg=--export-if-defined=molt_reloc_required_export",
        "-C",
        "link-arg=--export-if-defined=molt_reloc_other_export",
    )
    captured: dict[str, object] = {}

    def fake_run(cmd, **kwargs):  # type: ignore[no-untyped-def]
        captured["cmd"] = list(cmd)
        captured["kwargs"] = dict(kwargs)
        output = Path(cmd[cmd.index("-o") + 1])
        output.write_bytes(_valid_wasm_bytes(b"reloc"))
        return subprocess.CompletedProcess(cmd, 0, "", "")

    monkeypatch.setattr(
        WASM_TOOLCHAIN,
        "resolve_wasm_linker",
        lambda _compiler_root: WASM_TOOLCHAIN.WasmLinkerIdentity(
            Path("/usr/bin/wasm-ld"), "22.1.8", None, "a" * 64
        ),
    )
    monkeypatch.setattr(
        wasm_link_inputs,
        "wasm_wasi_libc_archive",
        lambda: libc_archive,
        raising=True,
    )
    monkeypatch.setattr(
        RUNTIME_WASM_BUILD_SUPPORT, "_run_completed_command", fake_run, raising=True
    )
    monkeypatch.setattr(
        RUNTIME_WASM_BUILD_SUPPORT,
        "_is_valid_runtime_wasm_artifact",
        lambda path: True,
        raising=True,
    )

    assert RUNTIME_WASM_BUILD_SUPPORT._link_runtime_staticlib_to_reloc_wasm(
        staticlib_path=staticlib,
        output_path=runtime_wasm,
        json_output=True,
        link_timeout=5.0,
        cargo_plan=runtime_cargo_plan(
            tmp_path,
            fixture_root=runtime_fixture_root,
            env={},
            cargo_command=("cargo",),
            requested_target="wasm32-wasip1",
        ),
        publication=RUNTIME_WASM_BUILD_SUPPORT.runtime_reloc_publication_action(
            export_link_args,
            module_name=runtime_wasm.name,
            executor=publication_executor(
                RUNTIME_SCHEMA.RuntimePublicationTransform.RELOC
            ),
        ),
    )

    cmd = captured["cmd"]
    assert cmd[:2] == [str(runtime_wasi_c_abi_plan(runtime_fixture_root).linker), "-r"]
    assert cmd[2].startswith("@")
    response_text = Path(cmd[2].removeprefix("@")).read_text(encoding="utf-8")
    assert response_text.splitlines() == [
        "--export-if-defined=molt_reloc_required_export",
        "--export-if-defined=molt_reloc_other_export",
    ]
    assert cmd.count("--whole-archive") == cmd.count("--no-whole-archive") == 1
    no_whole_index = cmd.index("--no-whole-archive")
    c_abi = runtime_wasi_c_abi_plan(runtime_fixture_root)
    assert cmd[3 : no_whole_index + 3] == [
        "--whole-archive",
        str(staticlib),
        str(c_abi.path("long_double")),
        "--no-whole-archive",
        str(c_abi.path("libc")),
        str(c_abi.path("compiler_rt")),
    ]
    assert captured["kwargs"]["memory_guard_prefix"] == "MOLT_WASM_LINK"


@pytest.fixture
def validation_specs(
    runtime_fixture_root: RuntimeFixtureRoot,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
):
    """Real feature/flag plans and exact family receipts, no tool probes/builds."""
    root = tmp_path / "repo with spaces"
    root.mkdir()
    target = tmp_path / "target with spaces"
    state_root = tmp_path / "state with spaces"
    monkeypatch.setenv("CARGO_TARGET_DIR", str(target))
    # runtime_cargo_plan owns the fixture's provisioned SDK generation.
    # Explicit SDK selection belongs to the separate toolchain controls.
    monkeypatch.delenv("WASI_SDK_PATH", raising=False)
    monkeypatch.delenv("WASI_SDK_PREFIX", raising=False)
    monkeypatch.delenv("MOLT_WASI_SYSROOT", raising=False)
    monkeypatch.delenv("WASI_SYSROOT", raising=False)
    monkeypatch.setattr(
        RUNTIME_WASM_BUILD_SPEC,
        "resolve_runtime_cargo_plan",
        partial(runtime_cargo_plan, fixture_root=runtime_fixture_root),
    )
    monkeypatch.setattr(WASM_LINK_ARGS, "_build_state_root", lambda _root: state_root)
    monkeypatch.setattr(
        RUNTIME_WASM_BUILD_SPEC,
        "runtime_wasm_link_input_root",
        lambda _root: state_root / "wasm_link_args",
    )
    monkeypatch.setattr(
        RUNTIME_WASM_PAIR, "_build_state_root", lambda _root: state_root
    )
    monkeypatch.setattr(
        RUNTIME_WASM_BUILD, "_build_state_root", lambda _root: state_root
    )
    monkeypatch.setattr(
        RUNTIME_WASM_FAILURE, "_build_state_root", lambda _root: state_root
    )

    def specs(
        *,
        family_seed="family",
        compile_seed=None,
        required_exports=None,
        profile="dev-fast",
        resolved_modules=None,
    ):
        common = dict(
            cargo_profile=profile,
            simd_enabled=True,
            freestanding=False,
            stdlib_profile="full",
            resolved_modules=resolved_modules,
            required_link_features=frozenset(),
            required_exports=required_exports,
        )
        shared = RUNTIME_WASM_BUILD_SPEC._compute_runtime_wasm_build_spec(
            root,
            "molt_runtime.wasm",
            build_profile="release",
            reloc=False,
            **common,
        )
        reloc = RUNTIME_WASM_BUILD_SPEC._compute_runtime_wasm_build_spec(
            root,
            "molt_runtime_reloc.wasm",
            build_profile="release",
            reloc=True,
            **common,
        )
        shared, reloc = bind_runtime_wasm_specs(
            shared._replace(target_root=target),
            reloc._replace(target_root=target),
            root=root,
            family_seed=family_seed,
            compile_seed=compile_seed,
        )
        return root, target, state_root, shared, reloc

    return specs


def _combined_context(root, shared, reloc, state=None):
    return RUNTIME_WASM_PAIR._CombinedRuntimeWasmBuild(
        state or _RuntimeArtifactState(),
        shared,
        reloc,
        True,
        5.0,
        root,
        True,
        False,
    )


@pytest.mark.parametrize(
    "reloc,profile,preserve",
    [
        (True, "release-output", True),
        (False, "release-output", False),
        (False, "dev-fast", True),
    ],
)
def test_publication_finalizer_uses_target_and_resolved_profile_policy(
    validation_specs,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    reloc: bool,
    profile: str,
    preserve: bool,
) -> None:
    root, _target, _state, shared, reloc_spec = validation_specs(profile=profile)
    path = tmp_path / "runtime.wasm"
    path.write_bytes(_valid_wasm_bytes())
    seen = {}

    def transform(candidate, **kwargs):
        assert candidate == path
        seen.update(kwargs)
        return SimpleNamespace(
            input_bytes=8,
            output_bytes=8,
            scanned_bytes=8,
            written_bytes=0,
            max_buffer_bytes=8,
            changed=False,
        )

    monkeypatch.setattr(
        RUNTIME_WASM_BUILD, "transform_wasm_publication_file", transform
    )
    member = RUNTIME_WASM_BUILD._RuntimeWasmMemberFinalizer(
        path,
        reloc,
        True,
        5.0,
        root,
        frozenset({"PyLong_FromLong"}),
        reloc_spec if reloc else shared,
        cargo_environment=runtime_cargo_environment_inputs(),
    )
    assert member.finalize_publication()
    assert seen["final_artifact"] is not reloc
    assert seen["preserve_debug"] is preserve
    if reloc:
        assert seen["rename_map"] == {}
    else:
        # An app's required subset must not shape the shared runtime ABI.
        rename_map = seen["rename_map"]
        assert rename_map == wasm_split_runtime_export_rename_map(None)
        assert rename_map["PyLong_FromLong"] == "molt_PyLong_FromLong"
        assert rename_map["PyType_Ready"] == "molt_PyType_Ready"


def test_reloc_runtime_publication_preserves_linker_metadata_bytes(
    validation_specs, tmp_path: Path
) -> None:
    root, _target, _state, _shared, reloc = validation_specs(profile="release-output")
    sections = [
        (0, wasm_artifact._write_wasm_string(name) + b"payload")
        for name in ("name", ".debug_info", "linking", "reloc.CODE")
    ]
    data = wasm_artifact._build_wasm_sections(sections)
    path = tmp_path / "reloc.wasm"
    path.write_bytes(data)
    member = RUNTIME_WASM_BUILD._RuntimeWasmMemberFinalizer(
        path,
        True,
        True,
        5.0,
        root,
        None,
        reloc,
        cargo_environment=runtime_cargo_environment_inputs(),
    )
    assert member.finalize_publication()
    assert path.read_bytes() == data


@pytest.mark.parametrize(
    "mode",
    [
        "invalid-artifact",
        "structural-rejection",
        "cargo-failure",
        "missing-target",
        "timeout",
    ],
)
def test_combined_build_failure_has_no_publication_and_exact_signal(
    validation_specs,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    mode: str,
) -> None:
    root, target, _state, shared, reloc = validation_specs()
    state = _RuntimeArtifactState()
    calls = []
    monkeypatch.setattr(
        RUNTIME_WASM_PAIR,
        "_current_runtime_target_artifact",
        lambda *args, **kwargs: None,
    )
    if mode == "missing-target":
        assert shared.cargo_plan is not None
        shared.cargo_plan.rust_resources.files[0].identity.path.unlink()

    def build(*, cargo_plan, **kwargs):
        calls.append(cargo_plan.command)
        if mode == "missing-target":
            pytest.fail("missing target must not invoke Cargo")
        if mode == "timeout":
            raise subprocess.TimeoutExpired(
                cargo_plan.command,
                5.0,
                output=b"partial stdout",
                stderr=b"partial stderr",
            )
        runtime = target / "wasm32-wasip1" / shared.profile_dir / "molt_runtime.wasm"
        staticlib = runtime.with_name("libmolt_runtime.a")
        runtime.parent.mkdir(parents=True, exist_ok=True)
        runtime.write_bytes(
            _valid_wasm_bytes() if mode == "structural-rejection" else b"\x00" * 64
        )
        staticlib.write_bytes(b"!<arch>\n")
        stdout = json.dumps(
            {
                "reason": "compiler-artifact",
                "package_id": "path+file:///runtime/molt-runtime#0.0.1",
                "target": {"name": "molt_runtime"},
                "filenames": [str(runtime), str(staticlib)],
            }
        )
        return subprocess.CompletedProcess(
            cargo_plan.command,
            101 if mode == "cargo-failure" else 0,
            stdout,
            "error: wasi sysroot authority did not reach runtime build"
            if mode == "cargo-failure"
            else "",
        ), runtime

    monkeypatch.setattr(RUNTIME_WASM_PAIR, "_run_runtime_wasm_cargo_build", build)
    if mode == "structural-rejection":
        monkeypatch.setattr(
            RUNTIME_WASM_VALIDATION,
            "_validate_wasm_structural",
            lambda _path: "wasm-tools validate failed: type mismatch in function 7",
        )
    assert not RUNTIME_WASM_PAIR._prepopulate_combined_runtime_wasm_target(
        runtime_state=state,
        shared_spec=shared,
        reloc_spec=reloc,
        json_output=True,
        cargo_timeout=5.0,
        project_root=root,
        simd_enabled=True,
        freestanding=False,
    )
    assert len(calls) == (0 if mode == "missing-target" else 1)
    assert state.runtime_wasm_build_failure is not None
    failure = state.runtime_wasm_build_failure
    assert (
        failure.stage
        == {
            "missing-target": "combined-cargo-admission",
            "cargo-failure": "combined-cargo",
            "timeout": "combined-cargo",
            "invalid-artifact": "combined-cdylib-validation",
            "structural-rejection": "combined-cdylib-validation",
        }[mode]
    )
    assert failure.evidence_path is not None
    evidence = json.loads(failure.evidence_path.read_text(encoding="utf-8"))
    assert evidence["stage"] == failure.stage
    if mode == "invalid-artifact":
        assert "artifact is invalid" in failure.summary
    if mode == "structural-rejection":
        assert "type mismatch in function 7" in failure.summary
        assert "type mismatch in function 7" in evidence["summary"]
    if mode == "cargo-failure":
        assert "wasi sysroot authority" in evidence["stderr"]
        assert evidence["returncode"] == 101
        assert evidence["details"]["cargo_execution"]["attempts"]
    if mode == "timeout":
        assert evidence["timed_out"] is True
        assert evidence["stdout"] == "partial stdout"
        assert evidence["stderr"] == "partial stderr"
    assert not (root / "molt_runtime.wasm").exists()


@pytest.mark.parametrize("entrypoint", ["pair", "combined", "manual"])
def test_missing_validator_is_a_prerequisite_not_a_cache_miss(
    validation_specs, monkeypatch, capsys, entrypoint
):
    from molt.tool_releases import ToolReleaseError

    root, _target, _state_root, shared, reloc = validation_specs()
    state = _RuntimeArtifactState()
    reason = "wasm-tools is required from attested custody; provision wasm-tools"
    asked = []

    def unavailable(name):
        asked.append(name)
        raise ToolReleaseError(reason)

    def forbidden(*_args, **_kwargs):
        pytest.fail("validator refusal must precede cache, source planning and Cargo")

    monkeypatch.setattr(RUNTIME_WASM_VALIDATION, "require_pinned_tool", unavailable)
    for name in (
        "_prepare_runtime_wasm_pair_build",
        "_current_runtime_target_artifact",
        "_run_runtime_wasm_cargo_build",
        "select_installed_wasm_runtime",
    ):
        monkeypatch.setattr(RUNTIME_WASM_PAIR, name, forbidden)
    if entrypoint == "combined":
        assert (
            RUNTIME_WASM_PAIR._prepopulate_combined_runtime_wasm_target(
                runtime_state=state,
                shared_spec=shared,
                reloc_spec=reloc,
                json_output=True,
                cargo_timeout=5.0,
                project_root=root,
                simd_enabled=True,
                freestanding=False,
            )
            is None
        )
    elif entrypoint == "pair":
        assert not RUNTIME_WASM_PAIR._ensure_runtime_wasm_both(
            state,
            build_profile="release",
            json_output=True,
            cargo_profile="dev-fast",
            cargo_timeout=5.0,
            project_root=root,
            simd_enabled=True,
            freestanding=False,
        )
    else:
        assert (
            RUNTIME_BUILD._prebuild_runtime_wasm(
                project_root=root,
                kind="both",
                json_output=True,
                build_profile="dev",
                cargo_timeout=5.0,
            )
            == 1
        )
        payload = json.loads(capsys.readouterr().out)
        assert payload["failure"]["stage"] == "validator-readiness"
        assert payload["failure"]["summary"] == reason
    assert asked == ["wasm-tools"]
    if entrypoint != "manual":
        assert state.runtime_wasm_build_failure is not None
        assert state.runtime_wasm_build_failure.stage == "validator-readiness"
        assert state.runtime_wasm_build_failure.summary == reason


@pytest.mark.parametrize("entrypoint", ["pair", "combined"])
def test_validator_discovery_is_request_owned_and_execution_still_reattests(
    validation_specs, monkeypatch, entrypoint, admitted_validator_for_artifact_controls
):
    from molt.tool_releases import ToolReleaseError

    root, _target, _state_root, shared, reloc = validation_specs()
    state = _RuntimeArtifactState()
    discovery = admitted_validator_for_artifact_controls
    asked = []

    def require(name):
        asked.append(name)
        assert name == "wasm-tools"
        return discovery

    monkeypatch.setattr(RUNTIME_WASM_VALIDATION, "require_pinned_tool", require)
    assert (
        RUNTIME_WASM_VALIDATION._require_runtime_wasm_validator(
            state, project_root=root
        )
        is discovery
    )
    if entrypoint == "pair":
        monkeypatch.setattr(
            RUNTIME_WASM_PAIR,
            "_prepare_runtime_wasm_pair_build",
            lambda *_args, **_kwargs: None,
        )
        assert not RUNTIME_WASM_PAIR._ensure_runtime_wasm_both(
            state,
            build_profile="release",
            json_output=True,
            cargo_profile="dev-fast",
            cargo_timeout=5.0,
            project_root=root,
            simd_enabled=True,
            freestanding=False,
        )
    else:
        assert (
            RUNTIME_WASM_PAIR._prepopulate_combined_runtime_wasm_target(
                runtime_state=state,
                shared_spec=shared._replace(fingerprint=None),
                reloc_spec=reloc,
                json_output=True,
                cargo_timeout=5.0,
                project_root=root,
                simd_enabled=True,
                freestanding=False,
            )
            is None
        )
        assert state.runtime_wasm_build_failure.stage == "combined-build-spec"
    assert state.runtime_wasm_validator is discovery
    assert asked == ["wasm-tools"]

    def changed(*_args, **_kwargs):
        raise ToolReleaseError("validator changed after prerequisite discovery")

    monkeypatch.setattr(RUNTIME_WASM_VALIDATION, "run_pinned_tool", changed)
    assert "validator changed after prerequisite discovery" in (
        RUNTIME_WASM_VALIDATION._validate_wasm_structural(root / "actual.wasm")
    )
    assert (
        RUNTIME_WASM_VALIDATION._require_runtime_wasm_validator(
            _RuntimeArtifactState(), project_root=root
        )
        is discovery
    )
    assert asked == ["wasm-tools", "wasm-tools"]


@pytest.mark.parametrize("mismatch", ["feature-shape", "shared-import-abi"])
def test_target_pair_rejects_newer_but_semantically_incompatible_artifacts(
    validation_specs,
    monkeypatch: pytest.MonkeyPatch,
    mismatch: str,
) -> None:
    root, target, state_root, old_shared, old_reloc = validation_specs(
        family_seed="old"
    )
    if mismatch == "feature-shape":
        _, _, _, shared, reloc = validation_specs(family_seed="new")
    else:
        shared, reloc = old_shared, old_reloc
    runtime = target / "wasm32-wasip1" / shared.profile_dir / "molt_runtime.wasm"
    archive = runtime.with_name("libmolt_runtime.a")
    runtime.parent.mkdir(parents=True, exist_ok=True)
    runtime.write_bytes(_valid_wasm_bytes(b"owned-memory-not-shared-import-abi"))
    archive.write_bytes(b"!<arch>\n")
    for path, fingerprint in (
        (runtime, old_shared.cargo_output_fingerprint),
        (archive, old_reloc.cargo_output_fingerprint),
    ):
        receipt = ARTIFACT_STATE._runtime_target_fingerprint_path(
            state_root,
            path,
            cargo_profile=shared.cargo_profile,
            target_label="wasm32-wasip1",
        )
        RUNTIME_FINGERPRINTS._write_runtime_fingerprint(
            receipt,
            fingerprint,
            artifact=path,
            cargo_environment=runtime_cargo_environment_inputs(),
        )
    assert not _combined_context(root, shared, reloc).admitted_target_pair_inputs()


def test_full_profile_feature_receipt_matches_exact_combined_cargo_command(
    validation_specs,
) -> None:
    _root, _target, _state, shared, reloc = validation_specs(resolved_modules={"ssl"})
    assert shared.cargo_plan is reloc.cargo_plan
    command = shared.cargo_plan.command
    assert "--no-default-features" in command
    features = set(command[command.index("--features") + 1].split(","))
    assert features <= set(shared.fingerprint_features)
    assert "no-default-features" in shared.fingerprint_features
    assert {
        "stdlib_crypto",
        "stdlib_compression",
        "stdlib_logging_ext",
        "stdlib_micro",
    } <= features
    assert not {"molt_gpu_primitives", "sqlite"} & features
    assert "sqlite" not in shared.fingerprint_features
    selector = command.index("--crate-type")
    assert command[selector + 1] == "staticlib,cdylib"
    assert selector < command.index("--")


def test_shared_allowlist_is_response_content_not_compile_rustflags(
    validation_specs,
) -> None:
    _root, _target, state_root, shared, _reloc = validation_specs(
        required_exports={"add", "typing_get_origin"}
    )
    plan = shared.cargo_plan
    assert plan is not None
    assert not any(
        "--export-if-defined" in flag or "link-arg=@" in flag for flag in plan.rustflags
    )
    argument = next(value for value in plan.command if value.startswith("link-arg=@"))
    path = Path(argument.removeprefix("link-arg=@"))
    assert path.is_absolute() and " " in str(path)
    assert path.parent == state_root / "wasm_link_args"
    text = path.read_text(encoding="utf-8")
    for required in (
        "--import-memory",
        "--export-memory",
        "--import-table",
        "--growable-table",
        "--export-if-defined=molt_add",
        "--export-if-defined=molt_typing_get_origin",
    ):
        assert required in text
    assert "--export-dynamic" not in text
    assert argument not in plan.partition_command()[0]


@pytest.mark.parametrize("explicit", [None, "0", "1"])
def test_runtime_wasm_incremental_policy_survives_plan_resolution(
    validation_specs,
    runtime_fixture_root: RuntimeFixtureRoot,
    monkeypatch: pytest.MonkeyPatch,
    explicit: str | None,
) -> None:
    monkeypatch.delenv("RUSTC_WRAPPER", raising=False)
    monkeypatch.setenv("MOLT_RUST_COMPILER_CACHE", "off")
    if explicit is None:
        monkeypatch.delenv("CARGO_INCREMENTAL", raising=False)
    else:
        monkeypatch.setenv("CARGO_INCREMENTAL", explicit)
    _root, _target, _state, shared, reloc = validation_specs()
    # cc-rs reads WASI_SYSROOT and Molt build scripts read MOLT_WASI_SYSROOT;
    # both must name the one resolved sysroot.
    sysroot = str(runtime_wasi_c_abi_plan(runtime_fixture_root).sysroot)
    for spec in (shared, reloc):
        assert spec.cargo_plan.environment["CARGO_INCREMENTAL"] == (explicit or "0")
        assert spec.cargo_plan.environment["MOLT_WASI_SYSROOT"] == sysroot
        assert spec.cargo_plan.environment["WASI_SYSROOT"] == sysroot


def test_runtime_fingerprint_recomputes_when_rustflags_change() -> None:
    original = make_runtime_build_identity("shared")
    payload = original.to_dict()
    family = payload["payload"]["family"]
    family["compile"]["common_config"]["base_rustflags"] = ["-C", "panic=abort"]
    family["compile_digest"] = RUNTIME_SCHEMA._digest(family["compile"])
    changed = RUNTIME_SCHEMA.RuntimeBuildIdentity(
        RUNTIME_SCHEMA._digest(payload["payload"]),
        family["compile_digest"],
        RUNTIME_SCHEMA._digest(family),
        payload["payload"],
    )
    assert (
        RUNTIME_SCHEMA.runtime_build_fingerprint(original)["hash"]
        != RUNTIME_SCHEMA.runtime_build_fingerprint(changed)["hash"]
    )
