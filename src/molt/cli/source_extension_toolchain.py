from __future__ import annotations

from molt.compilation_target import target_name

from molt.compilation_target import admit_target

from molt.process_environment import ProcessEnvironment, ProcessEnvironmentBuilder

from molt.default_paths import executable_environment_value, expand_user_path

from molt.native_target_shape import native_artifact_shape

import hashlib
import json
import os
import re
import shlex
import subprocess
import tempfile
from collections.abc import Mapping
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any

from molt.file_hashing import _sha256_file
from molt.cli.native_link_plan import is_zig_compiler_command
from molt.cli.source_extension_invocation import (
    DEFAULT_SOURCE_EXTENSION_ABI_TIER,
    parse_source_extension_abi_tier,
)
from molt.cli.compiler_target import (
    common_compiler_arguments,
    compiler_target_triple,
    validate_compiler_target,
    source_extension_compiler_dialect,
    SourceExtensionCompilerDialect,
)
from molt.llvm_wasi_tools import (
    LlvmToolRole,
    LlvmWasiToolFamily,
    resolve_llvm_wasi_tool_family,
    llvm_tool_candidates,
    llvm_tool_is_wasi_sdk,
)
from molt.toolchain_identity import (
    resolve_explicit_tool_command,
)
from molt.cli.source_extension_target import (
    SourceExtensionTargetPlan,
    resolve_source_extension_target_plan,
    SOURCE_EXTENSION_TARGET_METADATA_SCHEMA_VERSION,
)
from molt.cli.source_extension_compiler_inputs import (
    source_extension_compiler_environment,
    compiler_sysroot_arguments,
    darwin_compiler_commands,
    validate_source_extension_compiler_command,
)
from molt.cli.source_extension_link_inputs import (
    resolve_source_extension_link_inputs,
)
from molt.source_extension_link_inputs import (
    SourceExtensionLinkInputs,
    validate_source_extension_link_inputs,
)
from molt.target_python import (
    TargetPythonVersion,
    _parse_target_python_version,
    python_version_header_dir,
)
from molt.llvm_toolchain import apply_provisioned_wasm_toolchain
from molt.source_root import compiler_source_root
from molt.wasi_sdk_identity import WasiCAbiProjection, wasi_c_abi_projection
from molt.wasi_sysroot import normalize_wasi_sysroot

MOLT_PKGCONF_REQUIREMENT = "pkgconf==3.0.7.post0"
_SOURCE_EXTENSION_INCLUDE_FILE_SUFFIXES = {
    ".c",
    ".h",
    ".hh",
    ".hpp",
    ".hxx",
    ".inc",
}


@dataclass(frozen=True)
class _SourceExtensionWasmToolchain:
    ok: bool
    compiler_kind: str | None
    tools: LlvmWasiToolFamily
    wasi_sysroot: Path | None
    wasi_c_abi: WasiCAbiProjection | None
    detail: str


@dataclass(frozen=True)
class _ResolvedSourceExtensionToolchain:
    target_plan: SourceExtensionTargetPlan
    compiler_kind: str
    tools: LlvmWasiToolFamily
    commands: dict[str, tuple[str, ...]]
    wasi_sysroot: Path | None
    wasi_c_abi: WasiCAbiProjection | None
    link_inputs: SourceExtensionLinkInputs
    detail: str


@dataclass(frozen=True)
class _SourceExtensionTargetMetadata:
    target_triple: str
    abi_tier: str
    out_dir: Path
    pkg_config_dir: Path
    python_pc: Path
    meson_cross: Path
    meson_native: Path
    sidecar: Path
    digest: str
    payload: dict[str, Any]


def _wasi_sysroot_setup_advice(_system: str) -> list[str]:
    return [
        "Provision the pinned complete WASI SDK with tools/provision_wasi_sdk.py",
        "select that installation with WASI_SDK_PATH; unrelated libc/header overrides are refused",
    ]


def _source_extension_toolchain_advice() -> str:
    return "; ".join(_wasi_sysroot_setup_advice(os.name))


def _compiler_probe_target_args(
    command: tuple[str, ...], target_triple: str
) -> tuple[str, ...]:
    target_triple = compiler_target_triple(command, target_triple)
    return (
        ()
        if validate_compiler_target(command, target_triple)
        else ("-target", target_triple)
    )


def _wasm_source_extension_compiler_command(
    command: tuple[str, ...], *, environment: Mapping[str, str] | None = None
) -> tuple[str, ...]:
    # SDK clang.cfg injects a WASI sysroot even when --target selects a
    # freestanding triple. Only the admitted command may select a sysroot.
    if "--no-default-config" not in command and llvm_tool_is_wasi_sdk(
        Path(command[0]), environment=environment
    ):
        return (*command, "--no-default-config")
    return command


def _probe_wasm_source_extension_compiler(
    compiler_cmd: tuple[str, ...],
    *,
    target_plan: SourceExtensionTargetPlan,
    environment: Mapping[str, str] | None = None,
) -> str | None:
    environment = source_extension_compiler_environment(
        os.environ if environment is None else environment
    )
    validate_source_extension_compiler_command(
        compiler_cmd,
        role="c",
        target_triple=target_plan.target_triple,
        sysroot_policy="optional"
        if target_plan.target_triple == "wasm32-wasip1"
        else "forbidden",
    )
    with tempfile.TemporaryDirectory(prefix="molt_wasm_cc_probe_") as td:
        workdir = Path(td)
        source = workdir / "probe.c"
        obj = workdir / "probe.o"
        source.write_text(
            (
                "#include <errno.h>\nint molt_probe(void) { return EINVAL; }\n"
                if target_plan.target_triple == "wasm32-wasip1"
                else "int molt_probe(void) { return 0; }\n"
            ),
            encoding="ascii",
        )
        cmd = [
            *compiler_cmd,
            *_compiler_probe_target_args(
                compiler_cmd,
                target_plan.compiler_target_triple or target_plan.target_triple,
            ),
            "-c",
            str(source),
            "-o",
            str(obj),
        ]
        try:
            result = subprocess.run(
                cmd,
                cwd=workdir,
                capture_output=True,
                text=True,
                timeout=20,
                check=False,
                env=environment,
                encoding="utf-8",
            )
        except (OSError, subprocess.SubprocessError) as exc:
            return str(exc)
    if result.returncode == 0:
        return None
    detail = (result.stderr or result.stdout or "").strip()
    if not detail:
        detail = f"compiler exited with code {result.returncode}"
    return detail.splitlines()[0]


def _admit_wasi_source_compiler(
    command: tuple[str, ...],
    *,
    role: str,
    plan: WasiCAbiProjection,
    environment: Mapping[str, str],
) -> tuple[str, ...]:
    """Bind direct and discovered source compilers to the same SDK C ABI."""
    if role not in {"c", "cpp"} or not command:
        raise ValueError("WASI source compiler requires a C or C++ command")
    # clang and clang++ may resolve to the same image, but their lexical
    # entrypoints select different language and final-link defaults.
    selected_path = Path(command[0])
    # An ancestor alias preserves the SDK entrypoint; resolving the final leaf
    # could instead turn a different driver name into an admitted compiler.
    selected = selected_path.parent.resolve(strict=True) / selected_path.name
    permitted = {
        plan.driver.absolute(),
        plan.driver.with_name("clang++" + plan.driver.suffix).absolute(),
    }
    if selected not in permitted:
        raise ValueError(f"{role} compiler must select the admitted WASI SDK clang")
    validated = validate_source_extension_compiler_command(
        command,
        role=role,
        target_triple="wasm32-wasip1",
        sysroot_policy="optional",
    )
    materialized = list(command)
    if validated.sysroot is not None:
        selected = normalize_wasi_sysroot(
            expand_user_path(validated.sysroot, environment=environment)
        )
        if selected != plan.sysroot:
            raise ValueError(
                "source compiler sysroot differs from the admitted WASI C ABI"
            )
        for index, prefix, _raw in compiler_sysroot_arguments(command):
            materialized[index] = prefix + str(plan.sysroot)
    else:
        materialized.extend(("--sysroot", str(plan.sysroot)))
    if "--no-default-config" not in materialized:
        materialized.append("--no-default-config")
    return tuple(materialized)


def _resolve_env_wasm_compiler(
    *,
    env_name: str,
    raw_command: str,
    target_plan: SourceExtensionTargetPlan,
    wasi_c_abi: WasiCAbiProjection | None,
    environment: Mapping[str, str] | None = None,
) -> _SourceExtensionWasmToolchain:
    try:
        compiler = resolve_explicit_tool_command(
            raw_command, label=env_name, environment=environment
        )
    except ValueError as exc:
        return _SourceExtensionWasmToolchain(
            wasi_c_abi=wasi_c_abi,
            ok=False,
            compiler_kind=env_name.lower(),
            tools=resolve_llvm_wasi_tool_family(
                target_family="wasm", environment=environment
            ),
            wasi_sysroot=None,
            detail=str(exc),
        )
    compiler = _wasm_source_extension_compiler_command(
        compiler, environment=environment
    )
    validate_source_extension_compiler_command(
        compiler,
        role="c",
        target_triple=target_plan.target_triple,
        sysroot_policy="optional"
        if target_plan.target_triple == "wasm32-wasip1"
        else "forbidden",
    )
    wasi_sysroot = None
    explicit_commands: dict[LlvmToolRole, tuple[str, ...]] = {"cc": compiler}
    if target_plan.target_triple == "wasm32-wasip1":
        assert environment is not None
        if wasi_c_abi is None:
            raise ValueError("WASI source compiler lost its selected C ABI plan")
        plan = wasi_c_abi
        wasi_sysroot = plan.sysroot
        compiler = _admit_wasi_source_compiler(
            compiler,
            role="c",
            plan=plan,
            environment=environment,
        )
        explicit_commands["cc"] = compiler
        explicit_commands["cxx"] = (environment["CXX_wasm32-wasip1"],)
    tools = resolve_llvm_wasi_tool_family(
        target_family="wasm",
        explicit_commands=explicit_commands,
        environment=environment,
    )
    missing = tools.missing_roles()
    if missing:
        return _SourceExtensionWasmToolchain(
            wasi_c_abi=wasi_c_abi,
            ok=False,
            compiler_kind=env_name.lower(),
            tools=tools,
            wasi_sysroot=wasi_sysroot,
            detail=(
                "missing LLVM/WASI tools "
                + ", ".join(missing)
                + f"; {env_name} is configured"
            ),
        )
    probe_error = (
        None
        if wasi_c_abi is not None
        else _probe_wasm_source_extension_compiler(
            compiler, target_plan=target_plan, environment=environment
        )
    )
    if probe_error is not None:
        probe_kind = (
            "WASI source-extension probe including <errno.h>"
            if target_plan.target_triple == "wasm32-wasip1"
            else f"{target_plan.target_triple} freestanding source-extension probe"
        )
        return _SourceExtensionWasmToolchain(
            wasi_c_abi=wasi_c_abi,
            ok=False,
            compiler_kind=env_name.lower(),
            tools=tools,
            wasi_sysroot=wasi_sysroot,
            detail=(
                f"{env_name} cannot compile the {probe_kind}: {probe_error}; "
                + _source_extension_toolchain_advice()
            ),
        )
    return _SourceExtensionWasmToolchain(
        wasi_c_abi=wasi_c_abi,
        ok=True,
        compiler_kind=env_name.lower(),
        tools=tools,
        wasi_sysroot=wasi_sysroot,
        detail=(
            f"{_llvm_wasi_tool_family_detail(tools)}; {env_name}="
            + " ".join(shlex.quote(arg) for arg in compiler)
        ),
    )


def _llvm_wasi_tool_family_detail(tools: LlvmWasiToolFamily) -> str:
    details: list[str] = []
    for role in ("cc", "cxx", "wasm_ld", "ar", "ranlib", "nm", "strip"):
        tool = getattr(tools, role)
        if tool is None:
            details.append(f"{role}=missing")
            continue
        version = tool.version or "unattested"
        details.append(f"{role}={tool.path} version={version}")
    return "; ".join(details)


def _with_compiler_command(
    tools: LlvmWasiToolFamily,
    command: tuple[str, ...],
) -> LlvmWasiToolFamily:
    assert tools.cc is not None
    return replace(tools, cc=replace(tools.cc, command=command))


def _resolve_source_extension_wasm_toolchain(
    target_plan: SourceExtensionTargetPlan,
    *,
    environment: Mapping[str, str] | None = None,
) -> _SourceExtensionWasmToolchain:
    if not target_plan.is_wasm:
        raise ValueError("WASM toolchain resolution requires a WASM target plan")
    mutable_environment = ProcessEnvironmentBuilder(
        source_extension_compiler_environment(
            os.environ if environment is None else environment
        )
    )
    requires_wasi = target_plan.target_triple == "wasm32-wasip1"
    wasi_c_abi = None
    if requires_wasi:
        if not apply_provisioned_wasm_toolchain(
            compiler_source_root(), mutable_environment
        ):
            raise ValueError(
                "the pinned WASI SDK is missing; run tools/provision_wasi_sdk.py"
            )
        wasi_c_abi = wasi_c_abi_projection(mutable_environment)
    environment = ProcessEnvironment(mutable_environment)
    raw_wasm_cc = executable_environment_value(environment, "MOLT_WASM_CC").strip()
    if raw_wasm_cc:
        return _resolve_env_wasm_compiler(
            wasi_c_abi=wasi_c_abi,
            env_name="MOLT_WASM_CC",
            raw_command=raw_wasm_cc,
            target_plan=target_plan,
            environment=environment,
        )

    raw_cross_cc = executable_environment_value(environment, "MOLT_CROSS_CC").strip()
    if raw_cross_cc:
        return _resolve_env_wasm_compiler(
            wasi_c_abi=wasi_c_abi,
            env_name="MOLT_CROSS_CC",
            raw_command=raw_cross_cc,
            target_plan=target_plan,
            environment=environment,
        )

    tools = resolve_llvm_wasi_tool_family(
        target_family="wasm",
        environment=environment,
        explicit_commands={
            "cc": (environment["CC_wasm32-wasip1"],),
            "cxx": (environment["CXX_wasm32-wasip1"],),
        }
        if requires_wasi
        else {},
    )
    wasi_sysroot = wasi_c_abi.sysroot if wasi_c_abi is not None else None
    if tools.cc is not None and (wasi_sysroot is not None or not requires_wasi):
        clang_cmd = (
            (*tools.cc.command, "--sysroot", str(wasi_sysroot))
            if wasi_sysroot is not None
            else tools.cc.command
        )
        clang_cmd = _wasm_source_extension_compiler_command(
            clang_cmd, environment=environment
        )
        tools = _with_compiler_command(tools, clang_cmd)
        missing = tools.missing_roles()
        if missing:
            return _SourceExtensionWasmToolchain(
                wasi_c_abi=wasi_c_abi,
                ok=False,
                compiler_kind="clang",
                tools=tools,
                wasi_sysroot=wasi_sysroot,
                detail=(
                    "missing LLVM/WASI tools "
                    + ", ".join(missing)
                    + "; clang and WASI sysroot are available"
                ),
            )
        probe_error = (
            None
            if wasi_c_abi is not None
            else _probe_wasm_source_extension_compiler(
                clang_cmd, target_plan=target_plan, environment=environment
            )
        )
        if probe_error is not None:
            return _SourceExtensionWasmToolchain(
                wasi_c_abi=wasi_c_abi,
                ok=False,
                compiler_kind="clang",
                tools=tools,
                wasi_sysroot=wasi_sysroot,
                detail=(
                    f"clang cannot compile the {target_plan.target_triple} "
                    f"source-extension probe: {probe_error}; "
                    + _source_extension_toolchain_advice()
                ),
            )
        return _SourceExtensionWasmToolchain(
            wasi_c_abi=wasi_c_abi,
            ok=True,
            compiler_kind="clang",
            tools=tools,
            wasi_sysroot=wasi_sysroot,
            detail=(
                f"{_llvm_wasi_tool_family_detail(tools)}; "
                + (
                    f"WASI sysroot={wasi_sysroot}"
                    if wasi_sysroot is not None
                    else "freestanding target"
                )
            ),
        )

    if requires_wasi:
        return _SourceExtensionWasmToolchain(
            wasi_c_abi=wasi_c_abi,
            ok=False,
            compiler_kind="clang",
            tools=tools,
            wasi_sysroot=wasi_sysroot,
            detail="selected WASI SDK compiler family is incomplete",
        )
    try:
        zig_command = resolve_explicit_tool_command(
            "zig", label="zig", environment=environment
        )
    except ValueError:
        zig_command = None
    if zig_command is not None:
        zig = zig_command[0]
        zig_explicit_commands: dict[LlvmToolRole, tuple[str, ...]] = {
            "cc": (zig, "cc"),
            "cxx": (zig, "c++"),
            "ar": (zig, "ar"),
            "ranlib": (zig, "ranlib"),
            "strip": (zig, "strip"),
        }
        zig_tools = resolve_llvm_wasi_tool_family(
            target_family="wasm",
            explicit_commands=zig_explicit_commands,
            environment=environment,
        )
        missing = zig_tools.missing_roles()
        if missing:
            return _SourceExtensionWasmToolchain(
                wasi_c_abi=wasi_c_abi,
                ok=False,
                compiler_kind="zig",
                tools=zig_tools,
                wasi_sysroot=None,
                detail="missing LLVM/WASI tools "
                + ", ".join(missing)
                + "; zig is available",
            )
        assert zig_tools.cc is not None
        probe_error = _probe_wasm_source_extension_compiler(
            zig_tools.cc.command,
            target_plan=target_plan,
            environment=environment,
        )
        if probe_error is not None:
            return _SourceExtensionWasmToolchain(
                wasi_c_abi=wasi_c_abi,
                ok=False,
                compiler_kind="zig",
                tools=zig_tools,
                wasi_sysroot=None,
                detail=(
                    f"zig cannot compile the {target_plan.target_triple} "
                    f"source-extension probe: {probe_error}"
                ),
            )
        return _SourceExtensionWasmToolchain(
            wasi_c_abi=wasi_c_abi,
            ok=True,
            compiler_kind="zig",
            tools=zig_tools,
            wasi_sysroot=None,
            detail=_llvm_wasi_tool_family_detail(zig_tools),
        )

    missing: list[str] = list(tools.missing_roles())
    missing.append(
        "zig, valid MOLT_WASM_CC, valid MOLT_CROSS_CC, or clang+WASI sysroot"
    )
    return _SourceExtensionWasmToolchain(
        wasi_c_abi=wasi_c_abi,
        ok=False,
        compiler_kind=None,
        tools=tools,
        wasi_sysroot=wasi_sysroot,
        detail="missing "
        + ", ".join(missing)
        + "; "
        + _source_extension_toolchain_advice(),
    )


def _normalize_source_extension_python_version(python_version: str | None) -> str:
    if not isinstance(python_version, str) or not python_version:
        raise ValueError(
            "source-extension target metadata requires an explicit Python version"
        )
    if python_version != python_version.strip():
        raise ValueError(
            "source-extension Python version must not contain surrounding whitespace"
        )
    target_python = _parse_target_python_version(python_version)
    if python_version != target_python.short:
        raise ValueError(
            "source-extension Python version must use canonical major.minor syntax; "
            f"expected {target_python.short!r}, got {python_version!r}"
        )
    return target_python.short


def _source_extension_include_dirs_for_abi_tier(
    *,
    molt_root: Path,
    abi_tier: str,
    target: TargetPythonVersion | None,
) -> tuple[Path, ...]:
    """The build's version-header directory for *target* (``None``: the
    runtime's own build), then the tier's header homes; index 1 holds the
    tier's ``Python.h``."""
    normalized = parse_source_extension_abi_tier(abi_tier)
    root = molt_root.resolve()
    version = python_version_header_dir(root, target)
    if normalized == "cpython-abi":
        # One public header home per tier. Shared scalar/data-model primitives
        # are separate from the source-compat include root, so installing the
        # linked tier never exposes source transport or package-owned headers.
        return (
            version,
            root / "runtime" / "molt-cpython-abi" / "include",
            root / "include" / "molt" / "shared",
        )
    return (version, root / "include")


# `Python.h` includes the version tools/gen_host_capabilities.py generates.
CPYTHON_ABI_VERSION_HEADER = "_molt_python_version.generated.h"


def cpython_abi_header_version(
    molt_root: Path, target: TargetPythonVersion
) -> tuple[Path, str]:
    """The header a cpython-abi build for *target* includes, and the version
    it declares (``<unresolved>`` when it declares none)."""
    header = python_version_header_dir(molt_root, target) / CPYTHON_ABI_VERSION_HEADER
    text = header.read_text(encoding="utf-8")
    major, minor = (
        re.search(rf"^#define PY_{part}_VERSION ([0-9]+)$", text, re.MULTILINE)
        for part in ("MAJOR", "MINOR")
    )
    if major is None or minor is None:
        return header, "<unresolved>"
    return header, f"{major.group(1)}.{minor.group(1)}"


def _source_extension_python_header_for_abi_tier(
    *,
    molt_root: Path,
    abi_tier: str,
) -> Path:
    normalized = parse_source_extension_abi_tier(abi_tier)
    root = molt_root.resolve()
    if normalized == "cpython-abi":
        return root / "runtime" / "molt-cpython-abi" / "include" / "Python.h"
    return root / "include" / "molt" / "Python.h"


def _source_extension_include_surface(include_dirs: tuple[Path, ...]) -> dict[str, Any]:
    entries: list[dict[str, Any]] = []
    for index, include_dir in enumerate(include_dirs):
        root = include_dir.resolve()
        for path in root.rglob("*"):
            if not path.is_file():
                continue
            if path.suffix.lower() not in _SOURCE_EXTENSION_INCLUDE_FILE_SUFFIXES:
                continue
            entries.append(
                {
                    "include_dir_index": index,
                    "relative_path": path.relative_to(root).as_posix(),
                    "sha256": _sha256_file(path),
                }
            )
    entries.sort(key=lambda entry: (entry["include_dir_index"], entry["relative_path"]))
    encoded = json.dumps(entries, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return {
        "sha256": hashlib.sha256(encoded).hexdigest(),
        "file_count": len(entries),
        "files": entries,
    }


def _pc_path(path: Path) -> str:
    return str(path.resolve()).replace("\\", "/")


def _meson_quote(value: str) -> str:
    return "'" + value.replace("\\", "\\\\").replace("'", "\\'") + "'"


def _meson_array(items: tuple[str, ...] | list[str]) -> str:
    return "[" + ", ".join(_meson_quote(str(item)) for item in items) + "]"


def _meson_value(value: object) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    return _meson_quote(str(value))


def _compiler_command_with_target(
    command: tuple[str, ...],
    target: str,
    *,
    explicit_target: bool = True,
) -> tuple[str, ...]:
    target = compiler_target_triple(command, target)
    if validate_compiler_target(command, target) or not explicit_target:
        return command
    if (
        source_extension_compiler_dialect(command)
        is SourceExtensionCompilerDialect.CLANG_CL
    ):
        return (*command, f"--target={target}")
    return (*command, "-target", target)


def _source_extension_c_commands(
    *,
    toolchain: _SourceExtensionWasmToolchain,
    target_plan: SourceExtensionTargetPlan,
    environment: Mapping[str, str] | None = None,
) -> dict[str, tuple[str, ...]]:
    target_arg = target_plan.target_triple
    tools = toolchain.tools
    if tools.missing_roles():
        raise ValueError(
            "source-extension command materialization requires complete LLVM/WASI tools"
        )
    assert tools.cc is not None
    assert tools.cxx is not None
    assert tools.wasm_ld is not None
    assert tools.ar is not None
    assert tools.ranlib is not None
    assert tools.nm is not None
    assert tools.strip is not None
    c_cmd = _wasm_source_extension_compiler_command(
        _compiler_command_with_target(tools.cc.command, target_arg),
        environment=environment,
    )
    if is_zig_compiler_command(tools.cc.command) or len(tools.cxx.command) > 1:
        cxx_base = tools.cxx.command
    else:
        cxx_base = (*tools.cxx.command, *common_compiler_arguments(tools.cc.command))
    cpp_cmd = _wasm_source_extension_compiler_command(
        _compiler_command_with_target(cxx_base, target_arg), environment=environment
    )
    if target_plan.target_triple == "wasm32-wasip1":
        if toolchain.wasi_c_abi is None:
            raise ValueError("WASI source commands require the selected C ABI plan")
        selected_environment = os.environ if environment is None else environment
        c_cmd = _admit_wasi_source_compiler(
            c_cmd, role="c", plan=toolchain.wasi_c_abi, environment=selected_environment
        )
        cpp_cmd = _admit_wasi_source_compiler(
            cpp_cmd,
            role="cpp",
            plan=toolchain.wasi_c_abi,
            environment=selected_environment,
        )
    commands: dict[str, tuple[str, ...]] = {
        "ar": tools.ar.command,
        "c": c_cmd,
        "cpp": cpp_cmd,
        "ld": tools.wasm_ld.command,
        "nm": tools.nm.command,
        "ranlib": tools.ranlib.command,
        "strip": tools.strip.command,
    }
    return commands


def _resolve_source_extension_native_toolchain(
    target_plan: SourceExtensionTargetPlan,
    *,
    environment: Mapping[str, str] | None = None,
) -> _ResolvedSourceExtensionToolchain:
    if target_plan.is_wasm or target_plan.native_target is None:
        raise ValueError("native toolchain resolution requires a native target plan")
    environment = source_extension_compiler_environment(
        os.environ if environment is None else environment
    )
    cross_target = target_plan.compiler_target_triple
    msvc = target_plan.target_triple.endswith("-windows-msvc")
    compiler_kind: str
    if cross_target is not None:
        raw_cross_cc = executable_environment_value(
            environment, "MOLT_CROSS_CC"
        ).strip()
        if raw_cross_cc:
            c_base = resolve_explicit_tool_command(
                raw_cross_cc,
                label="MOLT_CROSS_CC",
                environment=environment,
            )
            compiler_kind = "molt_cross_cc"
        elif msvc:
            candidates = llvm_tool_candidates(
                "cc", environment=environment, target_triple=target_plan.target_triple
            )
            if not candidates:
                raise ValueError(
                    "Windows MSVC source-extension builds require clang-cl"
                )
            c_base = (str(candidates[0]),)
            compiler_kind = "clang-cl"
        else:
            try:
                zig = resolve_explicit_tool_command(
                    "zig", label="zig", environment=environment
                )[0]
            except ValueError as exc:
                raise ValueError(
                    "cross-target source-extension builds require zig or "
                    f"MOLT_CROSS_CC for {cross_target}"
                ) from exc
            c_base = (zig, "cc")
            compiler_kind = "zig"
    else:
        configured_cc = executable_environment_value(environment, "CC").strip()
        if configured_cc:
            c_base = resolve_explicit_tool_command(
                configured_cc, label="CC", environment=environment
            )
        else:
            candidates = llvm_tool_candidates(
                "cc", environment=environment, target_triple=target_plan.target_triple
            )
            if not candidates:
                raise ValueError(
                    "native source-extension builds require a native Clang or explicit CC"
                )
            c_base = (str(candidates[0]),)
        compiler_kind = "host-clang-cl" if msvc else "host"

    c_command = _compiler_command_with_target(
        c_base,
        target_plan.target_triple,
        explicit_target=cross_target is not None,
    )
    validate_source_extension_compiler_command(
        c_command,
        role="c",
        target_triple=target_plan.target_triple,
        sysroot_policy="optional"
        if target_plan.native_target.os == "macos"
        else "forbidden",
        require_explicit_target=cross_target is not None,
    )
    explicit_tools: dict[LlvmToolRole, tuple[str, ...]] = {"cc": c_command}
    cxx_env_name = "MOLT_CROSS_CXX" if cross_target is not None else "CXX"
    configured_cxx = executable_environment_value(environment, cxx_env_name).strip()
    if configured_cxx:
        cxx_base = resolve_explicit_tool_command(
            configured_cxx,
            label=cxx_env_name,
            environment=environment,
        )
        explicit_tools["cxx"] = _compiler_command_with_target(
            cxx_base,
            target_plan.target_triple,
            explicit_target=cross_target is not None,
        )
        validate_source_extension_compiler_command(
            explicit_tools["cxx"],
            role="cpp",
            target_triple=target_plan.target_triple,
            sysroot_policy="optional"
            if target_plan.native_target.os == "macos"
            else "forbidden",
            require_explicit_target=cross_target is not None,
        )
    elif (
        source_extension_compiler_dialect(c_command)
        is SourceExtensionCompilerDialect.CLANG_CL
    ):
        explicit_tools["cxx"] = (c_command[0], *common_compiler_arguments(c_command))
    elif is_zig_compiler_command(c_command):
        explicit_tools["cxx"] = (
            c_command[0],
            "c++",
            *common_compiler_arguments(c_command),
        )

    tools = resolve_llvm_wasi_tool_family(
        target_family="native",
        explicit_commands=explicit_tools,
        sibling_directories=(Path(c_command[0]).parent,),
        environment=environment,
    )
    commands: dict[str, tuple[str, ...]] = {}
    for role, tool in {
        "c": tools.cc,
        "cpp": tools.cxx,
        "ar": tools.ar,
        "nm": tools.nm,
        "ranlib": tools.ranlib,
        "strip": tools.strip,
    }.items():
        if tool is not None:
            commands[role] = tool.command
    # Compiler choice and target arguments are policy inputs. Family discovery
    # supplies sibling roles but may never replace either compiler projection.
    commands["c"] = c_command
    if "cxx" in explicit_tools:
        commands["cpp"] = explicit_tools["cxx"]
    elif tools.cxx is not None:
        cxx_base = tools.cxx.command
        if len(cxx_base) == 1 and len(c_command) > 1:
            cxx_base = (*cxx_base, *common_compiler_arguments(c_command))
        commands["cpp"] = _compiler_command_with_target(
            cxx_base,
            target_plan.target_triple,
            explicit_target=cross_target is not None,
        )
    missing = sorted({"c", "ar", "nm"} - commands.keys())
    if missing:
        raise ValueError(
            "native source-extension tool family is incomplete; missing: "
            + ", ".join(missing)
        )
    if target_plan.native_target.os == "macos":
        commands.update(
            darwin_compiler_commands(
                {role: commands[role] for role in ("c", "cpp") if role in commands},
                environment=environment,
                arch=target_plan.native_target.arch,
            )
        )
    for role in ("c", "cpp"):
        if role in commands:
            validate_source_extension_compiler_command(
                commands[role],
                role=role,
                target_triple=target_plan.target_triple,
                sysroot_policy="required"
                if target_plan.native_target.os == "macos"
                else "forbidden",
                require_explicit_target=cross_target is not None,
            )
    return _ResolvedSourceExtensionToolchain(
        wasi_c_abi=None,
        target_plan=target_plan,
        compiler_kind=compiler_kind,
        tools=tools,
        commands=commands,
        wasi_sysroot=None,
        link_inputs=resolve_source_extension_link_inputs(
            target_plan.target_triple, wasi_c_abi=None, environment=environment
        ),
        detail=_llvm_wasi_tool_family_detail(tools),
    )


def _resolve_source_extension_toolchain(
    target_plan: SourceExtensionTargetPlan,
    *,
    environment: Mapping[str, str] | None = None,
) -> _ResolvedSourceExtensionToolchain:
    """Resolve every tool and probe under the same selected environment."""
    environment = source_extension_compiler_environment(
        os.environ if environment is None else environment
    )
    if not target_plan.is_wasm:
        return _resolve_source_extension_native_toolchain(
            target_plan, environment=environment
        )
    wasm = _resolve_source_extension_wasm_toolchain(
        target_plan, environment=environment
    )
    if not wasm.ok:
        raise ValueError(wasm.detail)
    commands = _source_extension_c_commands(
        toolchain=wasm,
        target_plan=target_plan,
        environment=environment,
    )
    return _ResolvedSourceExtensionToolchain(
        wasi_c_abi=wasm.wasi_c_abi,
        target_plan=target_plan,
        compiler_kind=wasm.compiler_kind or "wasm",
        tools=wasm.tools,
        commands=commands,
        wasi_sysroot=wasm.wasi_sysroot,
        link_inputs=resolve_source_extension_link_inputs(
            target_plan.target_triple,
            wasi_c_abi=wasm.wasi_c_abi,
            environment=environment,
        ),
        detail=wasm.detail,
    )


def _source_extension_meson_cross_properties(
    target_plan: SourceExtensionTargetPlan,
) -> dict[str, object]:
    properties: dict[str, object] = {
        "needs_exe_wrapper": (
            target_plan.is_wasm or target_plan.compiler_target_triple is not None
        ),
        "skip_sanity_check": (
            target_plan.is_wasm or target_plan.compiler_target_triple is not None
        ),
    }
    if target_plan.target_triple == "wasm32-wasip1":
        properties["longdouble_format"] = "IEEE_QUAD_LE"
    return properties


def _source_extension_meson_host_machine(
    target_plan: SourceExtensionTargetPlan,
) -> dict[str, str]:
    if target_plan.is_wasm:
        return {
            "system": (
                "wasi" if target_plan.target_triple == "wasm32-wasip1" else "none"
            ),
            "cpu_family": "wasm32",
            "cpu": "wasm32",
            "endian": "little",
        }
    assert target_plan.native_target is not None
    target = target_plan.native_target
    system = "darwin" if target.os == "macos" else target.os
    shape = native_artifact_shape(
        target.arch, target_triple=target.triple, object_format=target.object_format
    )
    cpu_family = shape.meson_cpu_family
    return {
        "system": system,
        "cpu_family": cpu_family,
        "cpu": cpu_family,
        "endian": shape.byte_order,
    }


def _python_pc_text(
    *,
    molt_root: Path,
    abi_tier: str,
    python_version: str,
) -> str:
    target = _parse_target_python_version(
        _normalize_source_extension_python_version(python_version)
    )
    prefix = _pc_path(molt_root)
    include_dirs = _source_extension_include_dirs_for_abi_tier(
        molt_root=molt_root, abi_tier=abi_tier, target=target
    )
    include_dir = _pc_path(include_dirs[1])
    cflags = " ".join(f"-I{_pc_path(path)}" for path in include_dirs)
    return (
        f"prefix={prefix}\n"
        "exec_prefix=${prefix}\n"
        f"includedir={include_dir}\n"
        "\n"
        "Name: Python\n"
        "Description: Molt Python C API for source-recompiled extensions\n"
        f"Version: {target.short}\n"
        f"Cflags: {cflags}\n"
        "Libs:\n"
    )


def _meson_cross_text(
    *,
    target_plan: SourceExtensionTargetPlan,
    pkg_config_dir: str | Path,
    commands: Mapping[str, tuple[str, ...]],
    compiler_rt: str | Path | None,
    include_dirs: tuple[str | Path, ...],
) -> str:
    # These paths are serialized producer facts. Receipt verification may run
    # on another host, where Path.resolve() would change their meaning.
    binaries = "\n".join(
        f"{name} = {_meson_array(command)}"
        for name, command in sorted(commands.items())
    )
    properties = _source_extension_meson_cross_properties(target_plan)
    property_lines = "\n".join(
        f"{name} = {_meson_value(value)}" for name, value in sorted(properties.items())
    )
    include_flags = {
        role: "/I"
        if source_extension_compiler_dialect(commands[role])
        is SourceExtensionCompilerDialect.CLANG_CL
        else "-I"
        for role in ("c", "cpp")
        if role in commands
    }
    built_in_options = [
        f"pkg_config_path = {_meson_array([_meson_serialized_path(pkg_config_dir)])}",
        *(
            f"{role}_args = "
            + _meson_array(
                tuple(f"{flag}{_meson_serialized_path(path)}" for path in include_dirs)
            )
            for role, flag in include_flags.items()
        ),
    ]
    if target_plan.target_triple == "wasm32-wasip1":
        if compiler_rt is None:
            raise ValueError("WASI Meson cross file requires captured SDK compiler-rt")
        # The admitted SDK clang/clang++ commands own libc, CRT, compiler-rt
        # and the selected C++ default-library policy. Do not substitute Rust
        # archives or bypass that driver with -nodefaultlibs.
        built_in_options.extend(("c_link_args = []", "cpp_link_args = []"))
    elif target_plan.is_wasm:
        built_in_options.extend(
            (
                f"c_link_args = {_meson_array(('-nostdlib',))}",
                f"cpp_link_args = {_meson_array(('-nostdlib',))}",
            )
        )
    else:
        built_in_options.extend(("c_link_args = []", "cpp_link_args = []"))
    host_machine = _source_extension_meson_host_machine(target_plan)
    host_lines = "\n".join(
        f"{name} = {_meson_quote(value)}" for name, value in host_machine.items()
    )
    built_in_text = "\n".join(built_in_options)
    return (
        f"[binaries]\n{binaries}\n\n"
        f"[built-in options]\n{built_in_text}\n\n"
        f"[host_machine]\n{host_lines}\n\n"
        f"[properties]\n{property_lines}\n"
    )


def _meson_serialized_path(path: str | Path) -> str:
    return str(path).replace("\\", "/")


def _meson_native_text(*, commands: Mapping[str, tuple[str, ...]]) -> str:
    return (
        "[binaries]\n"
        + "\n".join(
            f"{role} = {_meson_array(command)}"
            for role, command in sorted(commands.items())
        )
        + "\n\n[built-in options]\nc_args = []\ncpp_args = []\n"
        "c_link_args = []\ncpp_link_args = []\n"
    )


def _materialize_source_extension_target_metadata(
    *,
    molt_root: Path,
    out_dir: Path,
    target_plan: SourceExtensionTargetPlan,
    python_version: str,
    abi_tier: str = DEFAULT_SOURCE_EXTENSION_ABI_TIER,
) -> tuple[_SourceExtensionTargetMetadata | None, list[str]]:
    environment = dict(os.environ)
    try:
        normalized_python_version = _normalize_source_extension_python_version(
            python_version
        )
    except ValueError as exc:
        return None, [str(exc)]
    try:
        toolchain = _resolve_source_extension_toolchain(
            target_plan, environment=environment
        )
    except (OSError, RuntimeError, ValueError) as exc:
        return None, [
            "source-extension target metadata requires a valid canonical "
            f"compiler/archive/symbol tool family: {exc}"
        ]
    try:
        return _materialize_source_extension_target_metadata_with_toolchain(
            molt_root=molt_root,
            out_dir=out_dir,
            target_plan=target_plan,
            python_version=normalized_python_version,
            abi_tier=abi_tier,
            toolchain=toolchain,
            environment=environment,
        )
    except (OSError, RuntimeError, ValueError) as exc:
        return None, [
            "source-extension target metadata validation/materialization failed "
            f"for {target_plan.target_triple}: {exc}"
        ]


def _materialize_source_extension_target_metadata_with_toolchain(
    *,
    molt_root: Path,
    out_dir: Path,
    target_plan: SourceExtensionTargetPlan,
    python_version: str,
    abi_tier: str,
    toolchain: _ResolvedSourceExtensionToolchain,
    environment: Mapping[str, str] | None = None,
) -> tuple[_SourceExtensionTargetMetadata | None, list[str]]:
    if toolchain.target_plan != target_plan:
        raise ValueError(
            "source-extension metadata toolchain differs from the requested target"
        )
    captured = validate_source_extension_link_inputs(
        toolchain.link_inputs.metadata(), target_triple=target_plan.target_triple
    )
    captured.verify_c_abi(toolchain.wasi_c_abi)
    if (
        toolchain.wasi_c_abi is not None
        and toolchain.wasi_sysroot != toolchain.wasi_c_abi.sysroot
    ):
        raise ValueError("source-extension sysroot differs from selected C ABI plan")
    resolved_target = target_plan.target_triple
    resolved_abi_tier = parse_source_extension_abi_tier(abi_tier)
    include_dirs = _source_extension_include_dirs_for_abi_tier(
        molt_root=molt_root,
        abi_tier=resolved_abi_tier,
        target=_parse_target_python_version(
            _normalize_source_extension_python_version(python_version)
        ),
    )
    missing_include_dirs = [path for path in include_dirs if not path.is_dir()]
    if missing_include_dirs:
        return None, [
            "source-extension ABI tier "
            f"{resolved_abi_tier} has missing include directories: "
            + ", ".join(str(path) for path in missing_include_dirs)
        ]
    resolved_out = out_dir.resolve()
    pkg_config_dir = resolved_out / "pkgconfig"
    python_pc = pkg_config_dir / "python3.pc"
    meson_cross = resolved_out / "meson.cross"
    meson_native = resolved_out / "meson.native"
    sidecar = resolved_out / "source-extension-target-metadata.json"
    python_header = _source_extension_python_header_for_abi_tier(
        molt_root=molt_root,
        abi_tier=resolved_abi_tier,
    )
    include_surface = _source_extension_include_surface(include_dirs)
    meson_cross_properties = _source_extension_meson_cross_properties(target_plan)
    materialized_commands = toolchain.commands
    compiler_rt = toolchain.link_inputs.compiler_rt
    if resolved_target == "wasm32-wasip1" and (
        compiler_rt is None or not compiler_rt.is_file()
    ):
        return None, [
            "WASI source-extension target metadata requires the selected SDK "
            "compiler-rt archive for Meson configure links"
        ]
    host_plan = resolve_source_extension_target_plan(admit_target("native"))
    if host_plan.target_triple == target_plan.target_triple:
        build_toolchain = toolchain
    else:
        # Build-machine generators cannot inherit the cross compiler or an
        # ambient CC/CXX (Meson otherwise discovers arbitrary GCC/cache tools).
        build_environment = ProcessEnvironment(
            os.environ if environment is None else environment
        ).without({"CC", "CXX", "MOLT_CROSS_CC", "MOLT_CROSS_CXX", "MOLT_WASM_CC"})
        build_toolchain = _resolve_source_extension_native_toolchain(
            host_plan, environment=build_environment
        )
    for machine, resolved in (("target", toolchain), ("build", build_toolchain)):
        missing = sorted({"c", "cpp", "ar", "nm"} - resolved.commands.keys())
        if missing:
            raise ValueError(
                f"Meson {machine}-machine metadata requires explicit tool roles: "
                + ", ".join(missing)
            )
    pkg_config_dir.mkdir(parents=True, exist_ok=True)
    python_pc.write_text(
        _python_pc_text(
            molt_root=molt_root.resolve(),
            abi_tier=resolved_abi_tier,
            python_version=python_version,
        ),
        encoding="utf-8",
    )
    meson_cross.write_bytes(
        _meson_cross_text(
            target_plan=target_plan,
            pkg_config_dir=pkg_config_dir,
            commands=toolchain.commands,
            compiler_rt=(compiler_rt.resolve() if compiler_rt is not None else None),
            include_dirs=include_dirs,
        ).encode("utf-8"),
    )
    meson_native.write_bytes(
        _meson_native_text(commands=build_toolchain.commands).encode("utf-8")
    )
    payload: dict[str, Any] = {
        "schema_version": SOURCE_EXTENSION_TARGET_METADATA_SCHEMA_VERSION,
        "kind": "molt-source-extension-target-metadata",
        "target_triple": resolved_target,
        "target": {
            "requested": target_name(target_plan.requested),
            "compiler_target_triple": target_plan.compiler_target_triple,
            "artifact_kind": target_plan.artifact_kind,
        },
        "python": {
            "implementation": "cpython",
            "version": python_version,
        },
        "abi": {
            "tier": resolved_abi_tier,
            "include_dirs": [str(path) for path in include_dirs],
            "python_header": str(python_header),
            "python_header_sha256": _sha256_file(python_header),
            "include_surface": include_surface,
        },
        "toolchain": {
            "compiler_kind": toolchain.compiler_kind,
            "tools": toolchain.tools.metadata(),
            "commands": {
                role: list(command)
                for role, command in sorted(materialized_commands.items())
            },
            "wasi_sysroot": str(toolchain.wasi_sysroot)
            if toolchain.wasi_sysroot is not None
            else None,
            "detail": toolchain.detail,
            "link_probe_archives": (
                {
                    "compiler_rt": {
                        "path": str(compiler_rt.resolve()),
                        "sha256": toolchain.link_inputs.sha256,
                    }
                }
                if compiler_rt is not None
                else {}
            ),
        },
        "build_toolchain": {
            "target_triple": host_plan.target_triple,
            "compiler_kind": build_toolchain.compiler_kind,
            "tools": build_toolchain.tools.metadata(),
            "commands": {
                role: list(command)
                for role, command in sorted(build_toolchain.commands.items())
            },
        },
        "meson_cross_properties": meson_cross_properties,
        "paths": {
            "out_dir": str(resolved_out),
            "pkg_config_dir": str(pkg_config_dir),
            "python_pc": str(python_pc),
            "meson_cross": str(meson_cross),
            "meson_native": str(meson_native),
            "sidecar": str(sidecar),
        },
        "env": {
            "PKG_CONFIG_PATH": str(pkg_config_dir),
            "PKG_CONFIG_LIBDIR": str(pkg_config_dir),
        },
        "digests": {
            "python_pc_sha256": _sha256_file(python_pc),
            "meson_cross_sha256": _sha256_file(meson_cross),
            "meson_native_sha256": _sha256_file(meson_native),
        },
    }
    encoded = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
    payload["digest"] = hashlib.sha256(encoded).hexdigest()
    sidecar.write_text(
        json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    return (
        _SourceExtensionTargetMetadata(
            target_triple=resolved_target,
            abi_tier=resolved_abi_tier,
            out_dir=resolved_out,
            pkg_config_dir=pkg_config_dir,
            python_pc=python_pc,
            meson_cross=meson_cross,
            meson_native=meson_native,
            sidecar=sidecar,
            digest=payload["digest"],
            payload=payload,
        ),
        [],
    )
