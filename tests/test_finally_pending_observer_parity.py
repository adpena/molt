from __future__ import annotations

from collections.abc import Mapping

from molt.process_environment import ProcessEnvironment, ProcessEnvironmentBuilder
from molt.python_interpreter import readonly_bytecode_arguments

import json
import os
import signal
import subprocess
import sys
from pathlib import Path

import pytest

from molt.dx import development_artifact_env
from molt.target_python import TargetPythonVersion
from molt.verified_subset import require_verified_subset_target
from tests.native_process_guard import run_native_test_process
from tests.wasm_linked_runner import (
    build_wasm_linked,
    require_wasm_toolchain,
    run_wasm_linked,
)
from tools.compat.comparison import Outputs, compare_outputs


ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "tests" / "fixtures" / "pending_call_probe"
PROGRAM = FIXTURE / "finally_pending_observer.py"
SUBCLASS_FIXTURE = ROOT / "tests" / "fixtures" / "attribute_mutation_probe"
SUBCLASS_PROGRAM = SUBCLASS_FIXTURE / "native_subclass.py"


def _cpython_oracle_env(env: Mapping[str, str]) -> dict[str, str]:
    # -I isolates Python imports, not setuptools/sysconfig or C compiler input.
    # Use this interpreter's native build configuration, never an inherited
    # Molt/WASM cross-build override. Preserve PATH and all guard/custody limits;
    # MSVC discovery owns constructing its own INCLUDE/LIB environment.
    build_overrides = {
        "CC",
        "CXX",
        "CPP",
        "CFLAGS",
        "CPPFLAGS",
        "CXXFLAGS",
        "LDFLAGS",
        "LDSHARED",
        "LDCXXSHARED",
        "BLDSHARED",
        "AR",
        "ARFLAGS",
        "RANLIB",
        "CPATH",
        "C_INCLUDE_PATH",
        "CPLUS_INCLUDE_PATH",
        "OBJC_INCLUDE_PATH",
        "INCLUDE",
        "LIB",
        "LIBPATH",
        "DISTUTILS_USE_SDK",
        "MSSDK",
        "SDKROOT",
        "ARCHFLAGS",
        "MACOSX_DEPLOYMENT_TARGET",
        "_PYTHON_SYSCONFIGDATA_NAME",
        "_PYTHON_SYSCONFIGDATA_PATH",
        "_PYTHON_HOST_PLATFORM",
        "_PYTHON_PROJECT_BASE",
        "PYTHONPATH",
        "PYTHONHOME",
        "PYTHONUSERBASE",
        "PYTHONSTARTUP",
    }
    return {
        key: value for key, value in env.items() if key.upper() not in build_overrides
    }


def _run_cpython_oracle(
    artifact_root: Path,
    env: Mapping[str, str],
    program: Path = PROGRAM,
    fixture: Path = FIXTURE,
) -> Outputs:
    oracle_root = artifact_root / "cpython"
    oracle_env = _cpython_oracle_env(env)
    build = run_native_test_process(
        [
            sys.executable,
            *readonly_bytecode_arguments(Path(sys.prefix)),
            "-I",
            str(FIXTURE / "build_cpython.py"),
            str(oracle_root),
            "--fixture",
            str(fixture),
        ],
        cwd=ROOT,
        env=oracle_env,
        timeout=900,
    )
    assert build.returncode == 0, build.stderr
    # Isolated CPython loads only the extension just built against its own
    # headers. Neither Molt's stdlib nor a globally installed probe is an oracle.
    oracle = run_native_test_process(
        [
            sys.executable,
            *readonly_bytecode_arguments(Path(sys.prefix)),
            "-I",
            "-c",
            "import runpy, sys; sys.path.insert(0, sys.argv[1]); "
            "runpy.run_path(sys.argv[2], run_name='__main__')",
            str(oracle_root / "lib"),
            str(program),
        ],
        cwd=ROOT,
        env=oracle_env,
        timeout=60,
    )
    assert oracle.returncode == 0, oracle.stderr
    return Outputs(oracle.stdout, oracle.stderr, oracle.returncode)


def _test_env(
    artifact_root: Path, package: str = "pending_call_probe"
) -> ProcessEnvironment:
    base = dict(os.environ)
    # Preserve the caller's admitted compiler/runtime and proof-custody roots.
    # Only module discovery points at this test's extension directory; the DX
    # owner already resolves generated session IDs and defaults when absent.
    env = ProcessEnvironmentBuilder(
        development_artifact_env(
            ROOT,
            base,
            session_prefix="finally-pending-observer",
            create_dirs=True,
        )
    )
    env["PYTHONPATH"] = str(ROOT / "src")
    env["MOLT_MODULE_ROOTS"] = str(artifact_root)
    env["MOLT_EXTERNAL_STATIC_PACKAGES"] = package
    env["MOLT_HERMETIC_MODULE_ROOTS"] = "1"
    env.setdefault("MOLT_BACKEND_DAEMON", "0")
    env.setdefault("MOLT_CARGO_TIMEOUT", "900")
    return ProcessEnvironment(env)


def _run_extension_build(
    fixture: Path,
    artifact_root: Path,
    env: Mapping[str, str],
    *export_args: str,
    target: str,
    target_python: TargetPythonVersion,
) -> None:
    build = run_native_test_process(
        [
            sys.executable,
            "-m",
            "molt.cli",
            "extension",
            "build",
            "--project",
            str(fixture),
            "--out-dir",
            str(artifact_root),
            "--target",
            target,
            "--python-version",
            target_python.short,
            "--deterministic",
            *export_args,
        ],
        cwd=ROOT,
        env=env,
        timeout=900,
    )
    assert build.returncode == 0, build.stderr


def _build_extension(
    artifact_root: Path,
    env: Mapping[str, str],
    *,
    target: str,
    target_python: TargetPythonVersion,
) -> None:
    names = ["arm_runtime_error"]
    if target == "native":
        names.extend(
            [
                "arm_thread_callback",
                "balanced_thread_custody",
                "clear_saved",
                "error_with_result",
                "missing_thread_restore",
                "retain_and_call",
                "saved",
                "thread_callback_count",
            ]
        )
    export_args = [
        arg
        for name in names
        for arg in ("--python-export", f"pending_call_probe._native.{name}")
    ]
    _run_extension_build(
        FIXTURE,
        artifact_root,
        env,
        *export_args,
        target=target,
        target_python=target_python,
    )

    suffix = ".molt.wasm" if target == "wasm" else ".molt.a"
    artifact = artifact_root / "pending_call_probe" / f"_native{suffix}"
    assert artifact.is_file(), f"extension artifact missing: {artifact}"
    manifest_path = artifact.with_name(f"{artifact.name}.extension_manifest.json")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    assert manifest["extension"] == artifact.name
    assert manifest["abi_tier"] == "cpython-abi"
    assert manifest["runtime_linkage"] == "static_link"
    assert manifest["capabilities"] == []
    assert manifest["effects"] == ["write"]
    assert manifest["determinism"] == "deterministic"
    assert manifest["python_exports"] == [
        f"pending_call_probe._native.{name}" for name in names
    ]
    assert manifest["callable_exports"] == [
        {
            "module": "pending_call_probe._native",
            "name": name,
            "binding": "module_attr",
            "abi": "molt.object_callargs_v1",
            "effects": ["write"],
            "deterministic": True,
        }
        for name in names
    ]


def _run_native_program(
    artifact_root: Path,
    env: Mapping[str, str],
    target_python: TargetPythonVersion,
    program: Path = PROGRAM,
    *,
    check_invalid_custody: bool = False,
) -> subprocess.CompletedProcess[str]:
    native_path = artifact_root / ("observer.exe" if os.name == "nt" else "observer")
    native_build = run_native_test_process(
        [
            sys.executable,
            "-m",
            "molt.cli",
            "build",
            "--build-profile",
            "dev",
            "--python-version",
            target_python.short,
            "--output",
            str(native_path),
            str(program),
        ],
        cwd=ROOT,
        env=env,
        timeout=900,
    )
    assert native_build.returncode == 0, native_build.stderr
    native = run_native_test_process([str(native_path)], cwd=ROOT, env=env, timeout=60)
    assert native.returncode == 0, native.stderr
    if check_invalid_custody:
        invalid = run_native_test_process(
            [str(native_path), "--invalid-custody"], cwd=ROOT, env=env, timeout=60
        )
        returncode = (
            invalid.returncode & 0xFFFFFFFF if os.name == "nt" else invalid.returncode
        )
        expected = 0xC0000409 if os.name == "nt" else -signal.SIGABRT
        assert returncode == expected, invalid.stderr
        assert "fixed native call returned without restore" in invalid.stderr
        assert (
            "foreign callback returned with invalid execution custody" in invalid.stderr
        )
        assert (
            "invalid fixed native return escaped custody validation"
            not in invalid.stderr
        )
    return native


def _run_wasm_program(
    tmp_path: Path, target_python: TargetPythonVersion
) -> subprocess.CompletedProcess[str]:
    wasm_path = build_wasm_linked(
        ROOT,
        PROGRAM,
        tmp_path / "wasm",
        extra_args=["--python-version", target_python.short],
    )
    wasm = run_wasm_linked(ROOT, wasm_path)
    assert wasm.returncode == 0, wasm.stderr
    return wasm


# Each target is an independent proof against the same oracle, and each builds
# its own program-specific runtime. The proof plan runs each case in its own
# row, so one target's cold build never spends the other target's budget.
@pytest.mark.slow
@pytest.mark.parametrize("target", ["native", "wasm"])
def test_finally_pending_observer_parity(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    target: str,
) -> None:
    if sys.implementation.name != "cpython":
        pytest.skip("the pending-call oracle requires CPython")
    target_python = require_verified_subset_target(
        TargetPythonVersion(*sys.version_info[:3])
    )
    if target == "wasm":
        require_wasm_toolchain()

    artifact_root = tmp_path / "observer"
    artifact_root.mkdir(parents=True, exist_ok=True)
    env = _test_env(artifact_root)
    oracle = _run_cpython_oracle(artifact_root, env)
    for key, value in env.items():
        monkeypatch.setenv(key, value)

    _build_extension(artifact_root, env, target=target, target_python=target_python)
    result = (
        _run_native_program(artifact_root, env, target_python)
        if target == "native"
        else _run_wasm_program(tmp_path, target_python)
    )

    actual = Outputs(result.stdout, result.stderr, result.returncode)
    verdict = compare_outputs(oracle, actual, stderr_mode="exception")
    assert verdict.equal, (
        f"{target} vs CPython {target_python.short}: {verdict.detail}\n"
        f"oracle={oracle!r}\nactual={actual!r}"
    )
    if target == "native":
        # WASM's admitted runtime has no native thread spawning. Exercise the
        # real foreign C thread on native, using the same source-built extension
        # and each interpreter's own call-return poll as the independent oracle.
        program = FIXTURE / "thread_pending_call.py"
        thread_oracle = _run_cpython_oracle(artifact_root, env, program)
        thread_result = _run_native_program(
            artifact_root, env, target_python, program, check_invalid_custody=True
        )
        actual_thread = Outputs(
            thread_result.stdout, thread_result.stderr, thread_result.returncode
        )
        thread_verdict = compare_outputs(
            thread_oracle, actual_thread, stderr_mode="exception"
        )
        assert thread_verdict.equal, f"foreign thread: {thread_verdict.detail}"


# A Python class over a C type (HF-1457) needs a source-built extension on both
# sides, so it shares this file's oracle and build path.
@pytest.mark.slow
def test_subclass_of_c_type_parity(tmp_path: Path) -> None:
    if sys.implementation.name != "cpython":
        pytest.skip("the C type oracle requires CPython")
    target_python = require_verified_subset_target(
        TargetPythonVersion(*sys.version_info[:3])
    )
    artifact_root = tmp_path / "subclass"
    artifact_root.mkdir()
    env = _test_env(artifact_root, SUBCLASS_FIXTURE.name)
    oracle = _run_cpython_oracle(artifact_root, env, SUBCLASS_PROGRAM, SUBCLASS_FIXTURE)
    _run_extension_build(
        SUBCLASS_FIXTURE,
        artifact_root,
        env,
        target="native",
        target_python=target_python,
    )
    result = _run_native_program(artifact_root, env, target_python, SUBCLASS_PROGRAM)
    actual = Outputs(result.stdout, result.stderr, result.returncode)
    verdict = compare_outputs(oracle, actual, stderr_mode="exception")
    assert verdict.equal, (
        f"native vs CPython {target_python.short}: {verdict.detail}\n"
        f"oracle={oracle!r}\nactual={actual!r}"
    )
