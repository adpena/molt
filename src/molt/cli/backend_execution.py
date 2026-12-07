from __future__ import annotations

from molt.typed_cache import typed_cache

from molt.cargo_execution_policy import cargo_profile_directory

from molt.compilation_target import Target

from molt.process_environment import NameRule, ProcessEnvironment

import contextlib
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
from typing import Any, BinaryIO, Callable, Collection, Mapping, cast, NamedTuple
import uuid

from molt.backend_environment import (
    backend_process_environment,
    environment_keys,
    codegen_environment_inputs,
    daemon_process_environment_inputs,
    native_object_environment_inputs,
    request_environment_inputs,
)
from molt import backend_daemon_custody as _daemon_custody
from molt.backend_protocol import (
    BACKEND_DAEMON_PROTOCOL_VERSION,
    BackendAddressedProgramInput,
    BackendEmissionOrigin,
    validate_emission_scope,
)
from molt.cli.backend_ir_transport import BackendIrLease, BackendIrProgram
from molt.backend_executable_names import (
    DEFAULT_BACKEND_FEATURES as _DEFAULT_BACKEND_FEATURES,
    CodegenBackend,
    backend_executable_name,
    backend_features_for_target as _backend_features_for_target,
)
from molt.build_state_layout import build_state_root
from molt.compiler_distribution import installed_compiler
from molt.dx import (
    _storage_projection,
    backend_ir_lease_dir,
    checkout_cargo_target_roots,
    configured_artifact_root,
    project_cargo_target_base,
    session_targets_dir,
)
from molt.exact_json import canonical_json_sha256
from molt.file_publication import is_link_like, resolve_owned_path
from molt.process_spawn import native_popen_application
from molt.backend_binary_identity import identify_backend_binary
from molt.toolchain_identity import StableRegularFileObservation
from molt.cli.backend_cache import (
    _backend_artifact_source_key,
)
from molt.cli.backend_daemon_logs import (
    _backend_daemon_log_tail,
    _rotate_backend_daemon_log_if_large,
)
from molt.backend_daemon_paths import (
    _backend_daemon_paths as _backend_daemon_paths_bundle,
    _backend_daemon_socket_path_error,
    _short_backend_daemon_socket_dir as _short_backend_daemon_socket_dir_impl,
    _unix_socket_path_exceeds_limit,
)
from molt.cli.backend_daemon_startup import _backend_daemon_spawn_probe_timeout
from molt.cli.cache_fingerprints import _cache_fingerprint
from molt.cli.rust_cpu_policy import RustCpuPolicy
from molt.cli.compiler_identity import (
    CompilerIdentityError,
    installed_compiler_admission,
)
from molt.cli.cache_keys import _json_ir_default
from molt.cli.command_runtime import (
    _load_cli_harness_memory_guard,
    _run_completed_command,
)
from molt.cli.runtime_native_codegen import (
    RuntimeCallableBinding,
    native_runtime_codegen_environment,
)
from molt.cli.backend_artifact_contract import (
    BackendArtifactContract,
)
from molt.cli.runtime_paths import (
    _build_state_root,
    _cargo_target_root,
    _molt_session_id,
)


class _BackendDaemonCompileResult(NamedTuple):
    ok: bool
    error: str | None
    health: dict[str, Any] | None
    cached: bool | None
    cache_tier: str | None
    output_written: bool
    output_exists: bool
    full_request_sent: bool = False
    origin: BackendEmissionOrigin | None = None
    # Degradations an accepted job survived; the caller reports each one.
    warnings: tuple[str, ...] = ()


_BACKEND_CODEGEN_ENV_DIGEST_SCHEMA_VERSION = 8


_DAEMON_CONFIG_DIGEST_SCHEMA_VERSION = 12


@typed_cache(maxsize=256)
def _backend_bin_path_cached(
    cargo_target_str: str,
    cargo_profile: str,
    os_name: str,
    backend_features: tuple[str, ...] = _DEFAULT_BACKEND_FEATURES,
) -> Path:
    profile_dir = cargo_profile_directory(cargo_profile)
    # Cargo's unqualified output is mutable publication input, including for
    # native. Every selected variant has its own admitted executable so a
    # different target's Cargo build cannot replace it.
    return (
        Path(cargo_target_str)
        / profile_dir
        / backend_executable_name(os_name=os_name, features=backend_features)
    )


def _backend_bin_path(
    project_root: Path,
    cargo_profile: str,
    backend_features: tuple[str, ...] = _DEFAULT_BACKEND_FEATURES,
) -> Path:
    installed = installed_compiler(project_root)
    if installed is not None:
        return installed.binary
    return _backend_bin_path_cached(
        os.fspath(_cargo_target_root(project_root)),
        cargo_profile,
        os.name,
        backend_features,
    )


def _backend_features_for_build_target(
    *,
    target: Target,
    is_wasm: bool,
    codegen_backend: CodegenBackend,
) -> tuple[str, ...]:
    """Resolve backend features for an admitted build ``target``."""
    return _backend_features_for_target(
        is_wasm=is_wasm,
        codegen_backend=codegen_backend,
    )


def _backend_native_codegen_identity(
    backend_bin: Path,
    *,
    backend_identity: str,
    target_triple: str,
    env: Mapping[str, str],
) -> str:
    """Baseline is deterministic; explicit host specialization is observed.

    The caller also binds the compiler executable and canonical codegen
    environment in its cache variant. Baseline admission needs no subprocess.
    """
    environment = ProcessEnvironment(env)
    portable = environment.get("MOLT_PORTABLE", "").strip().lower()
    if portable in {"", "1", "true"}:
        return canonical_json_sha256(
            {
                "schema": "molt.native-codegen-policy.v1",
                "mode": "target-baseline",
                "target": target_triple,
            }
        )
    if portable not in {"0", "false"}:
        raise ValueError("Invalid MOLT_PORTABLE; expected 0/1 or false/true")
    return _observed_native_codegen_identity(
        str(backend_bin),
        backend_identity,
        target_triple,
        tuple(sorted(environment.items())),
        environment.rule,
    )


@typed_cache(maxsize=64)
def _observed_native_codegen_identity(
    backend_path: str,
    backend_identity: str,
    target_triple: str,
    environment: tuple[tuple[str, str], ...],
    rule: NameRule,
) -> str:
    # Executable content is deliberately part of the memo key, not its path,
    # size, modification time or a Python reconstruction of CPU features.
    try:
        result = _run_completed_command(
            [backend_path, "--native-codegen-identity", target_triple],
            capture_output=True,
            env=ProcessEnvironment(dict(environment), rule=rule),
            cwd=Path(backend_path).parent,
            timeout=30,
            memory_guard_prefix="MOLT_BUILD",
        )
    except (OSError, subprocess.SubprocessError) as error:
        raise ValueError(f"Cannot resolve native codegen identity: {error}") from error
    if result.returncode != 0:
        raise ValueError(
            f"Native codegen identity failed ({result.returncode}): {result.stderr}"
        )
    try:
        payload = json.loads(result.stdout)
    except (ValueError, TypeError) as error:
        raise ValueError("Native codegen identity is not JSON") from error
    if (
        not isinstance(payload, dict)
        or payload.get("schema") != "molt.native-codegen-identity.v1"
        or payload.get("requested_target") != target_triple
        or not isinstance(payload.get("identity"), dict)
        or not payload["identity"]
    ):
        raise ValueError("Native codegen identity does not match the selected target")
    return canonical_json_sha256(payload)


def _backend_codegen_env_inputs(
    *,
    env: Mapping[str, str] | None = None,
) -> dict[str, str | bool]:
    source = (
        env if env is not None else native_runtime_codegen_environment(os.environ, None)
    )
    return codegen_environment_inputs(env=source)


_BACKEND_COMPILER_FINGERPRINT_ENV = "MOLT_BACKEND_COMPILER_FINGERPRINT"


def _backend_environment_with_compiler_fingerprint(
    base_env: Mapping[str, str],
    fingerprint: str | None,
) -> dict[str, str]:
    backend_env = dict(base_env)
    if fingerprint:
        backend_env[_BACKEND_COMPILER_FINGERPRINT_ENV] = fingerprint
    else:
        backend_env.pop(_BACKEND_COMPILER_FINGERPRINT_ENV, None)
    return backend_env


def _backend_request_environment(
    base: Mapping[str, str],
    *,
    entry_module: str | None,
    stdlib_object_path: Path | None = None,
    stdlib_object_cache_key: str | None = None,
    stdlib_object_manifest: str | None = None,
    stdlib_modules_json: str | None = None,
) -> dict[str, str]:
    """Apply this operation's native partition contract, never ambient custody.

    Cache construction calls this before the stdlib key/path exists. Its split
    boolean already belongs to the cache variant; no invented path enters the
    environment just to represent partition presence.
    """
    env = dict(base)
    for key in environment_keys("native_context", "native_partition", "native_reuse"):
        env.pop(key, None)
    selected = {
        "MOLT_ENTRY_MODULE": entry_module,
        "MOLT_STDLIB_OBJ": str(stdlib_object_path)
        if stdlib_object_path is not None
        else None,
        "MOLT_STDLIB_CACHE_KEY": stdlib_object_cache_key,
        "MOLT_STDLIB_CACHE_MANIFEST": stdlib_object_manifest,
        "MOLT_STDLIB_MODULES": stdlib_modules_json,
    }
    env.update((key, value) for key, value in selected.items() if value is not None)
    return env


def _backend_codegen_env_digest(
    *,
    is_wasm: bool,
    env: Mapping[str, str] | None = None,
) -> str:
    payload: dict[str, object] = {
        "schema": _BACKEND_CODEGEN_ENV_DIGEST_SCHEMA_VERSION,
        "target": "wasm" if is_wasm else "native",
        "inputs": _backend_codegen_env_inputs(env=env),
    }
    encoded = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def _native_object_codegen_env_digest(env: Mapping[str, str]) -> str:
    """Digest the settings a native object job reads, without program context."""
    payload: dict[str, object] = {
        "schema": _BACKEND_CODEGEN_ENV_DIGEST_SCHEMA_VERSION,
        "target": "native-object",
        "inputs": native_object_environment_inputs(env),
    }
    encoded = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def _backend_daemon_slot_payload(
    source: Mapping[str, str],
    project_root: Path,
    cargo_profile: str,
    *,
    target_triple: str | None,
    backend_features: tuple[str, ...],
) -> dict[str, object]:
    """The inputs that choose which daemon a build talks to, except the
    compiler. Two daemons with these inputs equal and different compilers are
    generations of one slot; only the newest serves (HF-998).

    The frontend's own source is not an input: the daemon runs none of it, and
    every artifact key it caches binds the IR payload it compiles."""
    return {
        "project_root": str(project_root.resolve()),
        "cargo_profile": cargo_profile,
        "process_environment": daemon_process_environment_inputs(source),
        "backend_features": sorted(backend_features),
        "emission_scope": validate_emission_scope(source.get("MOLT_EMISSION_SCOPE")),
        "suite_daemon_lease": source.get("MOLT_BACKEND_DAEMON_SUITE_LEASE", ""),
        "target_triple": target_triple,
    }


def _backend_daemon_slot_digest(
    project_root: Path,
    cargo_profile: str,
    *,
    env: Mapping[str, str] | None = None,
    target_triple: str | None = None,
    backend_features: tuple[str, ...] = _DEFAULT_BACKEND_FEATURES,
) -> _daemon_custody.BackendDaemonSlotDigest:
    """The slot one live daemon serves: the slot inputs plus the session that
    owns the daemon's socket. A successor retires every older generation of
    its slot once it answers ready.

    Raises: CompilerIdentityError when an input is invalid."""
    source = backend_process_environment(os.environ if env is None else env)
    try:
        payload = {
            "schema": _DAEMON_CONFIG_DIGEST_SCHEMA_VERSION,
            "slot": _backend_daemon_slot_payload(
                source,
                project_root,
                cargo_profile,
                target_triple=target_triple,
                backend_features=backend_features,
            ),
            "session_id": _molt_session_id() or "",
        }
    except ValueError as exc:
        raise CompilerIdentityError(f"Daemon slot identity: {exc}") from exc
    return _daemon_custody.BackendDaemonSlotDigest(canonical_json_sha256(payload))


def _backend_daemon_config_digest(
    project_root: Path,
    cargo_profile: str,
    *,
    env: Mapping[str, str] | None = None,
    backend_bin: Path | None = None,
    backend_binary_observation: StableRegularFileObservation | None = None,
    target_triple: str | None = None,
    backend_features: tuple[str, ...] = _DEFAULT_BACKEND_FEATURES,
) -> str:
    # A build passes its backend environment; daemon housekeeping passes none.
    # Both resolve the cache root the same way, so both name one daemon.
    source = backend_process_environment(os.environ if env is None else env)
    try:
        installed = installed_compiler_admission(
            project_root, backend_features, cargo_profile
        )
        if (
            installed is not None
            and backend_bin is not None
            and backend_bin != installed.compiler.binary
        ):
            raise CompilerIdentityError(
                "Daemon compiler differs from admitted installation"
            )
        # Admission already binds compiler source, prepared Cargo inputs and bytes.
        # Preserve request codegen/runtime ABI identity, without rescanning sources
        # or resolving the same developer plan a second time for daemon selection.
        compiler = (
            installed.fingerprint
            if installed is not None
            else source.get("MOLT_BACKEND_COMPILER_FINGERPRINT", "")
        )
        if not compiler:
            # A build always passes its admitted compiler fingerprint, which
            # binds its Rust CPU policy. Without one there is no build
            # request, so the identity names the baseline compiler.
            compiler = _cache_fingerprint(
                backend_features=backend_features,
                env=source,
                cargo_profile=cargo_profile,
                rust_cpu=RustCpuPolicy.BASELINE,
            )
        payload: dict[str, object] = {
            "schema": _DAEMON_CONFIG_DIGEST_SCHEMA_VERSION,
            "slot": _backend_daemon_slot_payload(
                source,
                project_root,
                cargo_profile,
                target_triple=target_triple,
                backend_features=backend_features,
            ),
            "backend_compiler_fingerprint": compiler,
        }
        if backend_bin is not None:
            observation = (
                installed.binary_observation
                if installed is not None
                else backend_binary_observation
            )
            payload["backend_binary"] = identify_backend_binary(
                backend_bin, observed=observation
            )
        return canonical_json_sha256(payload)
    except CompilerIdentityError:
        raise
    except (OSError, ValueError) as exc:
        raise CompilerIdentityError(f"Daemon compiler identity: {exc}") from exc


def _short_backend_daemon_socket_dir(default_dir: Path) -> Path:
    return _short_backend_daemon_socket_dir_impl(
        default_dir,
        path_exceeds_limit=_unix_socket_path_exceeds_limit,
    )


@typed_cache(maxsize=256)
def _backend_daemon_paths_cached(
    project_root_str: str,
    cargo_profile: str,
    config_digest: str | None,
    explicit_socket: str,
    socket_dir_override: str | None,
    build_state_root_str: str,
    tempdir_str: str,
    session_id: str | None = None,  # Must be in cache key for session isolation
) -> tuple[Path, Path, Path]:
    if not config_digest:
        raise CompilerIdentityError("Daemon paths require an admitted config digest")
    daemon_digest = config_digest
    return _backend_daemon_paths_bundle(
        project_root_str=project_root_str,
        cargo_profile=cargo_profile,
        config_digest=daemon_digest,
        explicit_socket=explicit_socket,
        socket_dir_override=socket_dir_override,
        build_state_root_str=build_state_root_str,
        tempdir_str=tempdir_str,
        session_id=session_id,
        cwd=Path.cwd(),
        path_exceeds_limit=_unix_socket_path_exceeds_limit,
    )


def _backend_daemon_socket_path(
    project_root: Path,
    cargo_profile: str,
    *,
    config_digest: str | None = None,
) -> Path:
    socket_path, _log_path, _pid_path = _backend_daemon_paths_cached(
        os.fspath(project_root),
        cargo_profile,
        config_digest or _backend_daemon_config_digest(project_root, cargo_profile),
        os.environ.get("MOLT_BACKEND_DAEMON_SOCKET", "").strip(),
        os.environ.get("MOLT_BACKEND_DAEMON_SOCKET_DIR"),
        os.fspath(_build_state_root(project_root)),
        tempfile.gettempdir(),
        session_id=_molt_session_id(),
    )
    # The default directory shortens to /tmp/molt-backend-daemon when the
    # temporary directory is too long for a Unix socket: a typed placement.
    _storage_projection("backend-sockets", socket_path.parent).mkdir(
        parents=True, exist_ok=True
    )
    return socket_path


def _backend_daemon_log_path(
    project_root: Path,
    cargo_profile: str,
    *,
    config_digest: str | None = None,
) -> Path:
    _socket_path, log_path, _pid_path = _backend_daemon_paths_cached(
        os.fspath(project_root),
        cargo_profile,
        config_digest or _backend_daemon_config_digest(project_root, cargo_profile),
        os.environ.get("MOLT_BACKEND_DAEMON_SOCKET", "").strip(),
        os.environ.get("MOLT_BACKEND_DAEMON_SOCKET_DIR"),
        os.fspath(_build_state_root(project_root)),
        tempfile.gettempdir(),
        session_id=_molt_session_id(),
    )
    log_path.parent.mkdir(parents=True, exist_ok=True)
    return log_path


def _backend_daemon_identity_path(
    project_root: Path,
    cargo_profile: str,
    *,
    config_digest: str | None = None,
) -> Path:
    _socket_path, _log_path, identity_path = _backend_daemon_paths_cached(
        os.fspath(project_root),
        cargo_profile,
        config_digest or _backend_daemon_config_digest(project_root, cargo_profile),
        os.environ.get("MOLT_BACKEND_DAEMON_SOCKET", "").strip(),
        os.environ.get("MOLT_BACKEND_DAEMON_SOCKET_DIR"),
        os.fspath(_build_state_root(project_root)),
        tempfile.gettempdir(),
        session_id=_molt_session_id(),
    )
    identity_path.parent.mkdir(parents=True, exist_ok=True)
    return identity_path


_BackendDaemonIdentity = _daemon_custody.BackendDaemonIdentity


def _read_backend_daemon_identity(
    identity_path: Path,
) -> _BackendDaemonIdentity | None:
    return _daemon_custody.read_backend_daemon_identity(identity_path)


def _write_backend_daemon_identity(
    identity_path: Path,
    identity: _BackendDaemonIdentity,
) -> None:
    _daemon_custody.write_backend_daemon_identity(identity_path, identity)


def _remove_backend_daemon_identity(identity_path: Path) -> None:
    _daemon_custody.remove_backend_daemon_identity(identity_path)


def _sweep_orphaned_backend_daemon_locks(
    project_root: Path,
    *,
    include_other_sessions: bool = True,
) -> int:
    """Remove identity files whose recorded daemon process is dead or foreign.

    Returns the number of orphan lock files that were cleaned up. This
    targets the multi-session corruption scenario where an agent session is
    SIGKILLed mid-build and leaves a daemon sidecar behind. Live backend
    daemons are never disturbed; files whose identity does not correspond to
    a live process, is unreadable, or points at a non-daemon process are removed.

    When ``include_other_sessions`` is True, project only known sibling
    Cargo targets through the same build-state authority. Never scan the
    hashed control namespace as a directory wildcard.
    """
    from molt import process_model

    cleaned = 0

    candidate_roots: list[Path] = []
    own_root = _build_state_root(project_root) / "backend_daemon"
    candidate_roots.append(own_root)

    if (
        include_other_sessions
        and not os.environ.get("MOLT_BUILD_STATE_DIR", "").strip()
    ):
        # An explicit override cannot be inferred for another session. Sibling
        # sessions may come from a bare CLI run, this process's rule, or a run
        # context with an artifact root.
        bases = [project_root, project_cargo_target_base(project_root, os.environ)]
        artifact = configured_artifact_root(os.environ, relative_to=project_root)
        if artifact is not None:
            bases.append(artifact)
        sessions_roots = [
            session_targets_dir(target)
            for base in dict.fromkeys(bases)
            for target in checkout_cargo_target_roots(base, source_root=project_root)
        ]
        for sessions_root in dict.fromkeys(sessions_roots):
            try:
                session_dirs = (
                    list(sessions_root.iterdir())
                    if (
                        resolve_owned_path(sessions_root) == sessions_root
                        and sessions_root.is_dir()
                        and not is_link_like(sessions_root)
                    )
                    else []
                )
            except (OSError, ValueError):
                session_dirs = []
            for session_dir in session_dirs:
                if not session_dir.is_dir() or is_link_like(session_dir):
                    continue
                try:
                    sibling = (
                        build_state_root(
                            project_root=project_root,
                            cargo_target=session_dir,
                            environment=os.environ,
                        )
                        / "backend_daemon"
                    )
                except (OSError, ValueError):
                    continue
                if sibling != own_root and sibling not in candidate_roots:
                    candidate_roots.append(sibling)

    for daemon_root in candidate_roots:
        try:
            identity_files = list(daemon_root.glob("*.identity.json"))
            legacy_pid_files = list(daemon_root.glob("*.pid"))
        except OSError:
            continue
        for legacy_pid_file in legacy_pid_files:
            with contextlib.suppress(OSError):
                legacy_pid_file.unlink()
            cleaned += 1
        for identity_file in identity_files:
            identity = _read_backend_daemon_identity(identity_file)
            if identity is None:
                _remove_backend_daemon_identity(identity_file)
                cleaned += 1
                continue
            try:
                alive = process_model.pid_alive(identity.pid)
            except OSError:
                continue  # Preserve an identity whose process state is unknown.
            if alive:
                if _backend_daemon_identity_process_matches(identity):
                    continue
                _remove_backend_daemon_identity(identity_file)
                cleaned += 1
                continue
            # A daemon that retired removed its own socket. A socket left at
            # the path is a crashed daemon's or a successor's; the next start
            # there probes it before removing it.
            _remove_backend_daemon_identity(identity_file)
            cleaned += 1

    return cleaned


_BACKEND_DAEMON_ORPHAN_SWEEP_DONE: set[Path] = set()


def _sweep_orphaned_backend_daemon_locks_once(project_root: Path) -> None:
    """Run the orphan sweep at most once per (process, project_root).

    Cheap when no orphans exist, but we still don't want to walk
    the checkout target's ``sessions`` on every compile request. The set is keyed on the
    resolved project root so multi-project test runs still get one sweep
    each.
    """
    try:
        key = project_root.resolve()
    except OSError:
        key = project_root
    if key in _BACKEND_DAEMON_ORPHAN_SWEEP_DONE:
        return
    _BACKEND_DAEMON_ORPHAN_SWEEP_DONE.add(key)
    try:
        _sweep_orphaned_backend_daemon_locks(project_root)
    except Exception:
        # Sweep is best-effort — never block daemon spawn on cleanup errors.
        pass


def _backend_daemon_process_command(pid: int) -> _daemon_custody.ProcessCommand | None:
    return _daemon_custody._process_command(pid)


def _command_executable_matches_backend(
    executable: str,
    backend_bin: Path | None,
) -> bool:
    return _daemon_custody._command_executable_matches_backend(
        executable,
        backend_bin,
    )


def _backend_daemon_identity_process_matches(
    identity: _BackendDaemonIdentity,
) -> bool:
    return _daemon_custody._backend_daemon_identity_process_matches(
        identity,
        process_command=_backend_daemon_process_command,
    )


def _backend_daemon_health_probe(
    socket_path: Path,
    timeout: float | None,
) -> tuple[bool, dict[str, Any] | None]:
    if timeout is None:
        return _backend_daemon_ping_health(socket_path, timeout=None)
    return _backend_daemon_ping_health(socket_path, timeout=timeout)


def _backend_daemon_identity_is_verified(
    identity: _BackendDaemonIdentity,
    *,
    allow_health_probe: bool,
) -> bool:
    return _daemon_custody.backend_daemon_identity_is_verified(
        identity,
        allow_health_probe=allow_health_probe,
        health_probe=_backend_daemon_health_probe,
        process_command=_backend_daemon_process_command,
    )


def _backend_daemon_identity_matches_context(
    identity: _BackendDaemonIdentity,
    *,
    backend_bin: Path,
    socket_path: Path,
    project_root: Path,
    cargo_profile: str,
    config_digest: str | None,
) -> bool:
    return _daemon_custody.backend_daemon_identity_matches_context(
        identity,
        backend_bin=backend_bin,
        socket_path=socket_path,
        project_root=project_root,
        cargo_profile=cargo_profile,
        config_digest=config_digest,
    )


def resident_backend_daemon(
    *,
    project_root: Path,
    cargo_profile: str,
    target_triple: str,
    backend_features: tuple[str, ...],
    backend_bin: Path,
    compiler_fingerprint: str | None,
    backend_binary_observation: StableRegularFileObservation | None,
) -> _BackendDaemonIdentity | None:
    """Admit the existing compiler daemon before sending any source to it."""
    environment = _backend_environment_with_compiler_fingerprint(
        os.environ, compiler_fingerprint
    )
    config_digest = _backend_daemon_config_digest(
        project_root,
        cargo_profile,
        env=environment,
        backend_bin=backend_bin,
        backend_binary_observation=backend_binary_observation,
        target_triple=target_triple,
        backend_features=backend_features,
    )
    socket_path = _backend_daemon_socket_path(
        project_root, cargo_profile, config_digest=config_digest
    )
    identity = _read_backend_daemon_identity(
        _backend_daemon_identity_path(
            project_root, cargo_profile, config_digest=config_digest
        )
    )
    if (
        identity is not None
        and _backend_daemon_identity_matches_context(
            identity,
            backend_bin=backend_bin,
            socket_path=socket_path,
            project_root=project_root,
            cargo_profile=cargo_profile,
            config_digest=config_digest,
        )
        and _backend_daemon_identity_is_verified(identity, allow_health_probe=False)
    ):
        return identity
    return None


def _backend_daemon_identity_for_pid(
    pid: int,
    *,
    socket_path: Path,
    project_root: Path,
    cargo_profile: str,
    config_digest: str | None,
    slot_digest: _daemon_custody.BackendDaemonSlotDigest | None,
    backend_bin: Path,
    environ: Mapping[str, str] | None = None,
) -> _BackendDaemonIdentity:
    return _daemon_custody.backend_daemon_identity_for_pid(
        pid=pid,
        socket_path=socket_path,
        project_root=project_root,
        cargo_profile=cargo_profile,
        config_digest=config_digest,
        slot_digest=slot_digest,
        backend_bin=backend_bin,
        process_command=_backend_daemon_process_command,
        environ=environ,
    )


def _backend_daemon_identity_from_health(
    health: dict[str, Any] | None,
    *,
    socket_path: Path,
    project_root: Path,
    cargo_profile: str,
    config_digest: str | None,
    slot_digest: _daemon_custody.BackendDaemonSlotDigest | None,
    backend_bin: Path,
    environ: Mapping[str, str] | None = None,
) -> _BackendDaemonIdentity | None:
    return _daemon_custody.backend_daemon_identity_from_health(
        health,
        socket_path=socket_path,
        project_root=project_root,
        cargo_profile=cargo_profile,
        config_digest=config_digest,
        slot_digest=slot_digest,
        backend_bin=backend_bin,
        process_command=_backend_daemon_process_command,
        environ=environ,
    )


def _backend_daemon_request_bytes(
    socket_path: Path,
    data: bytes,
    *,
    timeout: float | None,
    daemon_identity: _BackendDaemonIdentity | None = None,
    project_root: Path | None = None,
) -> tuple[dict[str, Any] | None, str | None]:
    request_sentinel = None
    if project_root is not None:
        try:
            harness_memory_guard = _load_cli_harness_memory_guard(project_root)
            guard_context = harness_memory_guard.HarnessExecutionContext.from_env(
                "MOLT_BUILD",
                os.environ,
                repo_root=project_root,
            )
            request_sentinel = guard_context.start_repo_sentinel(
                label=(
                    "backend_daemon_request"
                    if daemon_identity is None
                    else f"backend_daemon_request_{daemon_identity.pid}"
                ),
                drain_on_exit=False,
                drain_until_clean_sec=0.0,
                drain_max_runtime_sec=0.0,
            )
        except RuntimeError:
            raise
        except Exception as exc:
            return None, f"backend daemon request memory guard failed: {exc}"
    try:
        try:
            af_unix = getattr(socket, "AF_UNIX", None)
            if af_unix is None:
                return (
                    None,
                    "backend daemon request requires a Python build with "
                    "AF_UNIX socket support",
                )
            with socket.socket(af_unix, socket.SOCK_STREAM) as sock:
                if timeout is not None or daemon_identity is not None:
                    sock.settimeout(timeout if timeout is not None else 1.0)
                sock.connect(str(socket_path))
                return _backend_daemon_request_on_socket(
                    sock,
                    data,
                    socket_path=socket_path,
                    shutdown_write=True,
                    daemon_identity=daemon_identity,
                )
        except OSError as exc:
            return None, f"backend daemon connection failed: {exc}"
    finally:
        if request_sentinel is not None:
            request_sentinel.__exit__(None, None, None)


def _backend_daemon_empty_response_error(
    socket_path: Path,
    daemon_identity: _BackendDaemonIdentity | None,
) -> str:
    base = "backend daemon returned empty response"
    if daemon_identity is None:
        return base
    verified_live = _backend_daemon_identity_is_verified(
        daemon_identity,
        allow_health_probe=False,
    )
    log_path = _backend_daemon_log_path(
        daemon_identity.project_root,
        daemon_identity.cargo_profile,
        config_digest=daemon_identity.config_digest,
    )
    details = (
        f"{base} (pid={daemon_identity.pid}, "
        f"verified_live={str(verified_live).lower()}, "
        f"socket={socket_path}, log={log_path})"
    )
    log_tail = _backend_daemon_log_tail(log_path)
    if log_tail:
        return f"{details}\nLast daemon log lines:\n{log_tail}"
    return f"{details}\n(no daemon log output captured at {log_path})"


def _backend_daemon_request_on_socket(
    sock: socket.socket,
    data: bytes,
    *,
    socket_path: Path | None = None,
    shutdown_write: bool,
    daemon_identity: _BackendDaemonIdentity | None = None,
) -> tuple[dict[str, Any] | None, str | None]:
    raw, error = read_backend_daemon_frame(
        sock,
        data,
        socket_path=socket_path,
        shutdown_write=shutdown_write,
        daemon_identity=daemon_identity,
    )
    if raw is None:
        return None, error
    try:
        response = json.loads(raw)
    except json.JSONDecodeError as exc:
        return None, f"backend daemon returned invalid JSON: {exc}"
    if not isinstance(response, dict):
        return None, "backend daemon returned non-object response"
    return response, None


def read_backend_daemon_frame(
    sock: socket.socket,
    data: bytes,
    *,
    socket_path: Path | None = None,
    shutdown_write: bool,
    daemon_identity: _BackendDaemonIdentity | None = None,
) -> tuple[bytearray | None, str | None]:
    """Exchange one daemon frame; the caller owns typed response admission."""
    try:
        sock.sendall(data)
        if shutdown_write:
            sock.shutdown(socket.SHUT_WR)
        raw = bytearray()
        recv_buffer = bytearray(65536)
        recv_view = memoryview(recv_buffer)
        while True:
            try:
                received = sock.recv_into(recv_view)
            except socket.timeout as exc:
                if daemon_identity is not None:
                    if not _backend_daemon_identity_is_verified(
                        daemon_identity,
                        allow_health_probe=False,
                    ):
                        return None, "backend daemon died while request was in flight"
                    continue
                return None, f"backend daemon connection failed: {exc}"
            if received == 0:
                break
            end = recv_buffer.find(b"\n", 0, received)
            raw.extend(recv_view[: received if end < 0 else end + 1])
            if end >= 0:
                break
    except OSError as exc:
        return None, f"backend daemon connection failed: {exc}"
    if not raw or all(byte in b" \t\r\n" for byte in raw):
        return None, _backend_daemon_empty_response_error(
            socket_path or Path("."),
            daemon_identity,
        )
    return raw, None


def _backend_daemon_request(
    socket_path: Path,
    payload: dict[str, Any],
    *,
    timeout: float | None,
) -> tuple[dict[str, Any] | None, str | None]:
    data, encode_err = _backend_daemon_request_payload_bytes(payload)
    if encode_err is not None:
        return None, encode_err
    assert data is not None
    return _backend_daemon_request_bytes(socket_path, data, timeout=timeout)


def _backend_daemon_request_payload_bytes(
    payload: dict[str, Any],
) -> tuple[bytes | None, str | None]:
    try:
        encoded = json.dumps(
            payload,
            default=_json_ir_default,
            separators=(",", ":"),
        ).encode("utf-8")
    except (TypeError, ValueError) as exc:
        return None, f"backend daemon request encode failed: {exc}"
    return encoded + b"\n", None


class _LeaseWriter:
    def __init__(self, handle: BinaryIO):
        self.handle = handle
        self.digest = hashlib.sha256()
        self.size = 0

    def write(self, data: bytes, /) -> None:
        written = self.handle.write(data)
        if written != len(data):
            raise OSError("short backend IR lease write")
        self.digest.update(data)
        self.size += written


def _write_backend_ir_lease(
    project_root: Path,
    program: BackendIrProgram,
    shipped: Collection[int] | None = None,
    *,
    bind_input: bool = False,
) -> BackendIrLease:
    """Publish one uniquely named IR lease; a failed write leaves no file.

    The lease ships the bodies at ``shipped``; ``None`` ships every body.
    """
    lease_dir = backend_ir_lease_dir(project_root)
    lease_dir.mkdir(parents=True, exist_ok=True)
    lease_path = lease_dir / f"ir-{os.getpid()}-{uuid.uuid4().hex}.msgpack"
    handle = lease_path.open("xb")
    try:
        with handle:
            if not bind_input:
                program.write(handle, shipped)
                return BackendIrLease(lease_path)
            writer = _LeaseWriter(handle)
            program.write(writer, shipped)
            return BackendIrLease(
                lease_path,
                BackendAddressedProgramInput(
                    writer.digest.hexdigest(), writer.size, program.digest_hex()
                ),
            )
    except BaseException:
        # The IR streams body by body, so an encoder error can stop it
        # midway. Nothing returned the path yet, so nothing else owns it.
        lease_path.unlink(missing_ok=True)
        raise


def _backend_daemon_artifact_contract_error(
    artifact_contract: BackendArtifactContract, *, shared_stdlib: bool
) -> str | None:
    if not (artifact_contract.is_native or artifact_contract.is_wasm):
        return (
            "Backend daemon supports only native or WASM artifacts, not "
            f"{artifact_contract.kind.value} output"
        )
    try:
        artifact_contract.validate_shared_stdlib(enabled=shared_stdlib)
    except ValueError as error:
        return str(error)
    return None


def _backend_daemon_compile_request_bytes(
    *,
    ir_path: Path | None,
    probe_function_digests: str | None = None,
    prepared_generation: int | None = None,
    backend_output: Path,
    artifact_contract: BackendArtifactContract,
    cache_key: str | None,
    function_cache_key: str | None,
    config_digest: str | None,
    skip_module_output_if_synced: bool,
    skip_function_output_if_synced: bool,
    entry_module: str | None = None,
    stdlib_object_path: Path | None = None,
    stdlib_object_cache_key: str | None = None,
    stdlib_object_manifest: str | None = None,
    stdlib_modules_json: str | None = None,
    include_health: bool = False,
    native_runtime_codegen_binding: RuntimeCallableBinding | None = None,
    request_environment: Mapping[str, str],
) -> tuple[bytes | None, str | None]:
    contract_error = _backend_daemon_artifact_contract_error(
        artifact_contract,
        shared_stdlib=bool(
            stdlib_object_path
            or stdlib_object_cache_key
            or stdlib_object_manifest
            or stdlib_modules_json
        ),
    )
    if contract_error is not None:
        return None, contract_error
    if (
        artifact_contract.native_job_kind is not None
        and native_runtime_codegen_binding is None
    ):
        return None, "native backend request requires a runtime codegen binding"
    effective_cache_key = _backend_artifact_source_key(
        cache_key,
        stdlib_object_cache_key=stdlib_object_cache_key,
        artifact_contract=artifact_contract,
    )
    effective_function_cache_key = _backend_artifact_source_key(
        function_cache_key,
        stdlib_object_cache_key=stdlib_object_cache_key,
        artifact_contract=artifact_contract,
    )
    job: dict[str, Any] = {
        "id": "job0",
        "target_triple": artifact_contract.target_triple,
        "output": str(backend_output),
        "cache_key": effective_cache_key,
        "function_cache_key": effective_function_cache_key,
        "skip_module_output_if_synced": skip_module_output_if_synced,
        "skip_function_output_if_synced": skip_function_output_if_synced,
    }
    if artifact_contract.native_job_kind is not None:
        job["native_output_kind"] = artifact_contract.native_job_kind.value
    # A held generation already owns the admitted program on this connection.
    if prepared_generation is not None:
        if ir_path is not None or probe_function_digests is not None:
            return None, "a prepared generation cannot carry a second IR source"
        job["prepared_generation"] = prepared_generation
    else:
        if (ir_path is None) == (probe_function_digests is None):
            return None, "a backend daemon job is either a digest probe or a lease"
        if ir_path is None:
            job["probe_cache_only"] = True
            job["function_digests"] = probe_function_digests
        else:
            job["ir_path"] = str(ir_path)
    jobs: list[dict[str, Any]] = [job]
    payload: dict[str, Any] = {
        "version": BACKEND_DAEMON_PROTOCOL_VERSION,
        "jobs": jobs,
    }
    if config_digest:
        payload["config_digest"] = config_digest
    if include_health:
        payload["include_health"] = True
    # Pass through optimization-relevant env vars so the daemon applies
    # them per-request (the daemon process inherits env from startup,
    # not from the build request). The caller supplies the build's own
    # mapping, so its codegen selection reaches the daemon explicitly.
    env_passthrough = request_environment_inputs(
        _backend_request_environment(
            request_environment,
            entry_module=entry_module or None,
            stdlib_object_path=stdlib_object_path,
            stdlib_object_cache_key=stdlib_object_cache_key,
            stdlib_object_manifest=stdlib_object_manifest,
            stdlib_modules_json=stdlib_modules_json,
        )
    )
    # Callable inputs are selected by this operation's binding, never ambient
    # Python process state. Rust admits the exact supplied bytes before parsing.
    try:
        env_passthrough = native_runtime_codegen_environment(
            env_passthrough, native_runtime_codegen_binding
        )
    except (OSError, ValueError) as exc:
        return None, f"native callable dispatch admission failed: {exc}"
    if env_passthrough:
        payload["env"] = env_passthrough
    return _backend_daemon_request_payload_bytes(payload)


def _backend_daemon_health_from_response(
    response: dict[str, Any],
) -> dict[str, Any] | None:
    raw = response.get("health")
    if not isinstance(raw, dict):
        return None
    health: dict[str, Any] = {}
    int_fields = {
        "protocol_version",
        "pid",
        "uptime_ms",
        "cache_entries",
        "resident_functions",
        "cache_bytes",
        "cache_max_bytes",
        "request_limit_bytes",
        "max_jobs",
        "requests_total",
        "jobs_total",
        "cache_hits",
        "cache_misses",
        "active_jobs",
    }
    for field_name in int_fields:
        value = raw.get(field_name)
        if isinstance(value, int):
            health[field_name] = value
    string_fields = {
        "spawn_config_digest",
        "active_config_digest",
    }
    for field_name in string_fields:
        value = raw.get(field_name)
        if isinstance(value, str) and value:
            health[field_name] = value
    retiring = raw.get("retiring")
    if isinstance(retiring, bool):
        health["retiring"] = retiring
    return health or None


def _backend_daemon_text_field(
    payload: Mapping[str, Any],
    field_name: str,
) -> str | None:
    value = payload.get(field_name)
    if not isinstance(value, str):
        return None
    value = value.strip()
    return value or None


def _backend_daemon_response_failure_message(response: Mapping[str, Any]) -> str:
    """The reason a refused daemon response gives (``ok`` is false).

    The daemon names every failed job and its reason in ``error``
    (``daemon_jobs_response``). A refusal without one breaks the protocol, and
    the message says so with the response itself, never a generic default.
    """
    reason = _backend_daemon_text_field(response, "error")
    if reason is not None:
        return reason
    return (
        "backend daemon protocol violation: a refused response gave no reason: "
        + json.dumps(response, sort_keys=True, default=str)[:4000]
    )


def _backend_daemon_ping_health(
    socket_path: Path, *, timeout: float | None
) -> tuple[bool, dict[str, Any] | None]:
    payload = {"version": BACKEND_DAEMON_PROTOCOL_VERSION, "ping": True}
    response, err = _backend_daemon_request(socket_path, payload, timeout=timeout)
    if err is not None or response is None:
        return False, None
    health = _backend_daemon_health_from_response(response)
    return bool(response.get("ok")) and bool(response.get("pong")), health


def backend_daemon_health(
    socket_path: Path, *, timeout: float | None
) -> dict[str, Any] | None:
    """The daemon's health report, or ``None`` when it does not answer."""
    ready, health = _backend_daemon_ping_health(socket_path, timeout=timeout)
    return health if ready else None


def retire_backend_daemon(socket_path: Path, *, timeout: float | None) -> bool:
    """Ask the daemon to retire: it unlinks its socket, so the next build starts
    a fresh daemon, finishes the connections it accepted, and exits. Work in
    flight completes; nothing is killed."""
    payload = {"version": BACKEND_DAEMON_PROTOCOL_VERSION, "retire": True}
    response, err = _backend_daemon_request(socket_path, payload, timeout=timeout)
    if err is not None or response is None or not response.get("ok"):
        return False
    health = _backend_daemon_health_from_response(response)
    return health is not None and health.get("retiring") is True


def _retire_recorded_backend_daemons(
    daemon_root: Path,
    project_root: Path,
    select: Callable[[_BackendDaemonIdentity], bool],
    *,
    timeout: float,
) -> tuple[int, ...]:
    """Ask each live daemon recorded under ``daemon_root`` that serves
    ``project_root`` and that ``select`` names to retire. Retirement drains,
    so a build still connected completes; nothing is signalled. Returns the
    pids that acknowledged."""
    root = project_root.resolve()
    retired: list[int] = []
    for record in _daemon_custody.iter_backend_daemon_identity_records(daemon_root):
        identity = record.identity
        if (
            identity.project_root.resolve() != root
            or not select(identity)
            # A daemon without its socket is already retiring.
            or not identity.socket_path.exists()
            or not _backend_daemon_identity_is_verified(
                identity, allow_health_probe=False
            )
        ):
            continue
        if retire_backend_daemon(identity.socket_path, timeout=timeout):
            retired.append(identity.pid)
    return tuple(retired)


def retire_project_backend_daemons(
    project_root: Path, env: Mapping[str, str], *, timeout: float = 2.0
) -> tuple[int, ...]:
    """Ask each live daemon that serves ``project_root`` to retire.

    A retired checkout's daemons would otherwise hold their memory until their
    idle timeout. Returns the pids that acknowledged.
    """
    root = project_root.resolve()
    return _retire_recorded_backend_daemons(
        _daemon_custody.backend_daemon_root_from_env(env, project_root=root),
        root,
        lambda _identity: True,
        timeout=timeout,
    )


def _retire_superseded_backend_daemons(
    daemon_root: Path,
    project_root: Path,
    *,
    slot_digest: _daemon_custody.BackendDaemonSlotDigest,
    successor_config_digest: str,
    timeout: float = 0.5,
) -> tuple[int, ...]:
    """Retire the older generations of a slot whose successor answered ready.

    Requires: the successor with ``successor_config_digest`` answers ready.
    Ensures: every other verified daemon recorded with ``slot_digest`` was
    asked to retire (it drains). A record without a slot belongs to none and
    is left to its idle timeout. Returns the pids that acknowledged; a daemon
    that does not answer is skipped."""
    return _retire_recorded_backend_daemons(
        daemon_root,
        project_root,
        lambda identity: (
            identity.slot_digest == slot_digest
            and identity.config_digest != successor_config_digest
        ),
        timeout=timeout,
    )


def _backend_daemon_wait_until_ready(
    socket_path: Path,
    *,
    ready_timeout: float | None,
    probe_timeout: float | None = None,
) -> tuple[bool, dict[str, Any] | None]:
    deadline = (
        time.monotonic() + max(0.05, ready_timeout)
        if ready_timeout is not None
        else None
    )
    while deadline is None or time.monotonic() < deadline:
        ready, health = _backend_daemon_ping_health(socket_path, timeout=probe_timeout)
        # A daemon answers ping at every protocol version, so any client can
        # see and retire it; it serves jobs only at its own version.
        if ready and (
            health is None
            or health.get("protocol_version", BACKEND_DAEMON_PROTOCOL_VERSION)
            == BACKEND_DAEMON_PROTOCOL_VERSION
        ):
            return True, health
        time.sleep(0.05)
    return False, None


def _backend_daemon_retryable_error(error: str | None) -> bool:
    if not error:
        return False
    lowered = error.lower()
    return (
        "connection failed" in lowered
        or "died while request was in flight" in lowered
        or "empty response" in lowered
        or "invalid json" in lowered
        or "unsupported protocol version" in lowered
        or "missing job results" in lowered
        or "output is missing" in lowered
    )


def _backend_daemon_allocator_environment(platform: str) -> dict[str, str]:
    """The allocator settings of a long-lived daemon on ``platform``.

    On macOS, libmalloc keeps the freed transient of each compile (the
    decoded program and the compile working set) as dirty footprint until
    memory pressure: 300-850 MB idle for the seven-import program after its
    resident store shrank to 44 MB (HF-887 S1). ``MallocSpaceEfficient``
    returns freed pages eagerly: idle footprint 38-41 MB, lifetime maximum
    523-528 MB against 640-642 MB, and +2.3% daemon instructions per edit in
    an interleaved on/off A/B (3 pairs, 2026-11-29). One-shot backends exit
    after their compile and keep the default. glibc returns large freed
    blocks by ``munmap`` already, so Linux sets nothing."""
    return {"MallocSpaceEfficient": "1"} if platform == "darwin" else {}


def _start_backend_daemon(
    backend_bin: Path,
    socket_path: Path,
    *,
    cargo_profile: str,
    project_root: Path,
    config_digest: str | None,
    slot_digest: _daemon_custody.BackendDaemonSlotDigest | None,
    startup_timeout: float | None,
    json_output: bool,
    warnings: list[str],
    backend_env: Mapping[str, str] | None = None,
) -> bool:
    def _report_daemon_issue(message: str) -> None:
        if json_output:
            warnings.append(message)
        else:
            print(message, file=sys.stderr)

    if _unix_socket_path_exceeds_limit(socket_path):
        _report_daemon_issue(_backend_daemon_socket_path_error(socket_path))
        return False
    startup_wait = startup_timeout if startup_timeout is not None else None
    identity_path = _backend_daemon_identity_path(
        project_root,
        cargo_profile,
        config_digest=config_digest,
    )
    log_path = _backend_daemon_log_path(
        project_root,
        cargo_profile,
        config_digest=config_digest,
    )
    from molt.backend_daemon_suite_custody import persistent_daemon_paths_allowed

    path_env = os.environ if backend_env is None else backend_env
    persistent_paths = [project_root, backend_bin, socket_path, identity_path, log_path]
    if path_env.get("MOLT_BACKEND_DAEMON_SUITE_LEASE"):
        persistent_paths.append(Path(path_env["MOLT_BACKEND_DAEMON_SUITE_LEASE"]))
    if not persistent_daemon_paths_allowed(path_env, persistent_paths):
        _report_daemon_issue(
            "Backend daemon paths depend on command scratch; using one-shot backend compile."
        )
        return False
    # Cheap, idempotent cross-session orphan sweep. Verified live daemons are
    # never disturbed. Suppress for the common case where the current identity
    # is already alive — that path will short-circuit below.
    _sweep_orphaned_backend_daemon_locks_once(project_root)

    def publish_ready_custody() -> bool:
        custody_env = backend_env if backend_env is not None else os.environ
        if not custody_env.get("MOLT_BACKEND_DAEMON_SUITE_LEASE"):
            return True
        from molt.backend_daemon_suite_custody import acknowledge_started_daemon

        ready_identity = _read_backend_daemon_identity(identity_path)
        return ready_identity is not None and acknowledge_started_daemon(
            custody_env, project_root=project_root, daemon_pid=ready_identity.pid
        )

    existing_identity = _read_backend_daemon_identity(identity_path)
    if existing_identity is not None:
        if not _backend_daemon_identity_matches_context(
            existing_identity,
            backend_bin=backend_bin,
            socket_path=socket_path,
            project_root=project_root,
            cargo_profile=cargo_profile,
            config_digest=config_digest,
        ):
            _report_daemon_issue(
                "Ignoring stale backend daemon identity "
                f"{identity_path}; recorded context no longer matches "
                f"{backend_bin.name} --daemon --socket {socket_path}."
            )
            _remove_backend_daemon_identity(identity_path)
            existing_identity = None
        elif _backend_daemon_identity_is_verified(
            existing_identity,
            allow_health_probe=True,
        ):
            if socket_path.exists():
                probe_window = _backend_daemon_spawn_probe_timeout(startup_wait)
                ready, _ = _backend_daemon_wait_until_ready(
                    socket_path,
                    ready_timeout=probe_window,
                    probe_timeout=probe_window,
                )
                if ready:
                    return publish_ready_custody()
                # A verified daemon that misses the short startup probe may
                # simply be inside a long synchronous compile. Treat the
                # identity as authoritative and let the compile request
                # queue on that socket; restarting here can orphan a busy
                # daemon and submit the same heavy full-IR request twice.
                return publish_ready_custody()
            # The daemon unlinks its socket only when it retires, on request
            # or when idle, and then exits once its accepted connections
            # finish. Start its successor, whose identity replaces this
            # record; never stop the draining daemon.
            existing_identity = None
        else:
            # The daemon exited. A clean retirement removed its socket; a
            # socket left behind is reported and removed below.
            _remove_backend_daemon_identity(identity_path)
            existing_identity = None
    try:
        if socket_path.exists():
            socket_identity = _read_backend_daemon_identity(identity_path)
            _daemon_alive = socket_identity is not None and (
                _backend_daemon_identity_matches_context(
                    socket_identity,
                    backend_bin=backend_bin,
                    socket_path=socket_path,
                    project_root=project_root,
                    cargo_profile=cargo_profile,
                    config_digest=config_digest,
                )
                and _backend_daemon_identity_is_verified(
                    socket_identity,
                    allow_health_probe=True,
                )
            )
            probe_window = _backend_daemon_spawn_probe_timeout(startup_wait)
            # A live PID is not enough to trust the socket. If the socket
            # cannot answer a short probe, treat it as stale and restart.
            if _daemon_alive:
                ready, _ = _backend_daemon_wait_until_ready(
                    socket_path,
                    ready_timeout=probe_window,
                    probe_timeout=probe_window,
                )
                if ready:
                    return publish_ready_custody()
                message = (
                    f"Backend daemon socket {socket_path} existed but did not answer "
                    f"readiness probes within {probe_window:.2f}s; "
                    "removing stale socket."
                )
            else:
                # Quick single-shot probe in case an orphaned daemon is
                # still listening (PID file was lost but process lives).
                ready, health = _backend_daemon_wait_until_ready(
                    socket_path,
                    ready_timeout=probe_window,
                    probe_timeout=probe_window,
                )
                if ready:
                    adopted_identity = _backend_daemon_identity_from_health(
                        health,
                        socket_path=socket_path,
                        project_root=project_root,
                        cargo_profile=cargo_profile,
                        config_digest=config_digest,
                        slot_digest=slot_digest,
                        backend_bin=backend_bin,
                        environ=backend_env,
                    )
                    if adopted_identity is not None:
                        _write_backend_daemon_identity(
                            identity_path,
                            adopted_identity,
                        )
                        from molt.backend_daemon_suite_custody import (
                            acknowledge_started_daemon,
                        )

                        if not acknowledge_started_daemon(
                            backend_env if backend_env is not None else os.environ,
                            project_root=project_root,
                            daemon_pid=adopted_identity.pid,
                        ):
                            return False
                        return publish_ready_custody()
                message = (
                    f"Removed stale daemon socket {socket_path.name} "
                    f"(no live daemon process found)."
                )
            log_tail = _backend_daemon_log_tail(log_path)
            if log_tail:
                message = f"{message}\nLast daemon log lines:\n{log_tail}"
            _report_daemon_issue(message)
            socket_path.unlink()
    except OSError:
        pass
    try:
        socket_path.with_suffix(".redirect").unlink()
    except OSError:
        pass
    daemon_pid: int | None = None
    daemon_proc: subprocess.Popen[bytes] | None = None
    daemon_env = backend_process_environment(
        os.environ if backend_env is None else backend_env
    )
    harness_memory_guard = _load_cli_harness_memory_guard(project_root)
    daemon_context = harness_memory_guard.HarnessExecutionContext.from_env(
        "MOLT_BUILD",
        daemon_env,
        repo_root=project_root,
    )
    daemon_env = dict(daemon_context.env)
    if daemon_env.get("MOLT_BACKEND_DAEMON_SUITE_LEASE"):
        from molt.backend_daemon_suite_custody import persistent_daemon_env

        daemon_env = persistent_daemon_env(daemon_env)
    if config_digest:
        daemon_env["MOLT_BACKEND_DAEMON_CONFIG_DIGEST"] = config_digest
    daemon_env.update(_backend_daemon_allocator_environment(sys.platform))
    daemon_popen_kwargs: dict[str, Any] = {"start_new_session": True}
    daemon_popen_kwargs.update(daemon_context.process_group_kwargs())
    daemon_sentinel = daemon_context.start_repo_sentinel(
        label="backend_daemon_start",
        drain_on_exit=False,
        drain_until_clean_sec=0.0,
        drain_max_runtime_sec=_backend_daemon_spawn_probe_timeout(startup_wait) + 1.0,
    )
    try:
        try:
            log_path.parent.mkdir(parents=True, exist_ok=True)
            # Rotate the log if it has grown beyond the configured cap before the
            # new daemon starts appending. Long-running multi-session repos see
            # daemon logs grow to tens of megabytes otherwise, which slows down
            # post-mortem tail reads and bloats the artifact root.
            _rotate_backend_daemon_log_if_large(log_path)
            # Propagate all environment variables to the daemon so that
            # debug env vars (MOLT_TRACE_EQ, MOLT_DEBUG_EXCEPTION_FLOW etc.)
            # reach the backend process. Daemon stderr goes to the log file
            # so it's always available for post-mortem debugging.
            with log_path.open("ab") as log_file:
                # The daemon is launched in bytes mode (no ``text``/``encoding``
                # arg here or in ``daemon_popen_kwargs``, which only carries OS
                # process-group controls — ``start_new_session`` / ``preexec_fn``
                # / ``creationflags``).  Splatting the ``dict[str, Any]`` of those
                # controls erases Popen's bytes-vs-text overload for the checker,
                # which then infers ``Popen[str]``; cast restores the proven
                # ``Popen[bytes]`` the declared ``daemon_proc`` slot expects.
                daemon_proc = cast(
                    "subprocess.Popen[bytes]",
                    subprocess.Popen(
                        [
                            str(backend_bin),
                            "--daemon",
                            "--socket",
                            str(socket_path),
                            *(
                                ["--emission-scope", daemon_env["MOLT_EMISSION_SCOPE"]]
                                if daemon_env.get("MOLT_EMISSION_SCOPE")
                                else []
                            ),
                        ],
                        executable=native_popen_application(str(backend_bin)),
                        cwd=project_root,
                        stdout=log_file,
                        stderr=subprocess.STDOUT,
                        env=daemon_env,
                        **daemon_popen_kwargs,
                    ),
                )
                daemon_pid = daemon_proc.pid
                _write_backend_daemon_identity(
                    identity_path,
                    _backend_daemon_identity_for_pid(
                        daemon_pid,
                        socket_path=socket_path,
                        project_root=project_root,
                        cargo_profile=cargo_profile,
                        config_digest=config_digest,
                        slot_digest=slot_digest,
                        backend_bin=backend_bin,
                        environ=daemon_env,
                    ),
                )
                from molt.backend_daemon_suite_custody import acknowledge_started_daemon

                if not acknowledge_started_daemon(
                    backend_env if backend_env is not None else os.environ,
                    project_root=project_root,
                    daemon_pid=daemon_pid,
                ):
                    return False
        except OSError as exc:
            if daemon_pid is not None:
                _remove_backend_daemon_identity(identity_path)
            if not json_output:
                print(f"Failed to start backend daemon: {exc}", file=sys.stderr)
            return False
        ready, _ = _backend_daemon_wait_until_ready(
            socket_path,
            ready_timeout=_backend_daemon_spawn_probe_timeout(startup_wait),
            probe_timeout=None,
        )
        if ready:
            if slot_digest is not None and config_digest:
                # A new generation of this slot serves now (I4): its
                # predecessors would idle with their memory until timeout.
                _retire_superseded_backend_daemons(
                    identity_path.parent,
                    project_root,
                    slot_digest=slot_digest,
                    successor_config_digest=config_digest,
                )
            return publish_ready_custody()
        probe_window = _backend_daemon_spawn_probe_timeout(startup_wait)
        # Surface concrete subprocess status instead of a bare timeout. If the
        # daemon already exited (crash, missing dynamic dep, port conflict, etc.)
        # the returncode tells us so directly; otherwise we know it is still
        # running but unresponsive within the probe window.
        proc_status = "process status unavailable"
        if daemon_proc is not None:
            exit_code = daemon_proc.poll()
            if exit_code is None:
                proc_status = (
                    f"daemon process pid={daemon_pid} still running but did not "
                    f"answer readiness probes"
                )
            elif exit_code < 0:
                proc_status = (
                    f"daemon process pid={daemon_pid} terminated by signal "
                    f"{-exit_code} before readiness"
                )
            else:
                proc_status = (
                    f"daemon process pid={daemon_pid} exited with code "
                    f"{exit_code} before readiness"
                )
        message = (
            "Backend daemon did not become ready after spawn within "
            f"{probe_window:.2f}s ({proc_status}); falling back to one-shot "
            "compile for this build."
        )
        log_tail = _backend_daemon_log_tail(log_path)
        if log_tail:
            message = f"{message}\nLast daemon log lines:\n{log_tail}"
        else:
            message = f"{message}\n(no daemon log output captured at {log_path})"
        _report_daemon_issue(message)
        return False
    finally:
        if daemon_sentinel is not None:
            daemon_sentinel.__exit__(None, None, None)


def _backend_daemon_first_job(
    response: dict[str, Any] | None,
) -> tuple[dict[str, Any] | None, str | None]:
    """The first job of a daemon response, or why the response has none."""
    if response is None:
        return None, "backend daemon returned no response"
    if not bool(response.get("ok")):
        return None, _backend_daemon_response_failure_message(response)
    jobs = response.get("jobs")
    if not isinstance(jobs, list) or not jobs:
        return None, "backend daemon response missing job results"
    first = jobs[0]
    if not isinstance(first, dict):
        return None, "backend daemon response had malformed job payload"
    return first, None


def _backend_daemon_missing_functions(
    job: Mapping[str, Any], function_count: int
) -> tuple[list[int] | None, str | None]:
    """The program positions a ``needs_ir`` job asks for; None when it needs none."""
    if not bool(job.get("needs_ir")):
        return None, None
    missing = job.get("missing_functions")
    if not isinstance(missing, list) or not all(
        type(position) is int and 0 <= position < function_count for position in missing
    ):
        return None, "backend daemon needs_ir reply lacks valid missing_functions"
    return missing, None


def _compile_with_backend_daemon(
    socket_path: Path,
    *,
    project_root: Path,
    program: BackendIrProgram,
    backend_output: Path,
    synced_output: Path | None = None,
    artifact_contract: BackendArtifactContract,
    cache_key: str | None,
    function_cache_key: str | None,
    config_digest: str | None,
    skip_module_output_if_synced: bool = False,
    skip_function_output_if_synced: bool = False,
    entry_module: str | None = None,
    stdlib_object_path: Path | None = None,
    stdlib_object_cache_key: str | None = None,
    stdlib_object_manifest: str | None = None,
    stdlib_modules_json: str | None = None,
    timeout: float | None,
    daemon_identity: _BackendDaemonIdentity | None = None,
    native_runtime_codegen_binding: RuntimeCallableBinding | None = None,
    request_environment: Mapping[str, str],
) -> _BackendDaemonCompileResult:
    """Compile ``program`` on the daemon, shipping only the bodies it lacks.

    A probe names every function digest; the daemon answers from its artifact
    cache or with the positions its function store lacks. The lease then
    ships those bodies. A body evicted after the probe makes the daemon ask
    again, and the second lease ships every body, which cannot miss (HF-516).
    """
    contract_error = _backend_daemon_artifact_contract_error(
        artifact_contract,
        shared_stdlib=bool(
            stdlib_object_path
            or stdlib_object_cache_key
            or stdlib_object_manifest
            or stdlib_modules_json
        ),
    )
    if contract_error is not None:
        return _BackendDaemonCompileResult(
            False, contract_error, None, None, None, True, False
        )

    ir_lease: BackendIrLease | None = None

    def request_bytes(*, ir_path: Path | None) -> tuple[bytes | None, str | None]:
        return _backend_daemon_compile_request_bytes(
            artifact_contract=artifact_contract,
            ir_path=ir_path,
            probe_function_digests=None if ir_path else program.digest_hex(),
            backend_output=backend_output,
            cache_key=cache_key,
            function_cache_key=function_cache_key,
            config_digest=config_digest,
            skip_module_output_if_synced=skip_module_output_if_synced,
            skip_function_output_if_synced=skip_function_output_if_synced,
            entry_module=entry_module,
            stdlib_object_path=stdlib_object_path,
            stdlib_object_cache_key=stdlib_object_cache_key,
            stdlib_object_manifest=stdlib_object_manifest,
            stdlib_modules_json=stdlib_modules_json,
            include_health=False,
            native_runtime_codegen_binding=native_runtime_codegen_binding,
            request_environment=request_environment,
        )

    def send(data: bytes) -> tuple[dict[str, Any] | None, str | None]:
        return _backend_daemon_request_bytes(
            socket_path,
            data,
            timeout=timeout,
            daemon_identity=daemon_identity,
            project_root=project_root,
        )

    probe, error = request_bytes(ir_path=None)
    if error is not None:
        return _BackendDaemonCompileResult(False, error, None, None, None, True, False)
    assert probe is not None
    response, error = send(probe)
    if error is not None:
        return _BackendDaemonCompileResult(False, error, None, None, None, True, False)
    health = _backend_daemon_health_from_response(response) if response else None
    first, error = _backend_daemon_first_job(response)
    if error is not None:
        return _BackendDaemonCompileResult(
            False, error, health, None, None, True, False
        )
    assert first is not None
    shipped, error = _backend_daemon_missing_functions(first, len(program))
    full_request_sent = False
    # A probe miss ships the positions the daemon named, then, if a body was
    # evicted meanwhile, every body: a complete lease cannot miss.
    leases: tuple[list[int] | None, ...] = ()
    if error is None and shipped is not None:
        leases = (None,) if len(set(shipped)) == len(program) else (shipped, None)
    for lease_shipped in leases:
        try:
            ir_lease = _write_backend_ir_lease(
                project_root, program, lease_shipped, bind_input=True
            )
        except (OSError, TypeError, ValueError, OverflowError) as exc:
            error = f"backend daemon IR lease write failed: {exc}"
            break
        try:
            compile_request, error = request_bytes(ir_path=ir_lease.path)
            if error is not None:
                break
            assert compile_request is not None
            full_request_sent = True
            if lease_shipped is None:
                program.release_serialized_bodies()
            response, error = send(compile_request)
        finally:
            with contextlib.suppress(OSError):
                ir_lease.path.unlink()
        if error is not None:
            break
        health = _backend_daemon_health_from_response(response) if response else None
        first, error = _backend_daemon_first_job(response)
        if error is not None:
            break
        assert first is not None
        missing, error = _backend_daemon_missing_functions(first, len(program))
        if error is not None or missing is None:
            break
        if lease_shipped is None:
            error = "backend daemon lacks function bodies after a complete IR lease"
            break
    if error is not None:
        return _BackendDaemonCompileResult(
            False, error, health, None, None, True, False, full_request_sent
        )
    assert first is not None
    raw_cached = first.get("cached")
    cached = raw_cached if isinstance(raw_cached, bool) else None
    raw_tier = first.get("cache_tier")
    cache_tier = (
        raw_tier.strip() if isinstance(raw_tier, str) and raw_tier.strip() else None
    )
    raw_written = first.get("output_written")
    raw_warnings = first.get("warnings", [])
    if not isinstance(raw_written, bool) or not (
        isinstance(raw_warnings, list)
        and all(isinstance(warning, str) for warning in raw_warnings)
    ):
        # The daemon always writes ``output_written`` and omits ``warnings``
        # only when it is empty. Anything else is a protocol violation.
        return _BackendDaemonCompileResult(
            False,
            "backend daemon protocol violation: a job needs a boolean "
            "output_written and a list of string warnings: "
            + json.dumps(first, sort_keys=True, default=str)[:4000],
            health,
            cached,
            cache_tier,
            True,
            False,
            full_request_sent,
        )
    output_written = raw_written
    job_warnings = tuple(raw_warnings)
    if not bool(first.get("ok")):
        # An accepted envelope holds only accepted jobs (the daemon derives
        # ``ok`` from them), so this is a protocol violation, reported as one.
        return _BackendDaemonCompileResult(
            False,
            "backend daemon protocol violation: an accepted response holds a "
            "failed job: " + json.dumps(first, sort_keys=True, default=str)[:4000],
            health,
            cached,
            cache_tier,
            output_written,
            False,
            full_request_sent,
        )
    if output_written and not backend_output.exists():
        return _BackendDaemonCompileResult(
            False,
            "backend daemon reported success but output is missing",
            health,
            cached,
            cache_tier,
            output_written,
            False,
            full_request_sent,
        )
    try:
        origin = BackendEmissionOrigin.from_payload(first.get("origin"))
        if origin.producer.kind != "daemon":
            raise ValueError("daemon returned another producer kind")
        if output_written:
            origin.verify_output(backend_output)
        else:
            synced = cached is True and (
                cache_tier == "module"
                and skip_module_output_if_synced
                or cache_tier == "function"
                and skip_function_output_if_synced
            )
            if not synced or synced_output is None:
                raise ValueError(
                    "backend daemon skipped output without an explicit synced artifact"
                )
            origin.verify_output(synced_output)
        if cached is not True and (
            ir_lease is None or origin.input != ir_lease.expected_input
        ):
            raise ValueError(
                "backend daemon origin names different addressed input assembly"
            )
    except (OSError, ValueError) as exc:
        return _BackendDaemonCompileResult(
            False,
            str(exc),
            health,
            cached,
            cache_tier,
            output_written,
            False,
            full_request_sent,
        )
    return _BackendDaemonCompileResult(
        True,
        None,
        health,
        cached,
        cache_tier,
        output_written,
        True,
        full_request_sent,
        origin,
        job_warnings,
    )
