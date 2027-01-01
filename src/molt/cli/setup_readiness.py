from __future__ import annotations

from dataclasses import dataclass

import os
import platform
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path
from typing import TYPE_CHECKING, Any, Literal, Mapping, Sequence

from molt.source_root import compiler_source_root
from molt.host_python import FRONTEND_PYTHON_REQUIREMENT, frontend_python_supported
from molt.tool_releases import ToolReleaseError, require_pinned_tool
from molt.dx import DX_ENV_KEYS, DxProject, configured_artifact_root
from molt.cli import wasm_toolchain
from molt.cli.backend_daemon_config import _backend_daemon_enabled
from molt.default_paths import _default_molt_cache
from molt.cli.installation_diagnostics import installation_checks
from molt.cli.wasm_link_cache import _default_wasm_link_cache
from molt.cli.output import emit_json as _emit_json
from molt.cli.output import json_payload as _json_payload
from molt.cli.project_roots import (
    _is_path_within,
    _require_molt_root,
)
from molt.cli.runtime_paths import _runtime_lib_path
from molt.cli.installed_runtime import installed_runtime_profile_readiness
from molt.compiler_distribution import installed_compiler
from molt.llvm_toolchain import (
    LlvmBackendPin,
    LlvmToolchainConfigError,
    default_llvm_release,
    llvm_debian_dev_packages,
    llvm_bootstrap_command,
    llvm_sys_prefix_env_var,
    required_llvm_backend_pin,
    verify_available_llvm_toolchain,
)
from molt.process_guard import run_completed_command as _run_completed_command
from molt.process_guard import FRESH_EXECUTABLE_TIMEOUT_S
from molt.process_environment import ProcessEnvironment

if TYPE_CHECKING:
    from tools.proof_plan import AdmittedToolchains, ToolchainPolicy


@dataclass(frozen=True)
class _ToolchainReport:
    checks: list[dict[str, Any]]
    warnings: list[str]
    errors: list[str]
    environment: dict[str, str]
    actions: list[dict[str, str]]
    backends: dict[str, bool]
    profiles: dict[str, bool]


def _required_llvm_backend_pin(root: Path) -> LlvmBackendPin | None:
    try:
        return required_llvm_backend_pin(root)
    except LlvmToolchainConfigError:
        return None


def _required_llvm_backend_major(root: Path) -> int | None:
    pin = _required_llvm_backend_pin(root)
    return None if pin is None else pin.major


def _llvm_sys_prefix_env_var(major: int) -> str:
    return llvm_sys_prefix_env_var(major)


def _default_llvm_release_for_major(major: int) -> str:
    return default_llvm_release(major)


def _detect_llvm_backend_toolchain(root: Path) -> tuple[int | None, str | None]:
    pin = _required_llvm_backend_pin(root)
    if pin is None:
        return None, None
    try:
        verification = verify_available_llvm_toolchain(root)
    except LlvmToolchainConfigError:
        verification = None
    return pin.major, (None if verification is None else str(verification.llvm_config))


def _clang_llvm_version_detail(major: int) -> str | None:
    clang = shutil.which("clang") or shutil.which("clang.exe")
    if not clang:
        return None
    try:
        result = _run_completed_command(
            [clang, "--version"],
            env=None,
            cwd=None,
            capture_output=True,
            memory_guard_prefix="MOLT_BUILD",
            timeout=5,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if result.returncode != 0:
        return None
    first_line = (result.stdout or result.stderr).splitlines()[0:1]
    version_text = first_line[0] if first_line else ""
    match = re.search(r"\b(?:clang|LLVM)\s+version\s+(\d+)(?:\.|$)", version_text)
    if match is None or int(match.group(1)) != major:
        return None
    return (
        f"LLVM {major} clang is present at {clang}, but matching llvm-config was "
        "not found; llvm-sys requires llvm-config, and the Windows LLVM installer "
        "often omits it"
    )


def _llvm_backend_advice_for_pin(pin: LlvmBackendPin) -> list[str]:
    if platform.system() == "Windows":
        return [
            llvm_bootstrap_command(pin),
            f"Set {pin.env_var}=<canonical LLVM prefix containing the complete attested SDK>",
            (
                "Do not use winget/Chocolatey LLVM for the LLVM backend unless "
                "that install includes the complete llvm-config/LLD/MLIR/Polly/TableGen surface"
            ),
        ]
    return _llvm_backend_advice(
        pin.major,
        env_var=pin.env_var,
        release=pin.default_release,
    )


def _llvm_backend_advice(
    major: int,
    *,
    env_var: str | None = None,
    release: str | None = None,
) -> list[str]:
    system = platform.system()
    env_var = env_var or _llvm_sys_prefix_env_var(major)
    if system == "Darwin":
        return [
            f"brew install llvm@{major} lld@{major}",
            f"export PATH=/opt/homebrew/opt/llvm@{major}/bin:$PATH",
            f"export {env_var}=/opt/homebrew/opt/llvm@{major}",
        ]
    if system == "Windows":
        release = release or _default_llvm_release_for_major(major)
        return [
            f"python -m tools.bootstrap_llvm --version {release}",
            f"Set {env_var}=<LLVM prefix containing bin\\llvm-config.exe>",
            (
                "Do not use winget/Chocolatey LLVM for the LLVM backend unless "
                "that install includes the complete LLVM/LLD/MLIR/Polly SDK"
            ),
        ]
    return [
        "Install the complete SDK: "
        + " ".join(
            llvm_debian_dev_packages(
                compiler_source_root(),
                major,
            )
        ),
        f"export {env_var}=<root containing bin/llvm-config-{major}>",
        f"export LLVM_CONFIG_PATH=<matching llvm-config-{major} executable>",
    ]


def _cmake_setup_advice(system: str) -> list[str]:
    if system == "Darwin":
        return ["brew install cmake"]
    if system == "Windows":
        return ["winget install Kitware.CMake", "or: choco install cmake -y"]
    return ["sudo apt-get install -y cmake"]


def _ninja_setup_advice(system: str) -> list[str]:
    if system == "Darwin":
        return ["brew install ninja"]
    if system == "Windows":
        return ["winget install Ninja-build.Ninja", "or: choco install ninja -y"]
    return ["sudo apt-get install -y ninja-build"]


def _wasm_tools_setup_advice(system: str) -> list[str]:
    del system
    return [
        shlex.join(
            [
                sys.executable,
                "-m",
                "molt.tool_releases",
                "provision",
                "wasm-tools",
                "--repo-root",
                str(compiler_source_root()),
            ]
        )
    ]


def _wasm_pack_setup_advice(system: str) -> list[str]:
    del system
    return ["cargo install wasm-pack --locked"]


def _wasmtime_setup_advice(system: str) -> list[str]:
    if system == "Darwin":
        return ["brew install wasmtime"]
    if system == "Windows":
        return [
            "winget install BytecodeAlliance.Wasmtime",
            "or: cargo install wasmtime-cli --locked",
        ]
    return ["curl https://wasmtime.dev/install.sh -sSf | bash"]


def _windows_vsdevcmd_path() -> Path | None:
    if platform.system() != "Windows":
        return None
    from molt.platform_toolchain import visual_studio_installation

    try:
        install = visual_studio_installation(
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", os.environ
        )
    except (OSError, ValueError, subprocess.SubprocessError):
        return None
    if install is None:
        return None
    candidate = install / "Common7/Tools/VsDevCmd.bat"
    return candidate if candidate.is_file() else None


def _windows_msvc_env_advice() -> list[str]:
    vsdevcmd = _windows_vsdevcmd_path()
    if vsdevcmd is None:
        return [
            "winget install Microsoft.VisualStudio.2022.BuildTools",
            "Include the x64 C++ build tools workload",
        ]
    return [
        f'Run from an x64 VS developer shell: "{vsdevcmd}" -arch=x64 -host_arch=x64',
        "or let tools/bootstrap_llvm.py activate VsDevCmd.bat for the LLVM source build",
    ]


def _python_setup_advice() -> list[str]:
    # uv selects the managed CPython; a python3 found on PATH is never the host
    # (HF-755: on macOS that is the Xcode system interpreter).
    return ["uv python install 3.12", "uv run molt ..."]


def _uv_setup_advice(system: str) -> list[str]:
    if system == "Darwin":
        return ["brew install uv"]
    if system == "Windows":
        return ["winget install Astral.Uv", "or: scoop install uv"]
    return ["curl -LsSf https://astral.sh/uv/install.sh | sh"]


def _rustup_setup_advice(system: str) -> list[str]:
    if system == "Windows":
        return ["winget install Rustlang.Rustup", "Reopen your terminal"]
    return ["curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"]


def _cargo_setup_advice(system: str) -> list[str]:
    return _rustup_setup_advice(system) + ["source $HOME/.cargo/env (Unix)"]


def _clang_setup_advice(system: str) -> list[str]:
    if system == "Darwin":
        return ["xcode-select --install"]
    if system == "Windows":
        return ["winget install LLVM.LLVM", "set CC=clang"]
    return ["sudo apt-get update", "sudo apt-get install -y clang lld"]


def _resolved_env_dir_from_root(root: Path, var: str) -> Path | None:
    raw = os.environ.get(var, "").strip()
    if not raw:
        return None
    path = Path(raw).expanduser()
    if not path.is_absolute():
        path = (root / path).absolute()
    return path


def _canonical_env_defaults(root: Path) -> dict[str, str]:
    env = DxProject(root).dx_env(os.environ, create_dirs=False)
    return {key: env[key] for key in DX_ENV_KEYS if key in env}


def _collect_setup_actions(checks: Sequence[Mapping[str, Any]]) -> list[dict[str, str]]:
    actions: list[dict[str, str]] = []
    seen: set[tuple[str, str]] = set()
    for check in checks:
        name = str(check.get("name", "unknown"))
        level = str(check.get("level", "error"))
        for advice in check.get("advice", []):
            action = str(advice)
            key = (name, action)
            if key in seen:
                continue
            seen.add(key)
            actions.append({"check": name, "level": level, "command": action})
    return actions


def proof_toolchain_policies(
    root: Path, names: tuple[str, ...] | None = None
) -> tuple[ToolchainPolicy, ...]:
    from tools.proof_plan import load_toolchain_policies

    with (root / "tools" / "proof_plan.toml").open("rb") as manifest:
        return load_toolchain_policies(tomllib.load(manifest), root=root, names=names)


def probe_proof_toolchains(
    root: Path,
    policies: tuple[ToolchainPolicy, ...],
    names: tuple[str, ...],
    environment: Mapping[str, str],
) -> AdmittedToolchains:
    """Use the proof selectors and fingerprints without provisioning providers."""
    from tools.proof_plan import (
        AdmittedToolchains,
        _not_provisioned,
        project_toolchains,
        toolchain_closure,
        toolchain_fingerprints,
    )

    names = toolchain_closure(policies, names)
    projection = project_toolchains(policies, names, environ=environment, root=root)
    if projection.missing:
        raise ValueError(_not_provisioned(projection.missing))
    fingerprints = toolchain_fingerprints(
        policies,
        names,
        python_executable=Path(sys.executable),
        environment={**environment, **projection.delta},
    )
    return AdmittedToolchains(fingerprints=fingerprints, environment=projection.delta)


def _build_toolchain_report(root: Path) -> _ToolchainReport:
    checks = installation_checks(root)
    warnings = [
        f"{check['name']}: {check['detail']}. See advice."
        for check in checks
        if not check["ok"]
    ]
    errors: list[str] = []
    system = platform.system()
    try:
        installed = installed_compiler(root)
        installed_damage: str | None = None
    except (OSError, ValueError) as exc:
        installed, installed_damage = None, str(exc)
    # Rust/Cargo readiness is explicit source development. An installed (or
    # damaged installed) distribution never requires, probes or installs Rust.
    source_checkout = installed is None and installed_damage is None

    def record(
        name: str,
        ok: bool,
        detail: str,
        *,
        level: Literal["warning", "error"] = "error",
        advice: list[str] | None = None,
    ) -> None:
        entry: dict[str, Any] = {"name": name, "ok": ok, "detail": detail}
        if not ok:
            entry["level"] = level
            if advice:
                entry["advice"] = advice
            message = f"{name}: {detail}"
            if advice:
                message = f"{message}. See advice."
            if level == "error":
                errors.append(message)
            else:
                warnings.append(message)
        checks.append(entry)

    python_ok = frontend_python_supported(
        sys.version_info[:3], implementation=sys.implementation.name
    )
    record(
        "python",
        python_ok,
        f"{sys.version.split()[0]} at {sys.executable} (requires {FRONTEND_PYTHON_REQUIREMENT})",
        level="error",
        advice=_python_setup_advice() if not python_ok else None,
    )

    uv_path = shutil.which("uv")
    record(
        "uv",
        bool(uv_path),
        uv_path or "not found",
        level="warning",
        advice=_uv_setup_advice(system) if not uv_path else None,
    )

    if source_checkout:
        from molt.uv_environment import verify_pinned_python

        try:
            identity = verify_pinned_python(root)
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
            record(
                "pinned_python",
                False,
                str(exc),
                advice=["molt setup --install-pinned-python"],
            )
        else:
            record("pinned_python", True, identity)

        from molt._stdlib_members_generated import STDLIB_INDEX
        from molt.stdlib_sources import verify_stdlib

        for index in STDLIB_INDEX.values():
            release = index.release
            key = f"stdlib_sources_{release}"
            try:
                identity = verify_stdlib(root, release)
            except (OSError, ValueError, RuntimeError) as exc:
                record(
                    key,
                    False,
                    str(exc),
                    level="warning",
                    advice=[f"molt setup --install-stdlib-sources {release}"],
                )
            else:
                record(key, True, identity)

    cargo_path: str | None = None
    rust_contract = wasm_toolchain.RustToolchainContract(
        channel=None,
        components=(),
        targets=(),
    )
    if installed_damage is not None:
        record(
            "molt-installation-integrity",
            False,
            f"installed Molt metadata is damaged: {installed_damage}",
            advice=[
                "Reinstall Molt with the installer, package manager or wheel that provided it"
            ],
        )
    if source_checkout:
        cargo_path = shutil.which("cargo")
        record(
            "cargo",
            bool(cargo_path),
            cargo_path or "not found",
            level="error",
            advice=_cargo_setup_advice(system) if not cargo_path else None,
        )

        try:
            rust_contract = wasm_toolchain.rust_toolchain_contract(root)
            rust_contract_error: str | None = None
        except wasm_toolchain.RustToolchainContractError as exc:
            rust_contract = wasm_toolchain.RustToolchainContract(
                channel=None,
                components=(),
                targets=(),
            )
            rust_contract_error = str(exc)
        pinned_rust = rust_contract.channel
        pinned_components = rust_contract.components
        rustc_path = shutil.which("rustc")
        if rust_contract_error is not None:
            record(
                "rust-toolchain",
                False,
                rust_contract_error,
                level="error",
                advice=["Fix rust-toolchain.toml"],
            )
        elif pinned_rust is None:
            record(
                "rust-toolchain",
                True,
                "no rust-toolchain.toml channel pin detected",
                level="warning",
            )
        elif rustc_path is None:
            record(
                "rust-toolchain",
                False,
                f"rustc not found; requires Rust {pinned_rust}",
                level="error",
                advice=[shlex.join(wasm_toolchain.rustup_toolchain_install_cmd(root))],
            )
        else:
            try:
                rustc = _run_completed_command(
                    [rustc_path, "--version"],
                    env=None,
                    cwd=None,
                    capture_output=True,
                    memory_guard_prefix="MOLT_BUILD",
                    timeout=5,
                )
            except (OSError, subprocess.TimeoutExpired) as exc:
                record(
                    "rust-toolchain",
                    False,
                    f"failed to query rustc: {exc}",
                    level="error",
                    advice=[
                        shlex.join(wasm_toolchain.rustup_toolchain_install_cmd(root))
                    ],
                )
            else:
                rustc_detail = (rustc.stdout or rustc.stderr).strip()
                rustc_matches_pin = re.search(
                    rf"\brustc\s+{re.escape(pinned_rust)}(?:\s|\b)", rustc_detail
                )
                rustc_ok = rustc.returncode == 0 and rustc_matches_pin is not None
                record(
                    "rust-toolchain",
                    rustc_ok,
                    f"{rustc_detail or 'unknown rustc'} (requires {pinned_rust})",
                    level="error",
                    advice=[
                        shlex.join(wasm_toolchain.rustup_toolchain_install_cmd(root))
                    ]
                    if not rustc_ok
                    else None,
                )
        if pinned_components:
            record(
                "rust-components",
                True,
                "pinned components: " + ", ".join(pinned_components),
            )

        rustup_path = shutil.which("rustup")
        record(
            "rustup",
            bool(rustup_path),
            rustup_path or "not found",
            level="warning",
            advice=_rustup_setup_advice(system) if not rustup_path else None,
        )

        cargo_upgrade_path = shutil.which("cargo-upgrade")
        record(
            "cargo-upgrade",
            bool(cargo_upgrade_path),
            cargo_upgrade_path or "not found",
            level="warning",
            advice=["cargo install cargo-edit --locked", "Use `molt update --all`"]
            if not cargo_upgrade_path
            else None,
        )

    cc = os.environ.get("CC", "clang")
    cc_path = shutil.which(cc) or shutil.which("clang")
    record(
        "clang",
        bool(cc_path),
        cc_path or "not found",
        level="error",
        advice=_clang_setup_advice(system) if not cc_path else None,
    )

    # System CMake and Ninja serve one capability: building LLVM from source
    # (tools/bootstrap_llvm.py), which checks at the point of use. Source-built
    # extensions use the environment's Ninja. So absence is reported, never a
    # setup error.
    cmake_path = shutil.which("cmake")
    record(
        "cmake",
        bool(cmake_path),
        cmake_path or "not found (needed only to build LLVM from source)",
        level="warning",
        advice=_cmake_setup_advice(system) if not cmake_path else None,
    )

    ninja_path = shutil.which("ninja")
    record(
        "ninja",
        bool(ninja_path),
        ninja_path or "not found (needed only to build LLVM from source)",
        level="warning",
        advice=_ninja_setup_advice(system) if not ninja_path else None,
    )

    msvc_build_env_ok = True
    if system == "Windows":
        cl_path = shutil.which("cl")
        vsdevcmd_path = _windows_vsdevcmd_path()
        msvc_build_env_ok = cl_path is not None
        detail = (
            cl_path
            if cl_path is not None
            else (
                f"VS Build Tools found at {vsdevcmd_path}, but cl.exe is not active"
                if vsdevcmd_path is not None
                else "Visual Studio C++ build tools not found"
            )
        )
        record(
            "msvc-build-env",
            msvc_build_env_ok,
            detail,
            level="warning",
            advice=_windows_msvc_env_advice() if not msvc_build_env_ok else None,
        )

    llvm_toolchain: str | None = None
    if source_checkout:
        llvm_pin = _required_llvm_backend_pin(root)
        llvm_major, llvm_toolchain = _detect_llvm_backend_toolchain(root)
        if llvm_pin is None or llvm_major is None:
            record(
                "llvm-backend-toolchain",
                True,
                "no explicit LLVM backend version pin detected",
            )
        else:
            llvm_detail = (
                f"LLVM {llvm_major} via {llvm_toolchain}"
                if llvm_toolchain is not None
                else _clang_llvm_version_detail(llvm_major)
                or f"LLVM {llvm_major} toolchain not found"
            )
            record(
                "llvm-backend-toolchain",
                llvm_toolchain is not None,
                llvm_detail,
                level="warning",
                advice=(
                    _llvm_backend_advice_for_pin(llvm_pin)
                    if llvm_toolchain is None
                    else None
                ),
            )

    # The WASM toolchain authority selects wasm-ld (MOLT_WASM_LD, WASI_SDK_PATH
    # or the provisioned wasi-sdk); its error names the provisioning command.
    try:
        wasm_ld_detail = wasm_toolchain.resolve_wasm_linker(root).diagnostic
        wasm_ld_ok = True
    except wasm_toolchain.WasmLinkerContractError as exc:
        wasm_ld_detail = str(exc)
        wasm_ld_ok = False
    record("wasm-ld", wasm_ld_ok, wasm_ld_detail, level="warning")

    try:
        wasm_tools = require_pinned_tool("wasm-tools", root)
        wasm_tools_path = str(wasm_tools.executable)
        wasm_tools_detail = (
            f"{wasm_tools_path} version={wasm_tools.release.version} "
            f"sha256={wasm_tools.executable_sha256}"
        )
    except (ToolReleaseError, OSError, ValueError) as exc:
        wasm_tools_path = None
        wasm_tools_detail = str(exc)
    record(
        "wasm-tools",
        bool(wasm_tools_path),
        wasm_tools_detail,
        level="warning",
        advice=_wasm_tools_setup_advice(system) if not wasm_tools_path else None,
    )

    wasm_pack_path = shutil.which("wasm-pack")
    record(
        "wasm-pack",
        bool(wasm_pack_path),
        wasm_pack_path or "not found",
        level="warning",
        advice=_wasm_pack_setup_advice(system) if not wasm_pack_path else None,
    )

    wasmtime_path = shutil.which("wasmtime")
    record(
        "wasmtime",
        bool(wasmtime_path),
        wasmtime_path or "not found",
        level="warning",
        advice=_wasmtime_setup_advice(system) if not wasmtime_path else None,
    )

    zig_path = shutil.which("zig")
    record(
        "zig",
        bool(zig_path),
        zig_path or "not found",
        level="warning",
        advice=(
            ["Install zig if you need cross-target native linking"]
            if not zig_path
            else None
        ),
    )

    if source_checkout:
        from molt.cargo_execution_policy import (
            RustCompilerCacheRefusal,
            normalize_cargo_environment,
        )

        # The same selection every Molt Cargo launch makes, so the report
        # states what a build will do.
        try:
            selected, _policies = normalize_cargo_environment(None, cwd=root)
        except RustCompilerCacheRefusal as exc:
            record("kache", False, str(exc), level="warning")
        else:
            wrapper = selected.get("RUSTC_WRAPPER", "")
            record(
                "kache",
                bool(wrapper),
                wrapper or "off (no artifact root or MOLT_RUST_COMPILER_CACHE=off)",
                level="warning",
            )

    if os.name == "posix":
        daemon_enabled = _backend_daemon_enabled()
        daemon_raw = os.environ.get("MOLT_BACKEND_DAEMON", "1").strip() or "1"
        record(
            "backend-daemon",
            daemon_enabled,
            f"MOLT_BACKEND_DAEMON={daemon_raw}",
            level="warning",
            advice=["Set MOLT_BACKEND_DAEMON=1 for faster native compile loops"]
            if not daemon_enabled
            else None,
        )
    else:
        record("backend-daemon", True, "unsupported on non-posix hosts")

    cargo_target_dir = _resolved_env_dir_from_root(root, "CARGO_TARGET_DIR")
    if not source_checkout:
        pass  # Cargo target placement is source-development state.
    elif cargo_target_dir is None:
        record(
            "cargo-target-dir",
            False,
            "Use the canonical checkout target from molt dx env",
            level="warning",
            advice=[
                "Maintainer/agent DX: use molt dx run -- <command> for the persistent checkout target",
                "Maintainer/agent DX: export MOLT_DIFF_CARGO_TARGET_DIR=$CARGO_TARGET_DIR",
            ],
        )
    else:
        record("cargo-target-dir", True, str(cargo_target_dir))

    molt_cache_dir = _resolved_env_dir_from_root(root, "MOLT_CACHE")
    if molt_cache_dir is None:
        record(
            "molt-cache-dir",
            False,
            f"defaulting to {_default_molt_cache()}",
            level="warning",
            advice=["Maintainer/agent DX: export MOLT_CACHE=<external>/molt_cache"],
        )
    else:
        record("molt-cache-dir", True, str(molt_cache_dir))

    wasm_link_cache_dir = _default_wasm_link_cache()
    wasm_link_cache_ready = (
        not wasm_link_cache_dir.exists() or wasm_link_cache_dir.is_dir()
    )
    record(
        "wasm-link-cache",
        wasm_link_cache_ready,
        f"{wasm_link_cache_dir} (shared across worktrees and build sessions)",
        level="warning",
        advice=[
            "Remove the non-directory path blocking the canonical MOLT_CACHE/wasm_link cache"
        ]
        if not wasm_link_cache_ready
        else None,
    )

    diff_target_dir = _resolved_env_dir_from_root(root, "MOLT_DIFF_CARGO_TARGET_DIR")
    if not source_checkout:
        pass  # Differential Cargo targets are source-development state.
    elif diff_target_dir is None:
        record(
            "molt-diff-target-dir",
            False,
            "not set",
            level="warning",
            advice=[
                "Maintainer/agent DX: export MOLT_DIFF_CARGO_TARGET_DIR=$CARGO_TARGET_DIR"
            ],
        )
    elif cargo_target_dir is not None and diff_target_dir != cargo_target_dir:
        record(
            "molt-diff-target-dir",
            False,
            f"{diff_target_dir} (CARGO_TARGET_DIR={cargo_target_dir})",
            level="warning",
            advice=[
                "Maintainer/agent DX: set MOLT_DIFF_CARGO_TARGET_DIR=$CARGO_TARGET_DIR"
            ],
        )
    else:
        record("molt-diff-target-dir", True, str(diff_target_dir))

    ext_root = configured_artifact_root(os.environ, relative_to=root)
    if ext_root is not None and ext_root.is_dir():
        routed_paths: list[Path] = []
        if cargo_target_dir is not None:
            routed_paths.append(cargo_target_dir)
        if molt_cache_dir is not None:
            routed_paths.append(molt_cache_dir)
        ext_ok = bool(routed_paths) and all(
            _is_path_within(path, ext_root) for path in routed_paths
        )
        detail = (
            "CARGO_TARGET_DIR and MOLT_CACHE routed to configured artifact root"
            if ext_ok
            else "Set CARGO_TARGET_DIR and MOLT_CACHE under the configured artifact root"
        )
        record(
            "artifact-root-routing",
            ext_ok,
            detail,
            level="warning",
            advice=[
                "Maintainer/agent DX: export MOLT_EXT_ROOT=<artifact-root>",
                "Maintainer/agent DX: use molt dx env to select this checkout's Cargo target",
                "Maintainer/agent DX: export MOLT_CACHE=$MOLT_EXT_ROOT/.molt_cache",
            ]
            if not ext_ok
            else None,
        )
    else:
        record(
            "artifact-root",
            True,
            "Using repo-local canonical artifact roots",
            advice=[
                "Set MOLT_EXT_ROOT=<external-root> if you want shared external artifacts",
                "or keep repo-local target/tmp/log/cache roots for local development",
            ],
        )

    pyproject = root / "pyproject.toml"
    lock_path = root / "uv.lock"
    if pyproject.exists():
        record(
            "uv.lock",
            lock_path.exists(),
            str(lock_path),
            level="warning",
            advice=["uv sync", "or: uv lock"] if not lock_path.exists() else None,
        )
        if lock_path.exists():
            try:
                if lock_path.stat().st_mtime < pyproject.stat().st_mtime:
                    record(
                        "uv.lock_fresh",
                        False,
                        "uv.lock older than pyproject.toml",
                        level="warning",
                        advice=["uv lock", "or: uv sync"],
                    )
            except OSError:
                record(
                    "uv.lock_fresh",
                    False,
                    "unable to stat uv.lock",
                    level="warning",
                    advice=["Ensure uv.lock exists and is readable"],
                )

    if installed is not None:
        try:
            installed.verify_runtime()
            runtime_ok = True
            runtime_detail = (
                f"{len(installed.runtime['cells'])} shipped runtime cells "
                f"verified under {installed.runtime_root}"
            )
        except (OSError, ValueError) as exc:
            runtime_ok = False
            runtime_detail = str(exc)
        record(
            "molt-runtime",
            runtime_ok,
            runtime_detail,
            advice=["Reinstall Molt; installed Molt never builds its runtime"]
            if not runtime_ok
            else None,
        )
    elif source_checkout:
        runtime_lib = _runtime_lib_path(root, "release", None)
        runtime_exists = runtime_lib.exists()
        if runtime_exists:
            runtime_detail = str(runtime_lib)
            try:
                lib_mtime = runtime_lib.stat().st_mtime
                runtime_cargo = root / "runtime" / "molt-runtime" / "Cargo.toml"
                if runtime_cargo.exists() and runtime_cargo.stat().st_mtime > lib_mtime:
                    runtime_detail += " (stale â€” runtime Cargo.toml is newer)"
                    runtime_exists = False
            except OSError:
                pass
        else:
            runtime_detail = f"not found: {runtime_lib}"
        record(
            "molt-runtime",
            runtime_exists,
            runtime_detail,
            level="warning",
            advice=[
                "Run: molt run examples/hello.py to auto-build and materialize runtime aliases",
                "Raw cargo builds only refresh the platform staticlib scratch artifact; Molt publishes profile-qualified aliases",
            ]
            if not runtime_exists
            else None,
        )

    wasm_target_ok = True
    if source_checkout:
        target_errors = [
            error
            for target in rust_contract.required_wasm_targets
            if (error := wasm_toolchain.rust_target_readiness_error(target, root=root))
            is not None
        ]
        wasm_target_ok = not target_errors
        record(
            "wasm-target",
            wasm_target_ok,
            "; ".join(target_errors)
            if target_errors
            else ", ".join(rust_contract.required_wasm_targets),
            level="warning",
            advice=target_errors or None,
        )

    environment = _canonical_env_defaults(root)
    if installed is not None:
        # Installed readiness is the shipped runtime cells plus the host linker
        # and WASM tools; no Rust toolchain participates.
        readiness = installed_runtime_profile_readiness(installed)
        available = {
            backend: any(
                ready and lane.backend == backend for lane, ready in readiness.items()
            )
            for backend in ("native", "llvm", "wasm")
        }
        backends = {
            "native": bool(cc_path) and available["native"],
            "llvm": bool(cc_path) and available["llvm"],
            "wasm": available["wasm"] and bool(wasm_tools_path),
            "linked-wasm": available["wasm"] and bool(wasm_ld_ok and wasm_tools_path),
        }
        profiles = {
            profile: any(
                ready and lane.guest_profile == profile
                for lane, ready in readiness.items()
            )
            for profile in sorted({lane.guest_profile for lane in readiness})
        }
    else:
        backends = {
            "native": bool(cargo_path and cc_path),
            "llvm": bool(cargo_path and cc_path and llvm_toolchain),
            "wasm": bool(cargo_path and wasm_target_ok and wasm_tools_path),
            "linked-wasm": bool(
                cargo_path and wasm_target_ok and wasm_ld_ok and wasm_tools_path
            ),
        }
        profiles = {
            "dev": bool(cargo_path),
            "release": bool(cargo_path),
        }
    if source_checkout and (root / "tools" / "proof_plan.toml").is_file():
        try:
            policies = proof_toolchain_policies(root)
            groups: dict[str, list[str]] = {}
            for policy in policies:
                projection = policy.projection
                # Host-only executables belong to their selected proof cells.
                # Provider projections cover the managed source toolchain.
                if policy.identity_kind == "executable" and projection is not None:
                    groups.setdefault(projection, []).append(policy.name)
            for group, names in groups.items():
                label = f"proof-toolchains ({group})"
                try:
                    admitted = probe_proof_toolchains(
                        root,
                        policies,
                        tuple(names),
                        {**os.environ, "RUSTUP_AUTO_INSTALL": "0"},
                    )
                except (OSError, ValueError) as exc:
                    record(label, False, str(exc))
                else:
                    record(label, True, ", ".join(admitted.fingerprints))
        except (OSError, ValueError) as exc:
            record("proof-toolchain-policy", False, str(exc))

    actions = _collect_setup_actions(checks)
    return _ToolchainReport(
        checks=checks,
        warnings=warnings,
        errors=errors,
        environment=environment,
        actions=actions,
        backends=backends,
        profiles=profiles,
    )


def _toolchain_report_status(report: _ToolchainReport) -> str:
    return "ok" if not report.errors else "error"


def _toolchain_report_data(report: _ToolchainReport) -> dict[str, Any]:
    return {
        "checks": report.checks,
        "environment": report.environment,
        "actions": report.actions,
        "backends": report.backends,
        "profiles": report.profiles,
    }


def _toolchain_report_json_payload(
    command: str, report: _ToolchainReport
) -> dict[str, Any]:
    return _json_payload(
        command,
        _toolchain_report_status(report),
        data=_toolchain_report_data(report),
        warnings=report.warnings,
        errors=report.errors,
    )


def report_farm_tools(
    command: str,
    kind: Literal["completion_shells", "cargo_tools", "miri"],
    host: str,
    json_output: bool,
) -> int:
    from molt.cli.output import fail

    try:
        if installed_compiler(compiler_source_root()) is not None:
            raise ValueError("Farm provisioning requires a source checkout")
        from tools import trunk_loop

        inspect = {
            "completion_shells": trunk_loop.completion_shells,
            "cargo_tools": trunk_loop.cargo_tools,
            "miri": trunk_loop.miri,
        }[kind]
        detail = inspect(host, install=command == "setup")
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
        return fail(str(exc), json_output=json_output, command=command)
    if json_output:
        _emit_json(
            _json_payload(command, "ok", data={kind: detail}),
            json_output=True,
        )
    else:
        print(detail)
    return 0


def setup(
    json_output: bool = False,
    verbose: bool = False,
    strict: bool = False,
    *,
    install_python: bool = False,
    install_sources: str | None = None,
) -> int:
    del verbose
    root = compiler_source_root()
    root_error = _require_molt_root(root, json_output, "setup")
    if root_error is not None:
        return root_error
    if install_python or install_sources is not None:
        from molt.cli.output import fail
        from molt.stdlib_sources import install_stdlib
        from molt.uv_environment import install_pinned_python

        try:
            if installed_compiler(root) is not None:
                raise ValueError("CPython provisioning requires a source checkout")
            if install_sources is not None:
                key = "stdlib_sources"
                identity = install_stdlib(root, install_sources)
            else:
                key = "pinned_python"
                identity = install_pinned_python(root)
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
            return fail(str(exc), json_output=json_output, command="setup")
        if json_output:
            _emit_json(
                _json_payload("setup", "ok", data={key: identity}),
                json_output=True,
            )
        else:
            print(f"Verified {identity}")
        return 0
    report = _build_toolchain_report(root)
    if json_output:
        _emit_json(_toolchain_report_json_payload("setup", report), json_output=True)
    else:
        print(f"Molt setup plan for {root}:")
        print("Backends:")
        for name, ready in sorted(report.backends.items()):
            print(f"- {name}: {'ready' if ready else 'missing requirements'}")
        print("Profiles:")
        for name, ready in sorted(report.profiles.items()):
            print(f"- {name}: {'ready' if ready else 'missing requirements'}")
        print("Environment:")
        for key, value in report.environment.items():
            print(f"export {key}={shlex.quote(value)}")
        if report.actions:
            print("Actions:")
            for action in report.actions:
                print(f"- [{action['check']}] {action['command']}")
        else:
            print("No setup actions required.")
    if strict and report.errors:
        return 1
    return 0


def _macos_execution_check(root: Path) -> dict[str, Any] | None:
    """Measure the brief's fresh-script exec path; never infer TCC permission."""
    if platform.system() != "Darwin":
        return None
    instructions = "docs/OPERATIONS.md#macos-first-execution-delays"
    observation: dict[str, Any] = {
        "name": "macos_first_execution",
        "ok": True,
        "level": "warning",
        "developer_tools_state": "unknown (inspect the invoking app's permission in System Settings)",
        "instructions": instructions,
        "advice": [
            f"See {instructions}; System Settings > Privacy & Security > Developer Tools"
        ],
        "probe_kind": "fresh directly executed shebang script, then the same inode",
    }
    try:
        with tempfile.TemporaryDirectory(prefix="molt-doctor-exec-") as directory:
            script = Path(directory) / "probe"
            script.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            script.chmod(0o700)
            durations = []
            for _attempt in range(2):
                result = _run_completed_command(
                    [str(script)],
                    cwd=root,
                    env=ProcessEnvironment(os.environ),
                    capture_output=True,
                    text=True,
                    timeout=FRESH_EXECUTABLE_TIMEOUT_S,
                )
                if result.returncode != 0:
                    raise RuntimeError(
                        f"exec returned {result.returncode}: {result.stderr}"
                    )
                duration = getattr(result, "child_elapsed_s", None)
                if duration is None:
                    raise RuntimeError("child launch-to-exit clock unavailable")
                durations.append(duration)
            first, warm = durations
            observation.update(first_seconds=first, warm_seconds=warm)
            observation["detail"] = (
                f"fresh script {first:.6f}s, warm {warm:.6f}s; "
                "first-exec overhead is consistent with scanning but does not prove its cause; "
                f"Developer Tools: {observation['developer_tools_state']}"
            )
        policy = _run_completed_command(
            ["/usr/sbin/DevToolsSecurity", "-status"],
            cwd=root,
            env=ProcessEnvironment(os.environ),
            capture_output=True,
            text=True,
            timeout=FRESH_EXECUTABLE_TIMEOUT_S,
        )
        observation["developer_authorization_policy"] = {
            "returncode": policy.returncode,
            "output": (policy.stdout or policy.stderr or "").strip(),
            "scope": "global debugger authorization; not the invoking app's Developer Tools permission",
        }
    except (OSError, subprocess.SubprocessError, RuntimeError) as exc:
        observation["ok"] = False
        observation["detail"] = (
            f"first-exec probe unavailable: {exc}; Developer Tools state unknown"
        )
    return observation


def doctor(
    json_output: bool = False,
    verbose: bool = False,
    strict: bool = False,
) -> int:
    del verbose
    root = compiler_source_root()
    root_error = _require_molt_root(root, json_output, "doctor")
    if root_error is not None:
        return root_error
    report = _build_toolchain_report(root)
    if observation := _macos_execution_check(root):
        report.checks.append(observation)
        if not observation["ok"]:
            report.warnings.append(f"{observation['name']}: {observation['detail']}")
    if json_output:
        _emit_json(_toolchain_report_json_payload("doctor", report), json_output=True)
    else:
        for check in report.checks:
            if check["ok"]:
                print(f"OK: {check['name']} ({check['detail']})")
                continue
            level = check.get("level", "error").upper()
            print(f"{level}: {check['name']} ({check['detail']})")
            for hint in check.get("advice", []):
                print(f"  -> {hint}")
        if report.actions:
            print("Suggested actions:")
            for action in report.actions:
                print(f"- [{action['check']}] {action['command']}")
    if strict and report.errors:
        return 1
    return 0
