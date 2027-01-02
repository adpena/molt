"""Hidden ``internal-build-toolchain``: describe one toolchain to the Rust build.

``molt-backend --build`` compiles and links each program. It needs a compiler,
an SDK, a runtime and a link command, and none of them depends on the program.
This resident step provides them and writes one receipt. It compiles no program.

The receipt also names the directory of the compiled libraries: each module of a
pinned Lib and of the SDK, compiled once, which programs link. It lies in the
compile cache, so a compiler that nobody can write beside has libraries too. A
build makes the library of its Python when the cache has none. This step has the
compiler make that of the default Python before any program waits for it.

The build profile (``dev`` or ``release``) selects the code generator, the runtime
and the link together. It is a fact of the receipt, so nothing after this step
selects one of them again.

With the ``auto`` stdlib profile the program chooses the runtime. The receipt then
holds each runtime that exists, with its link. For another one it holds the command
that builds it, which the compiler calls with the profile that its program needs.
"""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
from collections.abc import Callable, Sequence
from pathlib import Path

from msgspec.structs import asdict

from molt import build_record, input_report
from molt._python_release_generated import CPYTHON_C_MODULES, STDLIB_PREPATH_BY_TARGET
from molt._runtime_feature_gates import (
    RUNTIME_SYMBOL_FEATURES,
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
from molt.capability_policy import (
    CapabilityFile,
    CapabilityInput,
    parse_capability_input,
)
from molt.cli import backend_compile as _backend_compile
from molt.cli.build_request import BuildProfile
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
from molt.cli.command_runtime import _resolve_timeout_env, _run_completed_command
from molt.cli.config_resolution import (
    AUTO_STDLIB_PROFILE,
    RUNTIME_STDLIB_PROFILE_TIERS,
    RuntimeStdlibProfile,
    StdlibProfile,
    _select_codegen_backend,
)
from molt.cli.dependency_files import parse_make_depfile
from molt.cli.installed_runtime_contract import InstalledRuntimeError
from molt.cli.module_registry import RUNTIME_BUILTIN_MODULES
from molt.cli.module_resolution import _runtime_owned_module_roots, _stdlib_root_path
from molt.cli.native_link_command import _build_native_link_plan
from molt.cli.native_link_plan import native_link_read_list
from molt.cli.native_link_tool_identity import native_link_tool_facts
from molt.cli.native_main_stub import _render_native_main_stub
from molt.cli.output import CliFailure, fail
from molt.cli.runtime_build import _initialize_runtime_artifact_state
from molt.cli.runtime_callable_symbols import (
    _stage_runtime_callable_symbols_for_native_codegen,
)
from molt.cli.runtime_cargo_plan import RuntimeCargoPlan
from molt.cli.runtime_features import profile_link_features
from molt.cli.runtime_native_codegen import NativeRuntimeCodegenBinding
from molt.cli.rust_cpu_policy import resolve_rust_cpu_policy
from molt.cli.stdlib_c_archive import (
    ensure_stdlib_c_archive,
    pinned_c_modules,
    pinned_c_plan,
)
from molt.cli.wrapper_build import _build_driver
from molt.compilation_target import Target, native_target_spec, target_name
from molt.compiler_distribution import installed_compiler
from molt.default_paths import compiled_library_root
from molt.durable_file_identity import StatToken
from molt.exact_json import canonical_json_sha256
from molt.file_publication import atomic_write_bytes
from molt.native_target import NativeArtifactKind, NativeTargetSpec
from molt.source_root import compiler_source_root
from molt.stdlib_sources import upstream_lib
from molt.target_python import (
    TargetPythonVersion,
    _DEFAULT_TARGET_PYTHON_VERSION,
    _SUPPORTED_TARGET_PYTHON_VERSIONS,
)
from molt.temporary_artifacts import OwnedTemporaryDirectory
from molt.toolchain_identity import executable_content_identity

_COMMAND = "internal-build-toolchain"

# The status of a step whose capabilities are the cause. The compiler reads it by
# the same name, and answers with a refusal and not with a fault.
REFUSED_CAPABILITIES = 3


class _CapabilityInputError(ValueError):
    pass


def _capability_policy(
    capabilities: CapabilityInput | CapabilityFile | None,
) -> ResolvedRuntimePolicy:
    # An empty text is a set that names nothing. An empty list allows nothing.
    if capabilities is None or capabilities == "":
        return resolve_runtime_policy_from_env(os.environ)
    if isinstance(capabilities, str):
        # The text names a file only when one exists there.
        input_report.report_probe(Path(capabilities).absolute())
    parsed = parse_capability_input(capabilities)
    if parsed.unread is not None:
        raise parsed.unread
    if parsed.errors:
        raise _CapabilityInputError("invalid capabilities: " + ", ".join(parsed.errors))
    tier = os.environ.get("MOLT_CAPABILITY_TIER", DEFAULT_CAPABILITY_TIER)
    return CapabilityManifest().resolve(parsed.policy, tier=tier.strip().casefold())


def _sdk(stdlib: Path) -> dict[str, object]:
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
    return {"stdlib": str(stdlib), "alias": "molt.stdlib", "members": members}


def extension_suffixes(
    python: TargetPythonVersion, target: NativeTargetSpec
) -> tuple[str, ...]:
    """``importlib.machinery.EXTENSION_SUFFIXES`` of the target interpreter.

    The compiler's own interpreter is another release, so it cannot answer.
    """
    version = f"{python.major}{python.minor}"
    match target.os, target.arch:
        case "windows", "x86_64" | "aarch64" as arch:
            platform = "win_amd64" if arch == "x86_64" else "win_arm64"
            return (f".cp{version}-{platform}.pyd", ".pyd")
        case "macos", _:
            platform = "darwin"
        case "linux", arch:
            libc = "musl" if target.triple.endswith("musl") else "gnu"
            platform = f"{arch}-linux-{libc}"
        case other, _:
            raise ValueError(f"no CPython extension suffixes are known for {other}")
    stable = (
        (f".abi3-{platform}.so", ".abi3.so", f".abi3t-{platform}.so", ".abi3t.so")
        if python.feature_version >= (3, 15)
        else (".abi3.so",)
    )
    return (f".cpython-{version}-{platform}.so", *stable, ".so")


def _pythons(
    stdlib: Path, target: NativeTargetSpec, sys_platform: str
) -> list[dict[str, object]]:
    """Each Python that a program can name: the default, then from the newest."""
    pythons = sorted(
        _SUPPORTED_TARGET_PYTHON_VERSIONS,
        key=lambda python: (python == _DEFAULT_TARGET_PYTHON_VERSION, python.minor),
        reverse=True,
    )
    guest_sources = [
        ".".join(root.relative_to(stdlib.parent.parent).with_suffix("").parts)
        for root in _runtime_owned_module_roots(stdlib)
    ]
    rows: list[dict[str, object]] = []
    for python in pythons:
        try:
            release = f"{python.short}.{python.micro}"
            upstream = str(upstream_lib(compiler_source_root(), release))
        except RuntimeError:
            # Not installed. The compiler refuses only a program that needs it.
            upstream = None
        search = {
            "stdlib_modules": sorted(
                {
                    *STDLIB_PREPATH_BY_TARGET[python.short],
                    *RUNTIME_BUILTIN_MODULES,
                    "_intrinsics",
                    "test",
                }
            ),
            "extension_modules": sorted(CPYTHON_C_MODULES[python.short]),
            "extension_suffixes": extension_suffixes(python, target),
            "toolchain_package": "molt",
            "guest_sources": guest_sources,
            "regression_package": "test",
            "regression_data": "test.tokenizedata",
            "use_checkout_tests": bool(os.environ.get("MOLT_REGRTEST_CPYTHON_DIR")),
        }
        rows.append(
            {
                "minor": python.minor,
                "micro": python.micro,
                "release": python.release,
                "serial": python.serial,
                "sys_platform": sys_platform,
                "upstream": upstream,
                "search": search,
            }
        )
    return rows


def _c_modules(
    python: TargetPythonVersion,
    target: Target,
    *,
    codegen_backend: str,
    cargo_profile: str,
    cargo_timeout: float | None,
    published: dict[Path, StatToken | None],
) -> dict[str, object] | None:
    """The modules of ``python`` that CPython implements in C and that this cell
    compiles from the pinned text, with the archive of their objects.

    None: there are none, which is known before any build starts. The release
    has none, no run has proved the cell, or this Molt is an installation, which
    has no C archive and no source to make one. A build that fails is no such
    fact. It raises, and the step then records nothing.
    """
    if installed_compiler(compiler_source_root()) is not None:
        return None
    index = pinned_c_modules(
        target, python, emit="bin", linked=False, backend=codegen_backend
    )
    plan = pinned_c_plan(index, index.c_modules) if index is not None else None
    if index is None or plan is None:
        return None
    (archive,) = ensure_stdlib_c_archive(
        plan,
        project_root=compiler_source_root(),
        target=target,
        cargo_profile=cargo_profile,
        cargo_timeout=cargo_timeout,
        json_output=False,
    ).requirements.inputs
    path = Path(archive.path)
    # The token and the digest are of one open file. A later change of the file
    # has another token, so the record of this step is then out of date.
    with path.open("rb") as file:
        published[path] = input_report.stat_token(path, os.fstat(file.fileno()))
        sha256 = hashlib.file_digest(file, "sha256").hexdigest()
    if sha256 != archive.sha256:
        raise RuntimeError(
            f"the archive of the C modules changed during the step: {path}"
        )
    return {
        "pins": list(bytes.fromhex(plan.digest)),
        "modules": {
            name: list(index.c_modules[name].runtime_imports) for name in plan.modules
        },
        "archive": {"path": archive.path, "sha256": sha256},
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


def _least_profiles(target: NativeTargetSpec) -> dict[str, RuntimeStdlibProfile]:
    """Each entry that depends on the profile, with the least one that has it."""
    least = {
        feature: tier
        for tier, features in reversed(_profile_ladder(target))
        for feature in features
    }
    return {
        symbol: least[feature]
        for symbol, feature in RUNTIME_SYMBOL_FEATURES.items()
        if feature in least
        and runtime_symbol_available_on_target(symbol, target=target)
    }


def _library(compiler: Path, request: dict[str, object], timeout: float | None) -> None:
    """Have the compiler make the library of ``request``, unless the cache has it.

    Raises ``RuntimeError`` with the compiler's own messages.
    """
    try:
        result = _run_completed_command(
            [str(compiler), "--library"],
            env=None,
            cwd=None,
            capture_output=True,
            memory_guard_prefix="MOLT_BUILD",
            input=json.dumps(request),
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as exc:
        raise RuntimeError(
            f"the compiler made no library in {exc.timeout:.0f} s (MOLT_CARGO_TIMEOUT)"
        ) from exc
    if result.returncode != 0:
        raise RuntimeError(f"the compiler made no library: {result.stderr.rstrip()}")


def write_build_toolchain(
    *,
    outputs: Sequence[Path],
    build_profile: BuildProfile,
    stdlib_profile: StdlibProfile,
    capabilities: Sequence[CapabilityInput | CapabilityFile] | None,
    main_stub: Path | None,
    hides_source_lines: bool,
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
        "native", "auto", build_profile=build_profile
    )
    _, backend_cargo_profile, backend_error = _resolve_backend_compiler_profile()
    runtime_cargo_profile, runtime_error = _resolve_cargo_profile_name(build_profile)
    cargo_timeout, timeout_error = _resolve_timeout_env("MOLT_CARGO_TIMEOUT")
    error = error or backend_error or runtime_error or timeout_error
    if error is not None:
        return fail(error, False, command=_COMMAND)
    try:
        # Each C main, and whether its capabilities hide the program's source lines.
        stubs: list[tuple[bytes, bool]] = []
        for entry in capabilities or [None] * len(outputs):
            if main_stub is not None:
                stubs.append((main_stub.read_bytes(), hides_source_lines))
                continue
            policy = _capability_policy(entry)
            stub = _render_native_main_stub(
                resolved_capability_policy=policy, source_digests=None
            )
            stubs.append((stub.encode(), policy.denies_source_lines))
        spec = native_target_spec(target)
        input_report.report_probe(compiler_source_root() / "src/molt/stdlib")
        stdlib = _stdlib_root_path().resolve()
        sdk = _sdk(stdlib)
        pythons = _pythons(stdlib, spec, _target_sys_platform(target))
        least_profiles = _least_profiles(spec)
        rust_cpu, _warning = resolve_rust_cpu_policy(target, os.environ)
    except _CapabilityInputError as exc:
        return fail(str(exc), False, REFUSED_CAPABILITIES, command=_COMMAND)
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
    token = input_report.stat_token(compiler.binary)
    published = {compiler.binary: token}
    generation = asdict(build_record._wire_token(token)) if token else None
    try:
        compiler_content = executable_content_identity(
            compiler.binary,
            label="build compiler",
            observed=compiler.binary_observation,
        )
    except (OSError, ValueError) as exc:
        return fail(str(exc), False, command=_COMMAND)

    # A build adds the rows of this record to its own.
    record = (
        {"record_path": str(recording.path), "key": list(recording.key)}
        if recording is not None and recording.ledger is not None
        else None
    )
    identity: dict[str, object] = {
        "selected_profiles": {
            "backend": "llvm" if codegen_backend == "llvm" else target_name(target),
            "target": target_name(target),
            "guest_profile": build_profile,
            "compiler_profile": backend_cargo_profile,
            "runtime_profile": runtime_cargo_profile,
        },
        "compiler": {
            "path": str(compiler.binary),
            "identity": compiler_content,
        },
    }
    try:
        for python in _SUPPORTED_TARGET_PYTHON_VERSIONS:
            row = next(row for row in pythons if row["minor"] == python.minor)
            # The compiler refuses a Python whose sources are not installed.
            row["c_modules"] = row["upstream"] and _c_modules(
                python,
                target,
                codegen_backend=codegen_backend,
                cargo_profile=runtime_cargo_profile,
                cargo_timeout=cargo_timeout,
                published=published,
            )
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
        return fail(str(exc), False, command=_COMMAND)
    library_store = str(compiled_library_root(molt_root))
    # The compiler that asks for a runtime has its library already.
    if main_stub is None and pythons[0]["upstream"]:
        request: dict[str, object] = {
            "identity": identity,
            "compiler_generation": generation,
            "python": pythons[0],
            "sdk": sdk,
            "library_store": library_store,
        }
        try:
            _library(compiler.binary, request, cargo_timeout)
        except (OSError, RuntimeError, subprocess.SubprocessError) as exc:
            return fail(str(exc), False, command=_COMMAND)
    receipt: dict[str, object] = {
        "record": record,
        "compiler_generation": generation,
        "stdlib_profile": stdlib_profile,
        "pythons": pythons,
        "sdk": sdk,
        "library_store": library_store,
        "least_profiles": least_profiles,
        "identity": identity,
    }
    written = []
    for output, (stub, _hides) in zip(outputs, stubs, strict=True):
        output = output.resolve()
        output.parent.mkdir(parents=True, exist_ok=True)
        path = output.with_name(output.name + ".main.c")
        _publish(published, path, stub)
        written.append((output, path))

    def runtime(
        profile: RuntimeStdlibProfile, *, build: bool
    ) -> NativeRuntimeCodegenBinding | CliFailure:
        state = _initialize_runtime_artifact_state(
            is_wasm=False,
            emit_mode="bin",
            molt_root=molt_root,
            runtime_cargo_profile=runtime_cargo_profile,
            target_triple=spec.cargo_target,
            stdlib_profile=profile,
            rust_cpu=rust_cpu,
        )
        _, failure = _stage_runtime_callable_symbols_for_native_codegen(
            state,
            target_triple=spec.cargo_target,
            json_output=False,
            runtime_cargo_profile=runtime_cargo_profile,
            molt_root=molt_root,
            cargo_timeout=cargo_timeout,
            stdlib_profile=profile,
            prepare_runtime_build=None if build else _not_built,
        )
        if failure is not None:
            return failure
        binding = state.native_runtime_codegen_binding
        assert binding is not None
        input_report.report_probe(binding.runtime_lib)
        for product in (binding.archive, binding.callable_symbols):
            published[product.path] = product.stat_token()
        return binding

    def product(
        base: Path,
        stub_path: Path,
        stub: bytes,
        hides: bool,
        binding: NativeRuntimeCodegenBinding,
    ) -> dict[str, object]:
        """The runtime and its link. The files of the link lie at ``base``."""
        program = base.with_name(base.name + ".program")
        program_object = base.with_name(base.name + ".program.o")
        plan = _build_native_link_plan(
            output_obj=program_object,
            output_kind=NativeArtifactKind.OBJECT,
            stub_path=stub_path,
            runtime_lib=binding.runtime_lib,
            output_binary=program,
            target=spec,
            sysroot_path=None,
            profile=build_profile,
            runtime_build_identity=binding.build_identity,
            runtime_codegen_binding=binding,
        )
        tools = native_link_tool_facts(plan)
        driver = next(tool["path"] for tool in tools if tool["role"] == "driver")
        if driver is None:
            raise ValueError(f"the link driver {plan.command[0]} is not found")
        linker = Path(str(driver))
        linker_content = executable_content_identity(linker, label="build linker")
        command = [str(part) for part in plan.command]
        # The program's `main` is the same for each program of this receipt.
        main_object = stub_path.with_name(stub_path.name + ".o")
        if main_object not in published:
            driver_arguments = command[: command.index(str(stub_path))]
            _publish(
                published,
                main_object,
                _compiled_main(driver_arguments, stub_path, cargo_timeout),
            )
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
            path = base.with_name(f"{base.name}.{sidecar.role}")
            _publish(published, path, sidecar.content)
            command[sidecar.command_index] = f"{sidecar.operand_prefix}{path}"
            digest = hashlib.sha256(sidecar.content).hexdigest()
            linked[sidecar.command_index - 1] = f"{sidecar.operand_prefix}{digest}"
        command[command.index(str(stub_path))] = str(main_object)
        # The list is about a link, and no part of what it makes.
        read_list = base.with_name(base.name + ".program.reads")
        reads = native_link_read_list(plan, read_list)
        if reads is not None:
            command += reads[1]
        for place in (program_object, program):
            if str(place) not in command:
                raise ValueError(f"the link command does not name {place}")
        return {
            "callables": {
                "path": str(binding.callable_symbols.path),
                "sha256": binding.callable_symbols.sha256,
            },
            "link": {
                "command": command,
                "object": str(program_object),
                "executable": str(program),
                "reads": {"path": str(read_list), "format": reads[0]}
                if reads is not None
                else None,
                "tools": [
                    tool["path"]
                    for tool in tools
                    if tool["role"] in {"driver", "linker"} and tool["path"] is not None
                ],
                "hides_source_lines": hides,
                "sha256": canonical_json_sha256(
                    [linked, [[tool["role"], tool["sha256"]] for tool in tools]]
                ),
            },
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

    try:
        if stdlib_profile != AUTO_STDLIB_PROFILE:
            binding = runtime(stdlib_profile, build=True)
            if isinstance(binding, CliFailure):
                return binding
            for (output, stub_path), (stub, hides) in zip(written, stubs, strict=True):
                step: dict[str, object] = {
                    "product": product(output, stub_path, stub, hides, binding)
                }
                _write_receipt(published, output, receipt, step)
            return _record(recording, written[0][0], published)

        # The program chooses the profile. Each runtime that exists is a fact of
        # this receipt, so no program waits for a step that finds it.
        ready: dict[RuntimeStdlibProfile, NativeRuntimeCodegenBinding] = {}
        for profile in RUNTIME_STDLIB_PROFILE_TIERS:
            try:
                binding = runtime(profile, build=False)
            except (_RuntimeNotBuilt, InstalledRuntimeError):
                continue
            if isinstance(binding, CliFailure):
                return binding
            ready[profile] = binding
        for (output, stub_path), (stub, hides) in zip(written, stubs, strict=True):
            # The compiler adds the profile that a program needs. The stub holds the
            # capabilities, whose text can name a file that no longer exists.
            command = [
                *_build_driver(),
                _COMMAND,
                "--build-profile",
                build_profile,
                "--main-stub",
                str(stub_path),
                *(["--hides-source-lines"] if hides else []),
            ]
            products = {
                profile: product(
                    output.with_name(f"{output.name}.{profile}"),
                    stub_path,
                    stub,
                    hides,
                    binding,
                )
                for profile, binding in ready.items()
            }
            provide: dict[str, object] = {"command": command, "ready": products}
            _write_receipt(published, output, receipt, {"provide": provide})
        return _record(recording, written[0][0], published)
    except (OSError, RuntimeError, ValueError) as exc:
        return fail(str(exc), False, command=_COMMAND)


def _compiled_main(driver: Sequence[str], source: Path, timeout: float | None) -> bytes:
    """The object of the C ``main``. Each file that the compiler read is an input
    of this step.

    Raises ``RuntimeError`` with the compiler's own messages.
    """
    with OwnedTemporaryDirectory(prefix="molt-main-") as directory:
        made, listed = Path(directory) / "main.o", Path(directory) / "main.d"
        result = _run_completed_command(
            [*driver, "-c", str(source), "-o", str(made), "-MD", "-MF", str(listed)],
            env=None,
            cwd=None,
            capture_output=True,
            memory_guard_prefix=None,
            timeout=timeout,
        )
        if result.returncode != 0:
            raise RuntimeError(f"cannot compile {source}: {result.stderr.rstrip()}")
        rows, error = parse_make_depfile(
            listed, cwd=Path.cwd(), producer="the C compiler"
        )
        if rows is None:
            raise RuntimeError(error)
        for row in rows:
            if row.resolved != source.resolve():
                input_report.report_data_file(row.lexical)
        return made.read_bytes()


class _RuntimeNotBuilt(Exception):
    """This checkout has no build of the runtime that a lookup asked for."""


def _not_built(_plan: RuntimeCargoPlan, _materialize: Callable[[], bool]) -> bool:
    raise _RuntimeNotBuilt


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
