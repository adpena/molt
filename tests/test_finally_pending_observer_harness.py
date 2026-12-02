"""Fast contract tests; all compiler and runtime execution is substituted."""

from __future__ import annotations

import importlib.util
import os
import signal
import subprocess
import tomllib
from pathlib import Path
from types import ModuleType, SimpleNamespace

import pytest

from molt.target_python_policy import SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS
from molt.target_python import (
    TargetPythonVersion,
)
from tests import test_finally_pending_observer_parity as parity
from tools.compat.comparison import Outputs
import shutil
from tests.process_guard_common import install_module_view


def _version(short: str) -> TargetPythonVersion:
    major, minor = map(int, short.split("."))
    return TargetPythonVersion(major, minor, 0)


def test_extension_discovery_preserves_admitted_build_and_proof_roots(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    custody = tmp_path / "custody"
    extension_root = tmp_path / "isolated-extension"
    selected = {
        "MOLT_EXT_ROOT": str(custody),
        "MOLT_SESSION_ID": "explicit-ci-session",
        "CARGO_TARGET_DIR": str(custody / "target"),
        "MOLT_BUILD_STATE_DIR": str(custody / "build-state"),
        "MOLT_GUARD_PROFILE_LOG": str(custody / "commands.jsonl"),
    }
    for key, value in selected.items():
        monkeypatch.setenv(key, value)
    monkeypatch.delenv("MOLT_SESSION_ID_GENERATED", raising=False)

    observed = parity._test_env(extension_root)

    assert {key: observed[key] for key in selected} == selected
    assert observed["MOLT_MODULE_ROOTS"] == str(extension_root)
    assert observed["MOLT_EXTERNAL_STATIC_PACKAGES"] == "pending_call_probe"
    assert observed["MOLT_HERMETIC_MODULE_ROOTS"] == "1"
    assert observed["MOLT_EXT_ROOT"] != observed["MOLT_MODULE_ROOTS"]


def test_oracle_isolates_native_compiler_inputs_without_losing_guard_custody(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    env = {
        "PATH": "native-tools",
        "MOLT_MEMORY_LIMIT_GB": "2",
        "MOLT_SESSION_ID": "owned-oracle",
        "PYTHONPATH": "molt-stdlib",
        "CC": "wasm-cc",
        "CFLAGS": "-Imolt/include",
        "CPATH": "molt/include",
        "Include": "molt/include",
        "MSSdk": "1",
        "_PYTHON_SYSCONFIGDATA_NAME": "cross-config",
    }
    calls: list[list[str]] = []

    def run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        calls.append(argv)
        assert kwargs["env"] == {
            "PATH": "native-tools",
            "MOLT_MEMORY_LIMIT_GB": "2",
            "MOLT_SESSION_ID": "owned-oracle",
        }
        assert argv[:5] == [
            parity.sys.executable,
            "-B",
            "-X",
            f"pycache_prefix={Path(parity.sys.prefix) / 'bytecode'}",
            "-I",
        ]
        return subprocess.CompletedProcess(argv, 0, "oracle-output\n", "")

    monkeypatch.setattr(parity, "run_native_test_process", run)
    result = parity._run_cpython_oracle(tmp_path, env)
    assert result == Outputs("oracle-output\n", "", 0)
    assert calls[0][5] == str(parity.FIXTURE / "build_cpython.py")
    assert calls[1][-2:] == [str(tmp_path / "cpython" / "lib"), str(parity.PROGRAM)]
    assert env["CC"] == "wasm-cc", "oracle isolation must not mutate Molt's environment"


@pytest.mark.parametrize("stage", ["build", "run"])
def test_oracle_failure_stops_before_accepting_outputs(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, stage: str
) -> None:
    calls = 0

    def run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        nonlocal calls
        calls += 1
        failed = calls == (1 if stage == "build" else 2)
        return subprocess.CompletedProcess(
            argv, 7 if failed else 0, "", "oracle failed"
        )

    monkeypatch.setattr(parity, "run_native_test_process", run)
    with pytest.raises(AssertionError, match="oracle failed"):
        parity._run_cpython_oracle(tmp_path, {})
    assert calls == (1 if stage == "build" else 2)


@pytest.mark.parametrize("short", SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS)
@pytest.mark.parametrize("target", ["native", "wasm"])
def test_extension_command_forwards_exact_oracle_version(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, short: str, target: str
) -> None:
    class Submitted(RuntimeError):
        pass

    def run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        assert argv[argv.index("--target") + 1] == target
        assert argv[argv.index("--python-version") + 1] == short
        raise Submitted

    monkeypatch.setattr(parity, "run_native_test_process", run)
    with pytest.raises(Submitted):
        parity._build_extension(
            tmp_path, {}, target=target, target_python=_version(short)
        )


@pytest.mark.parametrize("backend", ["native", "wasm"])
def test_unverified_interpreter_is_rejected_before_toolchain_or_build(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, backend: str
) -> None:
    def reject(target: TargetPythonVersion) -> TargetPythonVersion:
        assert target.feature_version == parity.sys.version_info[:2]
        raise ValueError("unverified interpreter tuple")

    def unexpected() -> None:
        pytest.fail("toolchain setup must not run for a rejected interpreter")

    monkeypatch.setattr(parity, "require_verified_subset_target", reject)
    monkeypatch.setattr(parity, "require_wasm_toolchain", unexpected)
    with pytest.raises(ValueError, match="unverified interpreter tuple"):
        parity.test_finally_pending_observer_parity(tmp_path, monkeypatch, backend)


@pytest.mark.parametrize("short", SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS)
@pytest.mark.parametrize("backend", ["native", "wasm"])
@pytest.mark.parametrize("diverges", [False, True])
def test_parity_forwards_version_and_rejects_backend_divergence(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    short: str,
    backend: str,
    diverges: bool,
) -> None:
    target = _version(short)
    extension_targets: list[tuple[str, TargetPythonVersion]] = []
    wasm_toolchain_checks: list[None] = []
    invalid_custody_runs: list[list[str]] = []
    actual = "wrong\n" if diverges else "oracle\n"
    monkeypatch.setattr(parity, "require_verified_subset_target", lambda _: target)
    monkeypatch.setattr(
        parity, "require_wasm_toolchain", lambda: wasm_toolchain_checks.append(None)
    )
    monkeypatch.setattr(
        parity,
        "development_artifact_env",
        lambda *args: {"MOLT_EXT_ROOT": str(tmp_path)},
    )
    monkeypatch.setattr(parity, "_test_env", lambda _: {})
    monkeypatch.setattr(
        parity, "_run_cpython_oracle", lambda *args: Outputs("oracle\n", "", 0)
    )

    def extension(
        root: Path,
        env: dict[str, str],
        *,
        target: str,
        target_python: TargetPythonVersion,
    ) -> None:
        extension_targets.append((target, target_python))

    def run(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        assert backend == "native", "the WASM case must not build a native program"
        if "--output" in argv:
            assert argv[argv.index("--python-version") + 1] == short
            return subprocess.CompletedProcess(argv, 0, "build log", "compiler log")
        if argv[-1] == "--invalid-custody":
            invalid_custody_runs.append(argv)
            return subprocess.CompletedProcess(
                argv,
                0xC0000409 if os.name == "nt" else -signal.SIGABRT,
                "",
                "fixed native call returned without restore\n"
                "foreign callback returned with invalid execution custody\n",
            )
        assert len(argv) == 1, "native comparison must execute the artifact"
        return subprocess.CompletedProcess(argv, 0, actual, "")

    def wasm_build(
        root: Path, program: Path, output: Path, *, extra_args: list[str]
    ) -> Path:
        assert backend == "wasm", "the native case must not build a WASM program"
        assert program == parity.PROGRAM
        assert extra_args == ["--python-version", short]
        return output / "observer.wasm"

    monkeypatch.setattr(parity, "_build_extension", extension)
    monkeypatch.setattr(parity, "run_native_test_process", run)
    monkeypatch.setattr(parity, "build_wasm_linked", wasm_build)
    monkeypatch.setattr(
        parity,
        "run_wasm_linked",
        lambda *args: subprocess.CompletedProcess([], 0, actual, ""),
    )
    if diverges:
        with pytest.raises(
            AssertionError, match=f"{backend} vs CPython {short}: stdout mismatch"
        ):
            parity.test_finally_pending_observer_parity(tmp_path, monkeypatch, backend)
    else:
        parity.test_finally_pending_observer_parity(tmp_path, monkeypatch, backend)
    # Each case builds only its own target's extension, and only the WASM
    # case requires the WASM toolchain.
    assert extension_targets == [(backend, target)]
    assert len(wasm_toolchain_checks) == (1 if backend == "wasm" else 0)
    assert len(invalid_custody_runs) == (
        1 if backend == "native" and not diverges else 0
    )


def _builder() -> ModuleType:
    spec = importlib.util.spec_from_file_location(
        "pending_call_probe_builder", parity.FIXTURE / "build_cpython.py"
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_cpython_builder_projects_existing_extension_manifest(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    builder = _builder()
    with (parity.FIXTURE / "pyproject.toml").open("rb") as source:
        manifest = tomllib.load(source)
    declaration = manifest["tool"]["molt"]["extension"]
    commands: list[str] = []
    copied: list[tuple[Path, Path]] = []

    def extension(name: str, *, sources: list[str]) -> SimpleNamespace:
        assert name == declaration["module"]
        assert sources == [
            str(parity.FIXTURE / item) for item in declaration["sources"]
        ]
        return SimpleNamespace(name=name, sources=sources)

    def distribution(attrs: dict[str, object]) -> dict[str, object]:
        assert attrs["name"] == manifest["project"]["name"]
        assert attrs["version"] == manifest["project"]["version"]
        assert set(attrs) == {"name", "version", "ext_modules"}
        return attrs

    class Build:
        def __init__(self, dist: dict[str, object]) -> None:
            self.build_lib = ""
            self.build_temp = ""

        def ensure_finalized(self) -> None:
            commands.append("finalized")

        def run(self) -> None:
            assert self.build_lib == str(tmp_path / "lib")
            assert self.build_temp == str(tmp_path / "temp")
            commands.append("run")

    monkeypatch.setattr(builder, "Extension", extension)
    monkeypatch.setattr(builder, "Distribution", distribution)
    monkeypatch.setattr(builder, "build_ext", Build)
    install_module_view(
        monkeypatch,
        "shutil",
        shutil,
        builder,
        copyfile=lambda src, dst: copied.append((src, dst)),
    )
    builder.build(parity.FIXTURE, tmp_path)
    assert commands == ["finalized", "run"]
    package = Path(*declaration["module"].split(".")[:-1])
    assert copied == [
        (
            parity.FIXTURE / package / "__init__.py",
            tmp_path / "lib" / package / "__init__.py",
        )
    ]
