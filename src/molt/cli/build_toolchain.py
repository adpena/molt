"""Hidden ``internal-build-toolchain``: describe one toolchain to the Rust build.

``molt-backend --build`` compiles and links each program. It needs a compiler,
an SDK, a runtime and a link command, and none of them depends on the program.
This resident step provides them and writes one receipt. It compiles no program.

With the ``auto`` profile the program chooses the runtime. The first receipt then
holds the command that the compiler calls with the entries its program reaches.
"""

from __future__ import annotations

import hashlib
import json
import os
import sys
from collections.abc import Collection, Sequence
from pathlib import Path

from molt import input_report
from molt._python_release_generated import (
    CPYTHON_C_MODULES,
    CPYTHON_RELEASES,
    STDLIB_PREPATH_BY_TARGET,
)
from molt._runtime_feature_gates import (
    RUNTIME_SYMBOL_FEATURES,
    feature_for_symbol,
    runtime_symbol_available_on_target,
)
from molt.build_output_selection import BuildOutputSelection
from molt.build_products import BuildProducts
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
from molt.cli.command_record import (
    CommandRecording,
    compiler_product_roots,
    write_command_record,
)
from molt.cli.command_runtime import _resolve_timeout_env
from molt.cli.config_resolution import (
    AUTO_STDLIB_PROFILE,
    RUNTIME_STDLIB_PROFILE_TIERS,
    RuntimeStdlibProfile,
    StdlibProfile,
    _select_codegen_backend,
)
from molt.cli.module_registry import RUNTIME_BUILTIN_MODULES
from molt.cli.module_resolution import _runtime_owned_module_roots, _stdlib_root_path
from molt.cli.native_link_command import _build_native_link_plan
from molt.cli.native_link_tool_identity import native_link_tool_facts
from molt.cli.native_main_stub import _render_native_main_stub
from molt.cli.output import fail
from molt.cli.runtime_build import _initialize_runtime_artifact_state
from molt.cli.runtime_callable_symbols import (
    _stage_runtime_callable_symbols_for_native_codegen,
)
from molt.cli.runtime_features import profile_link_features
from molt.cli.rust_cpu_policy import resolve_rust_cpu_policy
from molt.compilation_target import native_target_spec, target_name
from molt.compiler_distribution import installed_compiler
from molt.durable_file_identity import StatToken
from molt.exact_json import canonical_json_sha256
from molt.file_publication import atomic_write_bytes
from molt.native_target import NativeArtifactKind, NativeTargetSpec
from molt.source_root import compiler_source_root
from molt.stdlib_sources import upstream_lib
from molt.target_python import _parse_target_python_version, extension_suffixes
from molt.toolchain_identity import executable_content_identity

_COMMAND = "internal-build-toolchain"


def _capability_policy(capabilities: str | None) -> ResolvedRuntimePolicy:
    if not capabilities:
        return resolve_runtime_policy_from_env(os.environ)
    # The text names a file only when one exists there.
    input_report.report_probe(Path(capabilities).absolute())
    parsed = parse_capability_input(capabilities)
    if parsed.errors:
        raise ValueError("invalid capabilities: " + ", ".join(parsed.errors))
    tier = os.environ.get("MOLT_CAPABILITY_TIER", DEFAULT_CAPABILITY_TIER)
    return CapabilityManifest().resolve(parsed.policy, tier=tier.strip().casefold())


def _sdk(python_version: str, target: NativeTargetSpec) -> dict[str, object]:
    target_python = _parse_target_python_version(python_version)
    release = ".".join(map(str, CPYTHON_RELEASES[target_python.short][:3]))
    input_report.report_probe(compiler_source_root() / "src/molt/stdlib")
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


def _profile_ladder(
    target: NativeTargetSpec,
) -> list[tuple[RuntimeStdlibProfile, frozenset[str]]]:
    """Each profile with its features. A larger one has all of a smaller one."""
    ladder = [
        (tier, profile_link_features(tier, target=target))
        for tier in RUNTIME_STDLIB_PROFILE_TIERS
    ]
    for (small, less), (large, more) in zip(ladder, ladder[1:]):
        if not less <= more:
            raise ValueError(
                f"stdlib profiles {small} and {large} do not compare, so no least "
                f"profile exists: {large} has no {', '.join(sorted(less - more))}"
            )
    return ladder


def _chosen_profile(
    entries: Collection[str], target: NativeTargetSpec
) -> RuntimeStdlibProfile:
    """The least profile with every feature that some profile can provide.

    An entry that no profile provides chooses nothing. The compiler checks its
    entries against the product and refuses the program with the cause.
    """
    ladder = _profile_ladder(target)
    required = {feature_for_symbol(symbol) for symbol in entries} & ladder[-1][1]
    return next(tier for tier, features in ladder if required <= features)


def _least_profiles(
    profile: RuntimeStdlibProfile, target: NativeTargetSpec
) -> dict[str, RuntimeStdlibProfile]:
    """Each entry that ``profile`` lacks, with the least profile that has it."""
    ladder = _profile_ladder(target)
    held = dict(ladder)[profile]
    least = {
        feature: tier for tier, features in reversed(ladder) for feature in features
    }
    return {
        symbol: least[feature]
        for symbol, feature in RUNTIME_SYMBOL_FEATURES.items()
        if feature not in held
        and feature in least
        and runtime_symbol_available_on_target(symbol, target=target)
    }


def write_build_toolchain(
    *,
    outputs: Sequence[Path],
    stdlib_profile: StdlibProfile,
    python_version: str,
    capabilities: Sequence[str] | None,
    entries: Path | None,
    main_stub: Path | None,
    recording: CommandRecording | None = None,
) -> int:
    """Write one receipt for each capability set, at the output in its place.

    The capabilities change only the C main stub, so every receipt has the same
    compiler, SDK and runtime. The files that a receipt names lie beside it.

    A step that the launcher started writes the record of what it read, with the
    receipts and each file that they name as its products. The launcher then
    answers an equal request with no Python.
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
        stubs = [
            main_stub.read_bytes()
            if main_stub is not None
            else _render_native_main_stub(
                resolved_capability_policy=_capability_policy(entry)
            ).encode()
            for entry in capabilities or [None] * len(outputs)
        ]
        spec = native_target_spec(target)
        if entries is not None:
            stdlib_profile = _chosen_profile(json.loads(entries.read_bytes()), spec)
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
    if not compiler or compiler.binary is None:
        return fail(compiler.message, False, command=_COMMAND)
    # Each file of the receipts, as it was before this step read its content.
    published = {compiler.binary: input_report.stat_token(compiler.binary)}
    try:
        compiler_content = executable_content_identity(
            compiler.binary,
            label="build compiler",
            observed=compiler.binary_observation,
        )
    except (OSError, ValueError) as exc:
        return fail(str(exc), False, command=_COMMAND)

    version = CPYTHON_RELEASES[_parse_target_python_version(python_version).short]
    receipt: dict[str, object] = {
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
        "identity": {
            "selected_profiles": {
                "backend": "llvm" if codegen_backend == "llvm" else target_name(target),
                "target": target_name(target),
                "guest_profile": "dev",
                "compiler_profile": backend_cargo_profile,
                "runtime_profile": runtime_cargo_profile,
            },
            "compiler": {
                "path": str(compiler.binary),
                "identity": compiler_content,
            },
        },
    }
    written = []
    for output, stub in zip(outputs, stubs, strict=True):
        output = output.resolve()
        output.parent.mkdir(parents=True, exist_ok=True)
        path = output.with_name(output.name + ".main.c")
        _publish(published, path, stub)
        written.append((output, path))

    if stdlib_profile == AUTO_STDLIB_PROFILE:
        command = [sys.executable, "-P", "-m", "molt.cli", _COMMAND]
        command += ["--stdlib-profile", AUTO_STDLIB_PROFILE]
        command += ["--python-version", python_version]
        for output, stub_path in written:
            choose = [*command, "--main-stub", str(stub_path)]
            _write_receipt(published, output, receipt, {"choose": choose})
        return _record(recording, written[0][0], published)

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
    input_report.report_probe(binding.runtime_lib)
    for product in (binding.archive, binding.callable_symbols):
        published[product.path] = product.stat_token()
    callables = {
        "path": str(binding.callable_symbols.path),
        "sha256": binding.callable_symbols.sha256,
    }

    for (output, stub_path), stub in zip(written, stubs, strict=True):
        program = output.with_name(output.name + ".program")
        program_object = output.with_name(output.name + ".program.o")
        try:
            least_profiles = _least_profiles(stdlib_profile, spec)
            plan = _build_native_link_plan(
                output_obj=program_object,
                output_kind=NativeArtifactKind.OBJECT,
                stub_path=stub_path,
                runtime_lib=binding.runtime_lib,
                output_binary=program,
                target=spec,
                sysroot_path=None,
                profile="dev",
                runtime_build_identity=binding.build_identity,
                runtime_codegen_binding=binding,
            )
            tools = native_link_tool_facts(plan)
            driver = next(tool["path"] for tool in tools if tool["role"] == "driver")
            if driver is None:
                raise ValueError(f"the link driver {plan.command[0]} is not found")
            linker = Path(str(driver))
            linker_content = executable_content_identity(linker, label="build linker")
        except (OSError, RuntimeError, ValueError) as exc:
            return fail(str(exc), False, command=_COMMAND)
        command = [str(part) for part in plan.command]
        # The same command by content: a path of this receipt selects nothing.
        content = {
            str(program_object): "object",
            str(program): "executable",
            str(stub_path): hashlib.sha256(stub).hexdigest(),
            str(binding.runtime_lib): binding.archive.sha256,
        }
        linked = [content.get(part, part) for part in command[1:]]
        for sidecar in plan.sidecars:
            # The planned names are fixed, and two receipts can share a directory.
            path = output.with_name(f"{output.name}.{sidecar.role}")
            _publish(published, path, sidecar.content)
            command[sidecar.command_index] = f"{sidecar.operand_prefix}{path}"
            digest = hashlib.sha256(sidecar.content).hexdigest()
            linked[sidecar.command_index - 1] = f"{sidecar.operand_prefix}{digest}"
        for place in (program_object, program):
            if str(place) not in command:
                return fail(
                    f"the link command does not name {place}", False, command=_COMMAND
                )
        product = {
            "callables": callables,
            "link": {
                "command": command,
                "object": str(program_object),
                "executable": str(program),
                "sha256": canonical_json_sha256(
                    [linked, [[tool["role"], tool["sha256"]] for tool in tools]]
                ),
            },
            "least_profiles": least_profiles,
            "identity": {
                "target_triple": binding.build_identity.effective_target,
                "runtime": {
                    "path": str(binding.archive.path),
                    "identity": binding.archive.content_record(),
                    "runtime_features": list(binding.build_identity.runtime_features),
                },
                "linker": {"path": str(linker), "identity": linker_content},
            },
        }
        _write_receipt(published, output, receipt, {"product": product})
    return _record(recording, written[0][0], published)


def _publish(
    published: dict[Path, StatToken | None], path: Path, content: bytes
) -> None:
    atomic_write_bytes(path, content)
    published[path] = input_report.stat_token(path)


def _write_receipt(
    published: dict[Path, StatToken | None],
    output: Path,
    receipt: dict[str, object],
    runtime: dict[str, object],
) -> None:
    _publish(published, output, json.dumps({**receipt, "runtime": runtime}).encode())


def _record(
    recording: CommandRecording | None,
    output: Path,
    published: dict[Path, StatToken | None],
) -> int:
    """Record a successful step. A record never fails the step it describes."""
    if recording is None:
        return 0
    refusal = recording.refusal
    if recording.ledger is not None:
        try:
            recording.ledger.products = BuildProducts.from_payload(
                input_report.report_build_products(
                    str(output),
                    {str(path): str(path) for path in published},
                    publication_tokens={
                        path: token for path, token in published.items() if token
                    },
                )
            )
            recording.close_inputs()
            refusal = write_command_record(
                recording.path,
                recording.key,
                recording.ledger,
                output=BuildOutputSelection.capture(
                    str(output), output, out_dir=None, project_root=output.parent
                ),
                product_roots=compiler_product_roots(compiler_source_root()),
                published_outputs=tuple(published),
            )
        except (OSError, RuntimeError, ValueError) as error:
            refusal = str(error)
    if refusal is not None:
        print(f"Toolchain record not written: {refusal}", file=sys.stderr)
    return 0
