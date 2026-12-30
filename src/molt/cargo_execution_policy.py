"""Shared Cargo argv, output-directory, subprocess, resource, and timeout authority."""

from __future__ import annotations

from molt.typed_cache import typed_cache

# tools/command_execution.py loads this file under a per-checkout neutral
# package (tools/import_file.py require_repository_identity, HF-223).
__molt_neutral_authority__ = True

from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from enum import Enum, auto
from typing import Final, Literal

import math
import os
from pathlib import Path
import re

import tomllib

from . import host_capacity
from .disk_capacity import (
    DiskCapacityReceipt,
    FreeSpaceMeasurement,
    reclaim_target_bytes,
    require_build_capacity,
)
from .source_root import compiler_source_root
from .flag_strings import FlagStringRule, _RUST_WHITESPACE
from .process_environment import NameRule, ProcessEnvironment, ProcessEnvironmentBuilder


def cargo_command_options(command: Sequence[str]) -> tuple[str | None, tuple[str, ...]]:
    """Read Cargo selectors before rustc passthrough for plans and receipts."""
    target = None
    configs: list[str] = []
    iterator = iter(command[1:])
    for token in iterator:
        if token == "--":
            break
        if token in {"--target", "--config"}:
            value = next(iterator, None)
            if value is None or not value:
                raise ValueError(f"runtime Cargo {token} requires a value")
            key = token
        elif token.startswith(("--target=", "--config=")):
            key, value = token.split("=", 1)
            if not value:
                raise ValueError(f"runtime Cargo {key} requires a value")
        else:
            continue
        if key == "--target":
            if target is not None and target != value:
                raise ValueError(
                    "runtime Cargo multiple targets require separate artifact families"
                )
            target = value
        else:
            configs.append(value)
    return target, tuple(configs)


@typed_cache(maxsize=64)
def cargo_profile_directory(cargo_profile: str) -> str:
    """Cargo maps the dev profile to debug; named profiles keep their names."""
    return "debug" if cargo_profile == "dev" else cargo_profile


CI_CARGO_POLICY_SCHEMA = "molt.ci-resource-policy.v2"
# sun_path holds 104 bytes on macOS and 108 on Linux, terminator included.
_UNIX_SOCKET_PATH_LIMIT = 103
DIRECT_RUSTC_INCREMENTAL_POLICY = "direct-rustc-enables-incremental"
CARGO_MEMORY_SLICE_JOBS_POLICY = "cargo-memory-slice-jobs"
CARGO_WRAPPER_ENV_NAMES = (
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "CARGO_BUILD_RUSTC_WRAPPER",
    "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
)
AWS_LC_SYS_ENV_PREFIX = "AWS_LC_SYS_"
CARGO_NATIVE_DEPENDENCY_ENV_PREFIXES = (
    AWS_LC_SYS_ENV_PREFIX,
    "HOST_CC_",
    "TARGET_CC_",
    "HOST_CXX_",
    "TARGET_CXX_",
    "HOST_CFLAGS_",
    "TARGET_CFLAGS_",
)
PROOF_COMMAND_TIMEOUT_ENV = "MOLT_PROOF_COMMAND_TIMEOUT_SEC"
NESTED_PROCESS_BUDGET_BY_ROLE = {
    "build": "cold",
    "execution": "warm",
}


def cargo_native_dependency_environment_name(name: str) -> bool:
    """Output-bearing upstream native dependency controls, including targets."""
    return NameRule.host().key(name).startswith(CARGO_NATIVE_DEPENDENCY_ENV_PREFIXES)


def validate_cargo_native_dependency_environment(
    environ: Mapping[str, str],
    *,
    target: str | None = None,
    compiler_host: str | None = None,
    native_bound: bool = False,
) -> None:
    """Refuse AWS-LC providers/tools outside the captured source/cc capability.

    The source default belongs only to .cargo/config.toml. Validate effective
    Cargo [env] values, never install defaults here. Target controls follow
    aws-lc-sys 0.45's exact lowercase, hyphen-to-underscore suffix. Other target
    values stay semantic identity inputs but do not select this build's tools.
    """
    if native_bound and (not target or not compiler_host):
        raise ValueError(
            "bound native dependency validation requires captured Rust target and host"
        )
    env = ProcessEnvironment(environ)
    prefix = AWS_LC_SYS_ENV_PREFIX
    suffix = "_" + target.lower().replace("-", "_") if target else None

    def selected(control: str, *, crate: bool = True) -> tuple[str, str] | None:
        name = (prefix if crate else "") + control
        specific = name + suffix if suffix else None
        if specific is not None:
            if specific in env:
                return specific, env[specific]
        elif any(env.rule.key(key).startswith(env.rule.key(name + "_")) for key in env):
            # An implicit Rust target is not known until captured compiler
            # metadata arrives. Do not mistake a possibly shadowed generic
            # value for the selected control; validate again with that target.
            return None
        return (name, env[name]) if name in env else None

    def boolean(value: str) -> bool | None:
        # Upstream parse_to_bool is prefix-based and does not trim whitespace.
        lowered = value.lower()
        if lowered.startswith(("0", "n", "off", "f")):
            return False
        if lowered.startswith(tuple("123456789")) or lowered.startswith(
            ("y", "on", "t")
        ):
            return True
        return None

    errors: dict[str, str] = {}
    provider_names = []
    for control in ("USE_SYSTEM", "SYSTEM_DIR"):
        item = selected(control)
        if item is None:
            continue
        name, value = item
        provider_names.append(name)
        if control == "SYSTEM_DIR" or boolean(value) is not False:
            errors[name] = "system/automatic provider has no native input custody"
    if errors:
        for name in provider_names:
            errors.setdefault(name, "part of the conflicting provider selection")
    if native_bound and compiler_host is not None and target is not None:
        normalized_target = target.lower().replace("-", "_")
        for control in ("CC", "CXX", "CFLAGS"):
            role = ("HOST_" if compiler_host == target else "TARGET_") + control
            item = (
                selected(role)
                or selected(role, crate=False)
                or selected(control)
                or selected(control, crate=False)
            )
            if item is None:
                continue
            raw = f"{control}_{target}"
            rewritten = f"{control}_{normalized_target}"
            # AWS-LC rewrites only the normalized selector. Published raw-target
            # CC/CXX remains first in cc-rs, so an ignored private driver is not
            # an additional capability. Flags accumulate every form, however;
            # changing that entry invalidates the captured ordered C witness.
            if control == "CFLAGS":
                existing = env.get(rewritten, "")
                modeled_names = {"CFLAGS", role}
                if item[1] != existing and (existing or item[0] not in modeled_names):
                    errors[item[0]] = (
                        "rewrites CFLAGS outside the captured ordered native flag projection"
                    )
            elif item[0].startswith(prefix) and (
                not env.get(raw)
                or (
                    env.rule.key(raw) == env.rule.key(rewritten) and item[1] != env[raw]
                )
            ):
                errors[item[0]] = (
                    "compiler override has no pinned raw-target native driver"
                )
    if (item := selected("INCLUDES")) is not None:
        errors[item[0]] = "private includes bypass captured native header custody"
    for control in (
        "CMAKE_BUILDER",
        "NO_PREGENERATED_SRC",
        "NO_PREFIX",
        "EXTERNAL_BINDGEN",
        "PREGENERATING_BINDINGS",
    ):
        if (item := selected(control)) is not None and boolean(item[1]) is True:
            errors[item[0]] = (
                "requires an unmodeled CMake/bindgen/source-generation capability"
            )
    if (item := selected("STATIC")) is not None and boolean(item[1]) is False:
        errors[item[0]] = "dynamic AWS-LC requires an unmodeled CMake capability"
    cmake = selected("CMAKE_BUILDER")
    if target is not None and (cmake is None or boolean(cmake[1]) is not False):
        if (item := selected("NO_ASM")) is not None and boolean(item[1]) is True:
            errors[item[0]] = "requires an unmodeled CMake capability"
        if (item := selected("SANITIZER")) is not None:
            errors[item[0]] = "requires an unmodeled CMake/sanitizer capability"
    if target is not None and (item := selected("EFFECTIVE_TARGET")) is not None:
        if item[1] and item[1] != target:
            errors[item[0]] = (
                "private target selection differs from captured Rust/C target"
            )
    if errors:
        details = "; ".join(f"{name}: {errors[name]}" for name in sorted(errors))
        raise ValueError(
            "Molt's captured AWS-LC build requires the pinned source provider and "
            f"native C tools; unsupported controls: {details}. "
            "Use captured CC/CXX/CFLAGS for native tool inputs. "
            "Custom raw Cargo provider cells require separate qualification."
        )


def source_build_disabled_reason(
    artifact: str, *, environment: Mapping[str, str] | None = None
) -> str | None:
    """Restrict source builds without changing artifact admission requirements.

    Call after compatible artifact reuse/hydration, before invoking Cargo.
    Provenance refresh through Cargo is also a source build, even if Cargo
    could discover that none of its inputs changed.
    """
    if (os.environ if environment is None else environment).get(
        "MOLT_SKIP_RUNTIME_REBUILD"
    ) != "1":
        return None
    return (
        f"{artifact} requires a source build or provenance refresh, but "
        "MOLT_SKIP_RUNTIME_REBUILD=1 disables source builds. "
        "Provide an admitted artifact for the selected inputs or unset "
        "MOLT_SKIP_RUNTIME_REBUILD to allow building from source."
    )


def cargo_compiler_wrappers(environ: Mapping[str, str]) -> tuple[tuple[str, str], ...]:
    return tuple(
        (name, value)
        for name in CARGO_WRAPPER_ENV_NAMES
        if (value := environ.get(name, "").strip())
    )


def cargo_c_tool_environment_names(
    role: str, *, target: str, host_target: str
) -> tuple[str, ...]:
    """cc-rs tool selector precedence, shared by admission and runtime capture."""
    prefix = role.upper()
    return (
        f"{prefix}_{target}",
        f"{prefix}_{target.replace('-', '_').replace('.', '_')}",
        f"{'HOST' if target == host_target else 'TARGET'}_{prefix}",
        prefix,
    )


def cargo_c_tool_words(
    value: str, *, cwd: Path | None = None, windows: bool | None = None
) -> tuple[str, ...]:
    """cc-rs env_tool: exact existing path first, then Rust whitespace, no shell."""
    value = value.strip(_RUST_WHITESPACE)
    if not value:
        return ()
    path = Path(value)
    if cwd is not None and not path.is_absolute():
        path = cwd / path
    if path.exists():
        return (value,)
    if (os.name == "nt") if windows is None else windows:
        if Path(str(path) + ".exe").exists():
            return (value + ".exe",)
    return FlagStringRule.CARGO_LIST.decode(value)


RustCompilerCacheMode = Literal["kache", "off"]
RUST_COMPILER_CACHE_ENV: Final = "MOLT_RUST_COMPILER_CACHE"
RUST_COMPILER_CACHE_POLICY: Final = "rust-compiler-cache-kache"
KACHE_TOOL: Final = "kache"
_KACHE_MAX_SIZE: Final = "KACHE_MAX_SIZE"


def farm_compile_cache_environment(device_bytes: int) -> dict[str, str]:
    """Project the compile-cache ceiling from the admitted block-device budget."""
    from molt.custody_layout import Regenerable, storage_rule

    compiled = storage_rule("compile-cache").retention
    assert isinstance(compiled, Regenerable) and compiled.max_bytes is not None
    pool = min(compiled.max_bytes, device_bytes // 8)
    return {"MOLT_CACHE_MAX_GB": str(pool / 1024**3)}


class RustCompilerCacheRefusal(ValueError):
    """Mode ``kache`` cannot run; the message names the command that fixes it."""


@dataclass(frozen=True, slots=True)
class KacheSelection:
    """The pinned kache and the one store every Molt Cargo build of a root shares.

    Invariants (``docs/design/foundation/56_dx_buildspeed_tooling.md``, "Rust
    compiler cache (kache)"): I1 only
    ``select_rust_compiler_cache`` writes these names; I3 the store sits below
    ``default_paths.hot_path`` beside the reusable checkout Cargo targets, so a
    restore clones; I4 kache never cleans or rewrites a Cargo target; I5 no
    user, host or remote kache configuration file applies. An explicit byte
    ceiling can reduce the retention limit of the selected store.
    """

    executable: Path
    store: Path
    max_bytes: int
    # kache evicts its own entries while free space is below this: the
    # reclaim target, so the hot volume settles above the build floor.
    recovery_target_bytes: int

    def environment(self) -> dict[str, str]:
        return {
            "RUSTC_WRAPPER": str(self.executable),
            "KACHE_CACHE_DIR": str(self.store),
            _KACHE_MAX_SIZE: str(self.max_bytes),
            "KACHE_CONFIG": os.devnull,
            "KACHE_HOST_CONFIG": "",
            "KACHE_LOCAL_ONLY": "1",
            "KACHE_AUTO_CLEAN_ORPHANED_TARGETS": "0",
            "KACHE_AUTO_CLEAN_UNUSED_UNITS_DAYS": "0",
            "KACHE_AUTO_RECOVER_MIN_FREE_BYTES": str(self.recovery_target_bytes),
            "KACHE_AUTO_RECOVER_TARGETS": "0",
            "KACHE_AUTO_SHARE_TARGET_FILES": "0",
            "KACHE_SEED_NEW_TARGETS": "0",
        }


# Every name the selection writes.
KACHE_ENV_NAMES: Final = tuple(KacheSelection(Path(), Path(), 1, 0).environment())


def rust_compiler_cache_mode(environ: Mapping[str, str]) -> RustCompilerCacheMode:
    """``MOLT_RUST_COMPILER_CACHE``: unset or ``kache`` selects kache, ``off`` none."""
    raw = environ.get(RUST_COMPILER_CACHE_ENV, "").strip()
    if raw in {"", "kache"}:
        return "kache"
    if raw == "off":
        return "off"
    raise RustCompilerCacheRefusal(
        f"{RUST_COMPILER_CACHE_ENV}={raw!r} is not a compiler cache mode; "
        "use kache or off"
    )


def kache_selection(environ: Mapping[str, str], *, cwd: Path) -> KacheSelection | None:
    """The kache of the artifact root that owns ``cwd``, or None without one.

    A build without a development artifact root (an installed compiler, a
    plain clone outside any family, a test cache) runs rustc directly: that is
    its own cell, not a fallback. With a root, an unprovisioned or tampered
    pin refuses (I6, I7).
    """
    from molt import tool_releases
    from molt.custody_layout import Regenerable, storage_rule
    from molt.default_paths import hot_path, hot_state
    from molt.dx import configured_artifact_root

    artifact = configured_artifact_root(environ, relative_to=cwd)
    if artifact is None:
        return None
    try:
        discovery = tool_releases.discover_pinned_tool(
            KACHE_TOOL, environ=environ, cwd=cwd
        )
    except tool_releases.ToolReleaseError as exc:
        raise RustCompilerCacheRefusal(str(exc)) from exc
    if discovery is None:
        raise RustCompilerCacheRefusal(
            "the pinned kache is not provisioned or fails its attestation; run "
            "`python -m molt.tool_releases provision kache`, or set "
            f"{RUST_COMPILER_CACHE_ENV}=off for direct rustc"
        )
    rule = storage_rule("kache")
    assert isinstance(rule.retention, Regenerable)
    assert rule.retention.max_bytes is not None
    limit = rule.retention.max_bytes
    if requested := environ.get(_KACHE_MAX_SIZE):
        if not re.fullmatch(r"[1-9][0-9]{0,18}", requested):
            raise RustCompilerCacheRefusal(
                "KACHE_MAX_SIZE must be a positive byte count"
            )
        limit = min(limit, int(requested))
    store = hot_path(artifact, *rule.relative)
    if os.name != "nt":
        socket = store / "daemon.sock.ctl"
        if len(os.fsencode(socket)) > _UNIX_SOCKET_PATH_LIMIT:
            raise RustCompilerCacheRefusal(
                f"kache's daemon socket {socket} exceeds the "
                f"{_UNIX_SOCKET_PATH_LIMIT}-byte Unix socket limit; select a "
                "shorter artifact root"
            )
    return KacheSelection(
        discovery.executable,
        store,
        limit,
        reclaim_target_bytes(environ, hot=hot_state(artifact)),
    )


def select_rust_compiler_cache(
    child: ProcessEnvironmentBuilder, *, cwd: Path
) -> tuple[str, ...]:
    """Select the canonical Rust compiler cache in ``child`` (I1).

    Requires: ``child`` is a Cargo child environment before launch.
    Ensures: mode ``off`` or no artifact root leaves ``child`` unchanged;
    otherwise ``child`` gains ``KacheSelection.environment()``. Running it
    again on its own output changes nothing.
    Raises: ``RustCompilerCacheRefusal`` when mode ``kache`` meets a foreign
    compiler wrapper (it must not bypass the cache in silence) or an
    unusable pin (I7). No retry without the wrapper exists.
    """
    if rust_compiler_cache_mode(child) == "off":
        return ()
    selection = kache_selection(child, cwd=cwd)
    if selection is None:
        return ()
    foreign = tuple(
        name
        for name, value in cargo_compiler_wrappers(child)
        if not (name == "RUSTC_WRAPPER" and value == str(selection.executable))
    )
    if foreign:
        raise RustCompilerCacheRefusal(
            "a compiler wrapper is selected outside Molt's compiler cache: "
            + ", ".join(foreign)
            + f". Unset it, or set {RUST_COMPILER_CACHE_ENV}=off to run it."
        )
    child.update(selection.environment())
    return (RUST_COMPILER_CACHE_POLICY,)


def normalize_cargo_environment(
    environ: Mapping[str, str] | None,
    *,
    cwd: str | Path | None,
    default_incremental: str | None = None,
) -> tuple[ProcessEnvironment, tuple[str, ...]]:
    """Return one executable Cargo environment and its applied policy names.

    ``cwd`` is the actual child working directory; explicit ``None`` means
    inherit the caller directory. Every Molt Cargo launch passes through here,
    so the compiler cache is selected once for all of them
    (``select_rust_compiler_cache``). ``default_incremental`` applies only
    when the caller set no ``CARGO_INCREMENTAL``; kache caches incremental
    workspace units itself.
    """

    child = ProcessEnvironmentBuilder(os.environ if environ is None else environ)
    policies = select_rust_compiler_cache(
        child, cwd=Path.cwd() if cwd is None else Path(cwd)
    )
    if default_incremental is not None and "CARGO_INCREMENTAL" not in child:
        child["CARGO_INCREMENTAL"] = default_incremental
        policies = (*policies, DIRECT_RUSTC_INCREMENTAL_POLICY)
    return ProcessEnvironment(child), policies


def _executable_name(value: str) -> str:
    name = value.replace("\\", "/").rsplit("/", 1)[-1].lower()
    return name[:-4] if name.endswith(".exe") else name


def is_cargo_command(command: Sequence[str]) -> bool:
    if not command:
        return False
    if _executable_name(str(command[0])) == "cargo":
        return True
    if _executable_name(str(command[0])) != "rustup":
        return False
    return any(_executable_name(str(part)) == "cargo" for part in command[1:])


# Cargo subcommands that compile, so each one writes below a target directory.
_CARGO_METADATA_ACTIONS = frozenset({"c", "check", "clippy"})
_CARGO_TEST_ACTIONS = frozenset({"t", "test"})
_CARGO_CODEGEN_ACTIONS = frozenset(
    {
        "b",
        "bench",
        "build",
        "d",
        "doc",
        "fix",
        "fuzz",
        "install",
        "llvm-cov",
        "miri",
        "nextest",
        "r",
        "run",
        "rustc",
        "rustdoc",
    }
)
_CARGO_GLOBAL_OPTIONS_WITH_VALUE = frozenset({"-C", "-Z", "--color", "--config"})
_CARGO_INFORMATION_FLAGS = frozenset({"-V", "--version", "-h", "--help"})


class CargoOutputKind(Enum):
    METADATA = auto()
    TEST_IMAGES = auto()
    CODEGEN = auto()

    @property
    def growth_bytes(self) -> int | None:
        from .storage_settings import HOST_STORAGE

        # A test build ending at link has no test-process writes. Keep
        # execution and unknown compiler wrappers on the unmeasured floor.
        if self is CargoOutputKind.METADATA:
            return HOST_STORAGE.cargo_metadata.bytes
        if self is CargoOutputKind.TEST_IMAGES:
            return HOST_STORAGE.farm_proof_build.bytes
        return None


def cargo_compiles(command: Sequence[str]) -> bool:
    return cargo_output_kind(command) is not None


def cargo_output_kind(command: Sequence[str]) -> CargoOutputKind | None:
    """Classify the actual Cargo action, excluding help and passthrough args."""
    parts = [str(part) for part in command]
    if not is_cargo_command(parts):
        return None
    index = 1 + next(
        position
        for position, part in enumerate(parts)
        if _executable_name(part) == "cargo"
    )
    while index < len(parts):
        part = parts[index]
        if part in _CARGO_GLOBAL_OPTIONS_WITH_VALUE:
            index += 2
        elif part.startswith(("+", "-")):
            index += 1
        else:
            options = parts[index + 1 :]
            if "--" in options:
                options = options[: options.index("--")]
            if _CARGO_INFORMATION_FLAGS.intersection(options):
                return None
            if part in _CARGO_METADATA_ACTIONS:
                return CargoOutputKind.METADATA
            if part in _CARGO_TEST_ACTIONS:
                return (
                    CargoOutputKind.TEST_IMAGES
                    if "--no-run" in options
                    else CargoOutputKind.CODEGEN
                )
            if part in _CARGO_CODEGEN_ACTIONS:
                return CargoOutputKind.CODEGEN
            return None
    return None


def _cargo_output_path(raw: str, *, cwd: Path, label: str) -> Path:
    if not isinstance(raw, str) or not raw.strip():
        raise ValueError(f"Cargo execution requires a non-empty {label}")
    path = Path(raw)
    if not path.is_absolute():
        path = cwd / path
    try:
        return path.resolve(strict=False)
    except (OSError, RuntimeError, ValueError) as exc:
        raise ValueError(f"cannot resolve Cargo {label} {raw!r}: {exc}") from exc


def _command_target_dirs(command: Sequence[str]) -> tuple[str, ...]:
    declarations: list[str] = []
    index = 1
    while index < len(command):
        argument = command[index]
        if argument == "--":
            break
        if argument == "--target-dir":
            index += 1
            if index >= len(command) or not command[index]:
                raise ValueError("Cargo --target-dir requires a non-empty path")
            declarations.append(command[index])
        elif argument.startswith("--target-dir="):
            value = argument.partition("=")[2]
            if not value:
                raise ValueError("Cargo --target-dir= requires a non-empty path")
            declarations.append(value)
        index += 1
    return tuple(declarations)


def cargo_output_paths(
    command: Sequence[str], *, cwd: Path, env: Mapping[str, str]
) -> tuple[Path, ...]:
    """Return the directories one Cargo invocation writes build output below.

    The target is ``--target-dir``, else ``CARGO_TARGET_DIR``; two declarations
    that disagree are refused. Without either, Cargo writes below the workspace
    that contains ``cwd``, on the same filesystem, so ``cwd`` stands for it.
    ``CARGO_BUILD_BUILD_DIR`` adds its own root.
    """

    command = [str(part) for part in command]
    declared = {
        _cargo_output_path(value, cwd=cwd, label="--target-dir")
        for value in _command_target_dirs(command)
    }
    raw_target = env.get("CARGO_TARGET_DIR")
    if raw_target is not None:
        declared.add(_cargo_output_path(raw_target, cwd=cwd, label="CARGO_TARGET_DIR"))
    if len(declared) > 1:
        raise ValueError(
            "Cargo --target-dir conflicts with the resolved CARGO_TARGET_DIR: "
            + " != ".join(str(path) for path in sorted(declared))
        )
    outputs = list(declared) or [_cargo_output_path(str(cwd), cwd=cwd, label="cwd")]
    if "CARGO_BUILD_BUILD_DIR" in env:
        outputs.append(
            _cargo_output_path(
                env["CARGO_BUILD_BUILD_DIR"], cwd=cwd, label="CARGO_BUILD_BUILD_DIR"
            )
        )
    return tuple(outputs)


def require_cargo_build_capacity(
    command: Sequence[str],
    *,
    cwd: Path,
    env: Mapping[str, str],
    measure_free_bytes: FreeSpaceMeasurement | None = None,
) -> DiskCapacityReceipt:
    """Admit build capacity for every output root of one Cargo build.

    Call it before Cargo starts, for every invocation that compiles (build,
    check, clippy, test, run, rustc, doc, bench, miri, fuzz, llvm-cov). A
    refusal raises ``DiskCapacityError`` and no Cargo process starts.
    """

    from molt.artifact_index import hold_artifact_use
    from molt.dx import configured_artifact_root

    # This caller already declares a build. An opaque compiler wrapper
    # has no evidence for the smaller metadata charge.
    kind = cargo_output_kind(command) or CargoOutputKind.CODEGEN
    outputs = cargo_output_paths(command, cwd=cwd, env=env)
    lease = cargo_target_checkout_lease(outputs[0], cwd)
    # Hold the target's record for this process before admission can reclaim:
    # the collector never retires a target a launched job still uses.
    hold_artifact_use(outputs[0], lease=lease)
    artifact = configured_artifact_root(env, relative_to=cwd)
    return require_build_capacity(
        outputs,
        env=env,
        artifact_root=artifact,
        measure_free_bytes=measure_free_bytes,
        growth_bytes=kind.growth_bytes,
    )


def cargo_target_checkout_lease(target: Path, cwd: Path) -> Path | None:
    """The checkout whose own target ``target`` is, as the namer names it.

    The build runs inside a Git checkout; its target in the managed
    container carries that checkout's component name. Any other target
    (hand-chosen, or another checkout's) takes no lease.
    """
    from molt.dx import checkout_component

    if target.parent.name == "sessions":
        target = target.parent.parent
    start = Path(os.path.abspath(cwd))
    for directory in (start, *start.parents):
        if (directory / ".git").exists():
            return (
                directory
                if target.parent.name == "checkouts"
                and target.name == checkout_component(directory)
                else None
            )
    return None


def admit_cargo_build(
    command: Sequence[str],
    *,
    cwd: str | Path | None,
    env: Mapping[str, str] | None,
) -> DiskCapacityReceipt | None:
    """Admit build capacity just before a launcher starts ``command``.

    Launchers call this for every command they start; it admits only Cargo
    invocations that compile and returns ``None`` for any other command.
    """

    if not cargo_compiles(command):
        return None
    return require_cargo_build_capacity(
        command,
        cwd=Path.cwd() if cwd is None else Path(cwd),
        env=os.environ if env is None else env,
    )


# These are Cargo workload costs inside either a delegated slice or the host.
# The headroom covers the driver, linker, cache server and other child work.
_BYTES_PER_CARGO_JOB = 2 * 1024**3
_CARGO_JOB_MEMORY_HEADROOM = 2 * 1024**3


def memory_bounded_cargo_jobs(
    environ: Mapping[str, str] | None = None,
) -> int | None:
    """Size Rust parallelism within the host and the caller's tree allocation."""
    total, available = host_capacity.memory_capacity(environ).job_bytes
    if total is None and available is None:
        return None
    return host_capacity.worker_count_from_samples(
        bytes_per_worker=_BYTES_PER_CARGO_JOB,
        headroom_bytes=_CARGO_JOB_MEMORY_HEADROOM,
        total_memory_bytes=total,
        available_memory_bytes=available,
        cpus=host_capacity.job_cpu_count(environ),
    )


def cargo_job_groups_fit(
    jobs: Sequence[int], environ: Mapping[str, str] | None = None
) -> bool:
    """Admit simultaneous Cargo invocations from one live memory snapshot."""
    capacity = host_capacity.memory_capacity(environ)
    known = tuple(value for value in capacity.job_bytes if value is not None)
    required = len(jobs) * _CARGO_JOB_MEMORY_HEADROOM + sum(jobs) * _BYTES_PER_CARGO_JOB
    return bool(known) and required + host_capacity.headroom_bytes(capacity) <= min(
        known
    )


def cargo_subprocess_environment(
    command: Sequence[str],
    environ: Mapping[str, str] | None,
    *,
    cwd: str | Path | None,
    default_incremental: str | None = None,
) -> tuple[ProcessEnvironment | None, tuple[str, ...]]:
    if not is_cargo_command(command):
        return (
            environ
            if environ is None or isinstance(environ, ProcessEnvironment)
            else ProcessEnvironment(environ)
        ), ()
    environment, policies = normalize_cargo_environment(
        environ,
        default_incremental=default_incremental,
        cwd=cwd,
    )
    if not environment.get(
        host_capacity.MEMORY_SLICE_ENV, ""
    ).strip() or not cargo_compiles(command):
        return environment, policies

    requested = environment.get("CARGO_BUILD_JOBS", "").strip()
    if requested in {"", "default"}:
        requested_jobs = None
    else:
        digits = requested.removeprefix("+")
        if not digits.isascii() or not digits.isdecimal():
            # Cargo owns its relative CPU syntax and input validation.
            return environment, policies
        requested_jobs = int(digits)
        if requested_jobs <= 1:
            # Preserve the single-job floor and Cargo's rejection of zero.
            return environment, policies
    jobs = memory_bounded_cargo_jobs(environment)
    if jobs is not None and (requested_jobs is None or jobs < requested_jobs):
        return environment.updated({"CARGO_BUILD_JOBS": str(jobs)}), (
            *policies,
            CARGO_MEMORY_SLICE_JOBS_POLICY,
        )
    return environment, policies


def proof_command_timeout_seconds(
    environ: Mapping[str, str],
) -> float | None:
    raw = environ.get(PROOF_COMMAND_TIMEOUT_ENV)
    if raw is None or not raw.strip():
        return None
    try:
        value = float(raw)
    except ValueError as exc:
        raise ValueError(
            f"{PROOF_COMMAND_TIMEOUT_ENV} must be a positive finite number"
        ) from exc
    if not math.isfinite(value) or value <= 0.0:
        raise ValueError(
            f"{PROOF_COMMAND_TIMEOUT_ENV} must be a positive finite number"
        )
    return value


def default_nested_process_timeout_seconds(role: str) -> float:
    try:
        budget_class = NESTED_PROCESS_BUDGET_BY_ROLE[role]
    except KeyError as exc:
        choices = ", ".join(sorted(NESTED_PROCESS_BUDGET_BY_ROLE))
        raise ValueError(
            f"unknown nested process role {role!r}; expected {choices}"
        ) from exc
    return float(load_ci_cargo_policy().execution_budgets.timeout_seconds(budget_class))


def enforce_owning_proof_timeout(
    environ: Mapping[str, str],
    selected_timeout: float | None,
) -> float | None:
    """Keep a default/env-selected inner guard from undercutting its owner.

    Callers resolve an explicit function argument before invoking this helper;
    those deliberately narrow operation bounds remain authoritative. All
    default and environment-selected nested budgets inherit the proof command's
    calibrated envelope as a floor, while still remaining bounded by that outer
    command owner.
    """

    owner_timeout = proof_command_timeout_seconds(environ)
    if owner_timeout is None:
        return selected_timeout
    if selected_timeout is None:
        return owner_timeout
    return max(selected_timeout, owner_timeout)


@dataclass(frozen=True, slots=True)
class CargoBuildResourcePolicy:
    max_jobs: int
    measured_peak_rss_bytes: int
    headroom_ratio: float
    measurement_run_id: int
    measurement_commit: str
    measurement_command: str

    @property
    def gb_per_job(self) -> float:
        measured_gib = self.measured_peak_rss_bytes / float(1024**3)
        return measured_gib * (1.0 + self.headroom_ratio)


@dataclass(frozen=True, slots=True)
class CargoExecutionBudgetPolicy:
    timeout_seconds_by_class: Mapping[str, int]
    observed_cold_timeout_seconds: float
    minimum_cold_headroom_multiplier: float
    measurement_run_id: int
    measurement_job_id: int
    measurement_commit: str
    measurement_command: str

    def timeout_seconds(self, budget_class: str) -> int:
        try:
            return self.timeout_seconds_by_class[budget_class]
        except KeyError as exc:
            choices = ", ".join(sorted(self.timeout_seconds_by_class))
            raise ValueError(
                f"unknown Cargo execution budget {budget_class!r}; expected {choices}"
            ) from exc


@dataclass(frozen=True, slots=True)
class CargoEnvironmentPolicy:
    wrapper_environment_names: tuple[str, ...]
    incident_run_id: int
    incident_job_id: int
    incident_commit: str
    incident_command: str


@dataclass(frozen=True, slots=True)
class CiCargoPolicy:
    build_resources: CargoBuildResourcePolicy
    environment: CargoEnvironmentPolicy
    execution_budgets: CargoExecutionBudgetPolicy


def _positive_int(value: object, *, label: str) -> int:
    if not isinstance(value, int) or isinstance(value, bool) or value <= 0:
        raise ValueError(f"CI Cargo policy {label} must be a positive integer")
    return value


def _positive_float(value: object, *, label: str) -> float:
    if (
        not isinstance(value, (int, float))
        or isinstance(value, bool)
        or not math.isfinite(float(value))
        or float(value) <= 0.0
    ):
        raise ValueError(f"CI Cargo policy {label} must be positive and finite")
    return float(value)


def _measurement_commit(value: object, *, label: str) -> str:
    if not isinstance(value, str) or re.fullmatch(r"[0-9a-f]{40}", value) is None:
        raise ValueError(f"CI Cargo policy {label} must be a lowercase 40-hex SHA")
    return value


def _measurement_command(value: object, *, label: str) -> str:
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"CI Cargo policy {label} must be a non-empty string")
    return value


def load_ci_cargo_policy(
    path: Path | None = None,
) -> CiCargoPolicy:
    path = (
        path
        if path is not None
        else compiler_source_root() / "config/ci_resource_policy.toml"
    )
    try:
        payload = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, tomllib.TOMLDecodeError) as exc:
        raise ValueError(f"cannot read CI Cargo policy {path}: {exc}") from exc
    if payload.get("schema") != CI_CARGO_POLICY_SCHEMA:
        raise ValueError(f"CI Cargo policy schema must be {CI_CARGO_POLICY_SCHEMA!r}")
    if set(payload) != {
        "schema",
        "cargo_build",
        "cargo_environment",
        "cargo_execution",
    }:
        raise ValueError(
            "CI Cargo policy top-level fields must be exactly "
            "schema, cargo_build, cargo_environment, cargo_execution"
        )

    resources = payload.get("cargo_build")
    resource_fields = {
        "max_jobs",
        "measured_peak_rss_bytes",
        "headroom_ratio",
        "measurement_run_id",
        "measurement_commit",
        "measurement_command",
    }
    if not isinstance(resources, dict) or set(resources) != resource_fields:
        raise ValueError(
            "CI Cargo policy cargo_build fields must be exactly "
            + ", ".join(sorted(resource_fields))
        )
    headroom_ratio = _positive_float(
        resources["headroom_ratio"], label="cargo_build.headroom_ratio"
    )
    if not 0.10 <= headroom_ratio <= 2.0:
        raise ValueError(
            "CI Cargo policy cargo_build.headroom_ratio must be within [0.10, 2.0]"
        )
    build_resources = CargoBuildResourcePolicy(
        max_jobs=_positive_int(resources["max_jobs"], label="cargo_build.max_jobs"),
        measured_peak_rss_bytes=_positive_int(
            resources["measured_peak_rss_bytes"],
            label="cargo_build.measured_peak_rss_bytes",
        ),
        headroom_ratio=headroom_ratio,
        measurement_run_id=_positive_int(
            resources["measurement_run_id"],
            label="cargo_build.measurement_run_id",
        ),
        measurement_commit=_measurement_commit(
            resources["measurement_commit"],
            label="cargo_build.measurement_commit",
        ),
        measurement_command=_measurement_command(
            resources["measurement_command"],
            label="cargo_build.measurement_command",
        ),
    )

    environment = payload.get("cargo_environment")
    environment_fields = {
        "incident_run_id",
        "incident_job_id",
        "incident_commit",
        "incident_command",
    }
    if not isinstance(environment, dict) or set(environment) != environment_fields:
        raise ValueError(
            "CI Cargo policy cargo_environment fields must be exactly "
            + ", ".join(sorted(environment_fields))
        )
    environment_policy = CargoEnvironmentPolicy(
        wrapper_environment_names=CARGO_WRAPPER_ENV_NAMES,
        incident_run_id=_positive_int(
            environment["incident_run_id"],
            label="cargo_environment.incident_run_id",
        ),
        incident_job_id=_positive_int(
            environment["incident_job_id"],
            label="cargo_environment.incident_job_id",
        ),
        incident_commit=_measurement_commit(
            environment["incident_commit"],
            label="cargo_environment.incident_commit",
        ),
        incident_command=_measurement_command(
            environment["incident_command"],
            label="cargo_environment.incident_command",
        ),
    )

    execution = payload.get("cargo_execution")
    execution_fields = {
        "cross_check_timeout_seconds",
        "warm_timeout_seconds",
        "integration_timeout_seconds",
        "cold_timeout_seconds",
        "suite_timeout_seconds",
        "shipping_timeout_seconds",
        "observed_cold_timeout_seconds",
        "minimum_cold_headroom_multiplier",
        "measurement_run_id",
        "measurement_job_id",
        "measurement_commit",
        "measurement_command",
    }
    if not isinstance(execution, dict) or set(execution) != execution_fields:
        raise ValueError(
            "CI Cargo policy cargo_execution fields must be exactly "
            + ", ".join(sorted(execution_fields))
        )
    timeout_seconds_by_class = {
        "cross-check": _positive_int(
            execution["cross_check_timeout_seconds"],
            label="cargo_execution.cross_check_timeout_seconds",
        ),
        "warm": _positive_int(
            execution["warm_timeout_seconds"],
            label="cargo_execution.warm_timeout_seconds",
        ),
        "integration": _positive_int(
            execution["integration_timeout_seconds"],
            label="cargo_execution.integration_timeout_seconds",
        ),
        "cold": _positive_int(
            execution["cold_timeout_seconds"],
            label="cargo_execution.cold_timeout_seconds",
        ),
        "suite": _positive_int(
            execution["suite_timeout_seconds"],
            label="cargo_execution.suite_timeout_seconds",
        ),
        "shipping": _positive_int(
            execution["shipping_timeout_seconds"],
            label="cargo_execution.shipping_timeout_seconds",
        ),
    }
    ordered = tuple(timeout_seconds_by_class.values())
    if ordered != tuple(sorted(ordered)):
        raise ValueError(
            "CI Cargo execution budgets must be monotonic: "
            "cross-check <= warm <= integration <= cold <= suite <= shipping"
        )
    observed = _positive_float(
        execution["observed_cold_timeout_seconds"],
        label="cargo_execution.observed_cold_timeout_seconds",
    )
    multiplier = _positive_float(
        execution["minimum_cold_headroom_multiplier"],
        label="cargo_execution.minimum_cold_headroom_multiplier",
    )
    if timeout_seconds_by_class["cold"] < math.ceil(observed * multiplier):
        raise ValueError(
            "CI Cargo cold timeout is below the receipt-calibrated minimum headroom"
        )
    return CiCargoPolicy(
        build_resources=build_resources,
        environment=environment_policy,
        execution_budgets=CargoExecutionBudgetPolicy(
            timeout_seconds_by_class=timeout_seconds_by_class,
            observed_cold_timeout_seconds=observed,
            minimum_cold_headroom_multiplier=multiplier,
            measurement_run_id=_positive_int(
                execution["measurement_run_id"],
                label="cargo_execution.measurement_run_id",
            ),
            measurement_job_id=_positive_int(
                execution["measurement_job_id"],
                label="cargo_execution.measurement_job_id",
            ),
            measurement_commit=_measurement_commit(
                execution["measurement_commit"],
                label="cargo_execution.measurement_commit",
            ),
            measurement_command=_measurement_command(
                execution["measurement_command"],
                label="cargo_execution.measurement_command",
            ),
        ),
    )
