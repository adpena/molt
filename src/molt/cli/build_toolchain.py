"""Hidden ``internal-build-toolchain``: describe one toolchain to the Rust build.

``molt-backend --build`` compiles and links each program. It needs a compiler,
an SDK, a runtime and a link command, and none of them depends on the program.
This resident step provides them and writes one receipt. It compiles no program.
"""

from __future__ import annotations

import json
import os
from collections.abc import Sequence
from pathlib import Path

from molt._python_release_generated import (
    CPYTHON_C_MODULES,
    CPYTHON_RELEASES,
    STDLIB_PREPATH_BY_TARGET,
)
from molt.capability_manifest import (
    DEFAULT_CAPABILITY_TIER,
    CapabilityManifest,
    ResolvedRuntimePolicy,
    resolve_runtime_policy_from_env,
)
from molt.capability_policy import parse_capability_input
from molt.cli import backend_compile as _backend_compile
from molt.cli.build_inputs import (
    _resolve_backend_compiler_profile,
    _target_sys_platform,
)
from molt.cli.cargo_profiles import _resolve_cargo_profile_name
from molt.cli.command_runtime import _resolve_timeout_env
from molt.cli.config_resolution import (
    RuntimeStdlibProfile,
    _select_codegen_backend,
)
from molt.cli.module_registry import RUNTIME_BUILTIN_MODULES
from molt.cli.module_resolution import _runtime_owned_module_roots, _stdlib_root_path
from molt.cli.native_link_command import _build_native_link_plan
from molt.cli.native_main_stub import _render_native_main_stub
from molt.cli.output import fail
from molt.cli.runtime_build import _initialize_runtime_artifact_state
from molt.cli.runtime_callable_symbols import (
    _stage_runtime_callable_symbols_for_native_codegen,
)
from molt.cli.rust_cpu_policy import resolve_rust_cpu_policy
from molt.compilation_target import native_target_spec
from molt.compiler_distribution import installed_compiler
from molt.file_publication import atomic_write_bytes
from molt.native_target import NativeArtifactKind, NativeTargetSpec
from molt.source_root import compiler_source_root
from molt.stdlib_sources import upstream_lib
from molt.target_python import _parse_target_python_version, extension_suffixes

_COMMAND = "internal-build-toolchain"


def _capability_policy(capabilities: str | None) -> ResolvedRuntimePolicy:
    if not capabilities:
        return resolve_runtime_policy_from_env(os.environ)
    parsed = parse_capability_input(capabilities)
    if parsed.errors:
        raise ValueError("invalid capabilities: " + ", ".join(parsed.errors))
    tier = os.environ.get("MOLT_CAPABILITY_TIER", DEFAULT_CAPABILITY_TIER)
    return CapabilityManifest().resolve(parsed.policy, tier=tier.strip().casefold())


def _sdk(python_version: str, target: NativeTargetSpec) -> dict[str, object]:
    target_python = _parse_target_python_version(python_version)
    release = ".".join(map(str, CPYTHON_RELEASES[target_python.short][:3]))
    stdlib = _stdlib_root_path().resolve()
    sources = stdlib.parent.parent
    installed = installed_compiler(compiler_source_root())
    members = None
    if installed is not None:
        prefix = stdlib.relative_to(installed.source_root.resolve()).as_posix() + "/"
        members = [
            {
                "relative_path": entry["path"].removeprefix(prefix),
                "sha256": list(bytes.fromhex(entry["sha256"])),
            }
            for entry in installed.files
            if entry["path"].startswith(prefix)
        ]
    return {
        "stdlib": str(stdlib),
        "alias": "molt.stdlib",
        "upstream": str(upstream_lib(compiler_source_root(), release)),
        "upstream_release": release,
        "members": members,
        "search": {
            "stdlib_modules": sorted(
                {
                    *STDLIB_PREPATH_BY_TARGET[target_python.short],
                    *RUNTIME_BUILTIN_MODULES,
                    "_intrinsics",
                    "test",
                }
            ),
            "extension_modules": sorted(CPYTHON_C_MODULES[target_python.short]),
            "extension_suffixes": extension_suffixes(target_python, target),
            "toolchain_package": "molt",
            "guest_sources": [
                ".".join(root.relative_to(sources).with_suffix("").parts)
                for root in _runtime_owned_module_roots(stdlib)
            ],
            "regression_package": "test",
            "regression_data": "test.tokenizedata",
            "use_checkout_tests": bool(os.environ.get("MOLT_REGRTEST_CPYTHON_DIR")),
        },
    }


def write_build_toolchain(
    *,
    outputs: Sequence[Path],
    stdlib_profile: RuntimeStdlibProfile,
    python_version: str,
    capabilities: Sequence[str] | None,
) -> int:
    """Write one receipt for each capability set, at the output in its place.

    The capabilities change only the C main stub, so every receipt has the same
    compiler, SDK and runtime. The files that a receipt names lie beside it.
    """
    if capabilities is not None and len(capabilities) != len(outputs):
        return fail(
            f"{len(outputs)} outputs need as many capability sets, not "
            f"{len(capabilities)}",
            False,
            command=_COMMAND,
        )
    molt_root = compiler_source_root()
    target, codegen_backend, error = _select_codegen_backend(
        "native", "auto", build_profile="dev"
    )
    _, backend_cargo_profile, backend_error = _resolve_backend_compiler_profile()
    runtime_cargo_profile, runtime_error = _resolve_cargo_profile_name("dev")
    cargo_timeout, timeout_error = _resolve_timeout_env("MOLT_CARGO_TIMEOUT")
    error = error or backend_error or runtime_error or timeout_error
    if error is not None:
        return fail(error, False, command=_COMMAND)
    try:
        policies = [
            _capability_policy(entry) for entry in capabilities or [None] * len(outputs)
        ]
        spec = native_target_spec(target)
        sdk = _sdk(python_version, spec)
        rust_cpu, _warning = resolve_rust_cpu_policy(target, os.environ)
    except (OSError, RuntimeError, ValueError) as exc:
        return fail(str(exc), False, command=_COMMAND)

    compiler = _backend_compile._ensure_selected_backend_binary(
        _backend_compile._select_backend_binary(
            molt_root=molt_root,
            backend_cargo_profile=backend_cargo_profile,
            is_wasm=False,
            codegen_backend=codegen_backend,
            rust_cpu=rust_cpu,
        ),
        molt_root=molt_root,
        cargo_timeout=cargo_timeout,
        json_output=False,
    )
    if not compiler:
        return fail(compiler.message, False, command=_COMMAND)

    state = _initialize_runtime_artifact_state(
        is_wasm=False,
        emit_mode="bin",
        molt_root=molt_root,
        runtime_cargo_profile=runtime_cargo_profile,
        target_triple=spec.cargo_target,
        stdlib_profile=stdlib_profile,
        rust_cpu=rust_cpu,
    )
    _, failure = _stage_runtime_callable_symbols_for_native_codegen(
        state,
        target_triple=spec.cargo_target,
        json_output=False,
        runtime_cargo_profile=runtime_cargo_profile,
        molt_root=molt_root,
        cargo_timeout=cargo_timeout,
        stdlib_profile=stdlib_profile,
    )
    if failure is not None:
        return failure
    binding = state.native_runtime_codegen_binding
    assert binding is not None

    version = CPYTHON_RELEASES[_parse_target_python_version(python_version).short]
    for output, policy in zip(outputs, policies, strict=True):
        output = output.resolve()
        output.parent.mkdir(parents=True, exist_ok=True)
        stub = output.with_name(output.name + ".main.c")
        program = output.with_name(output.name + ".program")
        program_object = output.with_name(output.name + ".program.o")
        atomic_write_bytes(
            stub, _render_native_main_stub(resolved_capability_policy=policy).encode()
        )
        try:
            plan = _build_native_link_plan(
                output_obj=program_object,
                output_kind=NativeArtifactKind.OBJECT,
                stub_path=stub,
                runtime_lib=binding.runtime_lib,
                output_binary=program,
                target=spec,
                sysroot_path=None,
                profile="dev",
                runtime_build_identity=binding.build_identity,
                runtime_codegen_binding=binding,
            )
        except (OSError, RuntimeError, ValueError) as exc:
            return fail(str(exc), False, command=_COMMAND)
        command = [str(part) for part in plan.command]
        for sidecar in plan.sidecars:
            # The planned names are fixed, and two receipts can share a directory.
            path = output.with_name(f"{output.name}.{sidecar.role}")
            atomic_write_bytes(path, sidecar.content)
            command[sidecar.command_index] = f"{sidecar.operand_prefix}{path}"
        for place in (program_object, program):
            if str(place) not in command:
                return fail(
                    f"the link command does not name {place}", False, command=_COMMAND
                )
        receipt = {
            "compiler": str(compiler.binary),
            "stdlib_profile": stdlib_profile,
            "python": {
                "minor": version[1],
                "micro": version[2],
                "release": version[3],
                "serial": version[4],
                "sys_platform": _target_sys_platform(target),
            },
            "sdk": sdk,
            "runtime_callables": {
                "path": str(binding.callable_symbols.path),
                "sha256": binding.callable_symbols.sha256,
            },
            "link": {
                "command": command,
                "object": str(program_object),
                "executable": str(program),
            },
        }
        atomic_write_bytes(output, json.dumps(receipt).encode())
    return 0
