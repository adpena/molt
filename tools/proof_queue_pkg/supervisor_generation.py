"""Cargo-owned supervisor freshness and immutable executable publication.

The retained Cargo directory is a bootstrap tool cache, not payload evidence.
Every selection still runs Cargo. A generation receipt never grants permission
to skip Cargo or admit a warm payload target.
"""

from __future__ import annotations

from contextlib import contextmanager
from pathlib import Path
import os
import subprocess
import tomllib
import sys
import time
from typing import Iterator, Mapping

from molt import file_locks, file_publication
from molt.checkout_state import (
    CheckoutOwner,
    checkout_state_kind_of,
    checkout_state_use,
)
from molt.cargo_execution_policy import (
    CARGO_WRAPPER_ENV_NAMES,
    RUST_COMPILER_CACHE_ENV,
    normalize_cargo_environment,
)
from molt.cli.cargo_build_reads import cargo_build_reads
from molt.cli.cargo_environment_inputs import CargoEnvironmentInputs
from molt.exact_json import canonical_json_sha256, loads_exact
from molt.process_environment import ProcessEnvironment, ProcessEnvironmentBuilder
from molt.rust_toolchain import cargo_configuration_paths
from molt.toolchain_identity import (
    StableRegularFileIdentity,
    stable_regular_file_identity,
    verify_stable_regular_file_identity,
)
from tools.proof_queue_pkg import cargo_output_layout, custody_cas


GENERATION_SCHEMA = "molt.proof-supervisor-generation.v2"
PROVISION_SCHEMA = "molt.proof-supervisor-provision-telemetry.v3"


TOOL_IDENTITY_REUSE_DIRNAME = "tool-identity"


def _managed_store(store: Path) -> bool:
    return checkout_state_kind_of(store, store.parent.parent) == "proof-supervisor"


def _windows_proof_cargo_values(target: Path) -> dict[str, str]:
    # kache 2.3.0 rewrites Windows dep-info environment values on restore.
    # Keep direct rustc fingerprints independent of the earlier Cargo layout.
    store = target.parent
    if _managed_store(store):
        if target != store / "target":
            raise ValueError(
                "Windows supervisor target must use its managed store coordinate"
            )
        # The store's provisioning lock covers this reserved sibling. Its name
        # fits the same Windows tool budget as the previous `build` directory.
        build_dir = store / "rustc"
    else:
        # An explicit output target confers no ownership of its siblings.
        build_dir = target / "r"
    build_dir = file_publication.resolve_owned_path(build_dir)
    cargo_output_layout.CargoOutputLayout.admit_cargo_path(build_dir, platform="win32")
    return {
        "CARGO_BUILD_BUILD_DIR": str(build_dir),
        RUST_COMPILER_CACHE_ENV: "off",
        # Empty wrapper selectors overwrite Cargo configuration as well as
        # inherited selections, including the workspace-only wrapper.
        **dict.fromkeys(CARGO_WRAPPER_ENV_NAMES, ""),
    }


def _build_inputs(
    env: Mapping[str, str],
    *,
    profile: str = "release",
    target: str | None = None,
    reuse_telemetry: list[dict[str, object]] | None = None,
    windows_proof_target: Path | None = None,
) -> tuple[dict[str, object], list[StableRegularFileIdentity], ProcessEnvironment]:
    # Import after supervisor_custody's protocol/source authority is initialized.
    from tools import proof_plan
    from tools.proof_queue_pkg import (
        command_admission as admission,
        command_identity,
        execution_environment,
        supervisor_custody,
        toolchain_capture,
    )

    root = admission._REPO_ROOT.resolve(strict=True)
    crate = root / "tools" / "proof_supervisor"
    exact_values: dict[str, str] = {}
    if windows_proof_target is not None:
        exact_values = _windows_proof_cargo_values(windows_proof_target)
        env = ProcessEnvironment(env).updated(exact_values)
    command = [
        "cargo",
        "build",
        "--locked",
        "--manifest-path",
        str(crate / "Cargo.toml"),
    ]
    if profile == "release":
        command.append("--release")
    elif profile != "debug":
        raise ValueError("unsupported supervisor Cargo profile")
    if target:
        command.extend(("--target", target))
    envelope = admission.envelope_for_command(command)
    env = execution_environment._require_cargo_build_tool_environment_context(
        envelope,
        outputs=execution_environment.cargo_output_environment.CargoOutputEnvironment.for_envelope(
            envelope
        ),
        cwd=crate,
        env=env,
    )
    if any(env.get(name) != value for name, value in exact_values.items()):
        raise ValueError(
            "Cargo configuration overrides Windows supervisor proof inputs"
        )
    command = command_identity._exact_command(envelope, cwd=crate, env=env)
    plan = proof_plan.ProofPlan.load()
    # Probe transcripts are reused beside the shared bootstrap store; every
    # recorded image is rehashed before reuse and Cargo still owns freshness.
    reuse_root = None
    raw_target = env.get("CARGO_TARGET_DIR")
    if raw_target and Path(raw_target).is_absolute():
        reuse_root = Path(raw_target).parent / TOOL_IDENTITY_REUSE_DIRNAME
    tools = {
        name: command_identity._tool_identity(
            plan,
            name,
            envelope,
            command,
            cwd=crate,
            env=env,
            reuse_root=reuse_root,
            reuse_telemetry=reuse_telemetry,
        )
        for name in ("cargo", "rustc")
    }
    configured = execution_environment._execution_environment_executable_identities(
        env, cwd=crate
    )
    # Linker probes have transient paths and timings. Keep their captured image
    # authority, while the existing toolchain capture owns selection semantics.
    tooling = {
        name: {
            key: value
            for key, value in identity.items()
            if key not in {"link_selection", "identity_sha256"}
        }
        for name, identity in tools.items()
    }
    source_paths = supervisor_custody.source_authority_paths(root)
    config_paths = cargo_configuration_paths(crate, env)
    paths = (
        set(source_paths)
        | set(config_paths)
        | {Path(sys.executable).resolve(strict=True)}
    )
    expected = toolchain_capture.frozen_files(
        {"tools": tooling, "configured": configured}
    )
    paths.update(Path(row.path).resolve(strict=True) for row in expected)
    identities = [
        stable_regular_file_identity(path, label="supervisor build input")
        for path in sorted(paths)
    ]
    by_path = {str(item.path): item for item in identities}
    for row in expected:
        actual = by_path[str(Path(row.path).resolve(strict=True))]
        if actual.sha256 != row.sha256 or (
            row.size is not None and actual.size != row.size
        ):
            raise ValueError("supervisor build tool changed during selection")
    inputs = {
        "source_root": str(root),
        "source_paths": [str(path) for path in source_paths],
        "configuration_paths": [str(path) for path in config_paths],
        "profile": profile,
        "target": target or env.get("CARGO_BUILD_TARGET"),
        "command": command,
        "toolchains": tooling,
        "environment_executables": configured,
        # Bind every configured caller value, including custody transport, without
        # publishing credentials. This digest is evidence, not a cache key.
        "environment_sha256": execution_environment._canonical_environment_sha256(env),
        "entrypoints": [
            {"path": row.path, "content_path": str(Path(row.path).resolve(strict=True))}
            for row in expected
        ],
        "files": [
            {"path": str(item.path), "size_bytes": item.size, "sha256": item.sha256}
            for item in identities
        ],
    }
    inputs["cargo_inputs"] = _cargo_content_inputs(inputs, env)
    effective = effective_cargo_environment(inputs, env)
    if any(effective.get(name) != value for name, value in exact_values.items()):
        raise ValueError(
            "Cargo execution policy overrides Windows supervisor proof inputs"
        )
    return inputs, identities, effective


def _cargo_content_inputs(
    inputs: Mapping[str, object], env: Mapping[str, str]
) -> dict[str, str]:
    """Project compiled identity into Cargo's per-package tracked environment.

    The full caller environment stays in the generation receipt. Transport,
    observers, receipt roots and scheduling do not define compiled output.
    """
    from molt import cargo_workspace

    root = Path(str(inputs["source_root"]))
    source = root / "tools" / "proof_supervisor"
    facts = cargo_workspace.workspace_manifest_facts(source)
    crates = {source.resolve()}
    crates.update(edge.dependency_manifest.parent for edge in facts.dependencies)
    files = {row["path"]: row for row in inputs["files"]}
    configured_names = set()
    for raw_path in inputs["configuration_paths"]:
        document = tomllib.loads(Path(raw_path).read_text(encoding="utf-8"))
        configured = document.get("env", {})
        if not isinstance(configured, dict):
            raise ValueError("Cargo environment configuration must be a table")
        configured_names.update(configured)
    from tools.proof_queue_pkg import command_identity

    environment = command_identity.compile_environment_selection(
        env, configured_names=configured_names
    )
    # Tool capture includes immutable compiler/linker images. Its process-image
    # metadata and probe transport are evidence, not Cargo invalidation inputs.
    from tools.proof_queue_pkg import toolchain_capture

    tool_files = toolchain_capture.frozen_files(
        {
            "tools": inputs["toolchains"],
            "configured": inputs["environment_executables"],
        }
    )
    common = {
        "schema": "molt.proof-supervisor-cargo-input.v1",
        "profile": inputs["profile"],
        "target": inputs["target"],
        "environment": environment,
        "tools": sorted(
            {
                (str(Path(row.path).resolve(strict=True)), row.sha256)
                for row in tool_files
            }
        ),
        "configuration": [
            files[str(Path(path).resolve(strict=True))]
            for path in inputs["configuration_paths"]
        ],
        "manifests": [files[str(path)] for path in facts.input_manifests],
        "lock": files[str((source / "Cargo.lock").resolve(strict=True))],
    }
    result = {}
    for crate in sorted(crates):
        manifest = tomllib.loads((crate / "Cargo.toml").read_text(encoding="utf-8"))
        name = manifest["package"]["name"]
        key = "MOLT_CARGO_INPUT_" + name.upper().replace("-", "_")
        if key in result:
            raise ValueError("supervisor local packages alias one Cargo input key")
        paths = {
            p.resolve(strict=True) for p in (crate / "src").rglob("*") if p.is_file()
        }
        build_script = crate / "build.rs"
        if build_script.is_file():
            paths.add(build_script.resolve(strict=True))
        if crate == source.resolve():
            paths.add((source / "protocol.json").resolve(strict=True))
        result[key] = canonical_json_sha256(
            {
                **common,
                "package": name,
                "sources": [files[str(path)] for path in sorted(paths)],
            }
        )
    return result


def effective_cargo_environment(
    inputs: Mapping[str, object], env: Mapping[str, str]
) -> ProcessEnvironment:
    """Freeze the configured environment after the existing execution policy.

    The caller has already resolved Cargo configuration. Preserve its name rule
    while adding the package inputs and normalizing subprocess policy once.
    """
    environment = ProcessEnvironmentBuilder(env)
    environment.update(inputs["cargo_inputs"])
    normalized, _policies = normalize_cargo_environment(
        environment, cwd=Path(str(inputs["source_root"])) / "tools" / "proof_supervisor"
    )
    return ProcessEnvironment(normalized, rule=environment.rule)


def build_cargo(
    *, inputs: Mapping[str, object], environment: ProcessEnvironment
) -> tuple[Path, subprocess.CompletedProcess[str]]:
    """The direct driver and immutable producer share one Cargo invocation."""
    from molt.disk_capacity import require_build_capacity
    from tools.proof_queue_pkg import command_identity

    if not isinstance(environment, ProcessEnvironment):
        raise TypeError("supervisor Cargo execution requires a frozen environment")
    crate = Path(str(inputs["source_root"])) / "tools" / "proof_supervisor"
    target_root = Path(environment.get("CARGO_TARGET_DIR", "target"))
    if not target_root.is_absolute():
        target_root = crate / target_root
    target_root = file_publication.resolve_owned_path(target_root)
    output_roots = [target_root]
    if build_dir := environment.get("CARGO_BUILD_BUILD_DIR"):
        build_root = Path(build_dir)
        output_roots.append(
            build_root if build_root.is_absolute() else crate / build_root
        )
    require_build_capacity(output_roots, env=environment)
    command = [
        *inputs["command"],
        "--message-format=json-render-diagnostics",
        "--target-dir",
        str(target_root),
    ]
    completed = command_identity._run_captured(
        command, cwd=crate, env=environment, timeout=600.0
    )
    selected_target = inputs.get("target")
    if selected_target:
        target_root /= str(selected_target)
    windows = "windows" in str(selected_target) if selected_target else os.name == "nt"
    name = "molt-proof-supervisor.exe" if windows else "molt-proof-supervisor"
    binary = target_root / str(inputs["profile"]) / name
    if completed.returncode == 0 and not binary.is_file():
        raise ValueError(
            f"Cargo succeeded without expected supervisor binary: {binary}"
        )
    return binary, completed


def _observed_cargo_environment(
    inputs: Mapping[str, object],
    *,
    cargo_stdout: str,
    environment: ProcessEnvironment,
) -> CargoEnvironmentInputs:
    root = Path(str(inputs["source_root"]))
    crate = root / "tools" / "proof_supervisor"
    product_roots = tuple(
        path if path.is_absolute() else crate / path
        for name in ("CARGO_TARGET_DIR", "CARGO_BUILD_BUILD_DIR")
        if (value := environment.get(name))
        for path in (Path(value),)
    )
    return cargo_build_reads(
        cargo_stdout,
        workspace_root=root,
        dep_info_base=crate,
        product_roots=product_roots,
        toolchain_roots=(),
        environment=environment,
    ).environment


def _verify_inputs(
    inputs: Mapping[str, object],
    identities: list[StableRegularFileIdentity],
    env: Mapping[str, str],
) -> None:
    from tools.proof_queue_pkg import supervisor_custody

    root = Path(str(inputs["source_root"]))
    if inputs["source_paths"] != [
        str(path) for path in supervisor_custody.source_authority_paths(root)
    ]:
        raise ValueError("supervisor source membership changed during provisioning")
    if inputs["configuration_paths"] != [
        str(path)
        for path in cargo_configuration_paths(root / "tools" / "proof_supervisor", env)
    ]:
        raise ValueError("supervisor Cargo configuration changed during provisioning")
    for row in inputs["entrypoints"]:
        if str(Path(row["path"]).resolve(strict=True)) != row["content_path"]:
            raise ValueError(
                "supervisor build tool entrypoint changed during provisioning"
            )
    for identity in identities:
        verify_stable_regular_file_identity(identity, label="supervisor build input")


@contextmanager
def _provision_guard_scope(env: Mapping[str, str]) -> Iterator[None]:
    """One existing repo observer for this complete bootstrap transaction.

    This scope suppresses duplicate automatic repo observers only. Every child
    still enters CommandExecutor and memory_guard.run_guarded with its own birth,
    resource, descendant, temporary-output and terminal custody.
    """
    from tools import harness_memory_guard
    from tools.proof_queue_pkg import command_admission as admission

    context = harness_memory_guard.HarnessExecutionContext.from_env(
        admission._COMMANDS.prefix, env, repo_root=admission._REPO_ROOT
    )
    sentinel = context.start_repo_sentinel(
        label="proof_supervisor_provision",
        # Direct commands retain their own cleanup authority, exactly as in
        # _auto_repo_sentinel. Never turn setup observation into a broad drain.
        drain_on_exit=False,
    )
    try:
        yield
    finally:
        if sentinel is not None:
            sentinel.__exit__(*sys.exc_info())


@contextmanager
def store_use(target: Path) -> Iterator[None]:
    """Retain shared bootstrap state through provisioning or consumption."""
    store = target.parent
    if not _managed_store(store):
        # Explicit caller-owned outputs are not adopted as managed bootstrap
        # state, and another managed class must never receive our owner record.
        yield
        return
    with checkout_state_use(
        (
            (
                store,
                CheckoutOwner(
                    cargo_output_layout.implementation_source_root(), "proof-supervisor"
                ),
            ),
        )
    ):
        yield


def provision(*, cwd: Path, env: Mapping[str, str]) -> tuple[Path, dict[str, object]]:
    target = Path(env["CARGO_TARGET_DIR"])
    if not target.is_absolute():
        raise ValueError(
            "native proof supervisor requires an explicit absolute Cargo target"
        )
    target = file_publication.resolve_owned_path(target)
    cargo_output_layout.CargoOutputLayout.admit_cargo_path(target)
    store = target.parent
    # The existing checkout-state authority owns the external lifetime lock,
    # producer record and last use. Guest/output fixtures outside its finite
    # managed placement retain their explicit caller-owned output custody.
    with store_use(target):
        return _provision(cwd=cwd, env=env, target=target, store=store)


def _provision(
    *, cwd: Path, env: Mapping[str, str], target: Path, store: Path
) -> tuple[Path, dict[str, object]]:
    cas_root = store / "custody-cas"
    name = (
        "molt-proof-supervisor.exe"
        if sys.platform == "win32"
        else "molt-proof-supervisor"
    )
    custody_cas.admit_executable_path(cas_root, name)
    # The target and lifetime scope already checked the store's no-link
    # custody. Materialization still durably publishes each new directory.
    custody_cas._durable_makedirs(store)
    lock_path = store / "provision.lock"
    started = time.perf_counter()
    lock = file_locks._acquire_file_lock(
        lock_path,
        timeout_s=600.0,
        timeout_message="native proof supervisor provisioning lock timed out",
    )
    try:
        with _provision_guard_scope(env):
            # The lock covers input capture, Cargo and the immutable copy. No
            # process can overwrite the shared Cargo output during publication.
            reuse_telemetry: list[dict[str, object]] = []
            inputs, identities, environment = _build_inputs(
                env,
                reuse_telemetry=reuse_telemetry,
                windows_proof_target=target if sys.platform == "win32" else None,
            )
            binary, completed = build_cargo(inputs=inputs, environment=environment)
            if completed.returncode != 0:
                raise ValueError(
                    "native proof supervisor provisioning failed: "
                    + (completed.stderr.strip() or completed.stdout.strip())
                )
            binary = file_publication.resolve_owned_path(binary)
            if binary != target / "release" / name or not binary.is_file():
                raise ValueError(
                    "native proof supervisor build escaped its admitted target"
                )
            with file_locks._file_lock_owned_operation(
                lock, expected_lock_path=lock_path
            ):
                _verify_inputs(inputs, identities, environment)
                observed_environment = _observed_cargo_environment(
                    inputs, cargo_stdout=completed.stdout, environment=environment
                )
                inputs["cargo_environment"] = observed_environment.to_dict()
                observed_environment.verify(environment)
                image_identity = stable_regular_file_identity(
                    binary, label="supervisor build output"
                )
                reference = custody_cas.put_file(
                    cas_root, binary, logical_name=name, executable=True
                ).as_dict()
                verify_stable_regular_file_identity(
                    image_identity, label="supervisor build output"
                )
                if (
                    reference["sha256"] != image_identity.sha256
                    or reference["size_bytes"] != image_identity.size
                ):
                    raise ValueError(
                        "native proof supervisor output changed during publication"
                    )
                observed_environment.verify(environment)
                _verify_inputs(inputs, identities, environment)
                generation = {
                    "schema": custody_cas.ARTIFACT_SCHEMA,
                    "kind": GENERATION_SCHEMA,
                    "inputs": inputs,
                    "input_sha256": canonical_json_sha256(inputs),
                    "build_target_dir": str(target),
                    "binary": {
                        "sha256": reference["sha256"],
                        "size_bytes": reference["size_bytes"],
                        "name": name,
                    },
                    "freshness_authority": "cargo-build-locked",
                }
                generation_ref = custody_cas.put_json(cas_root, generation).as_dict()
                fresh = compiled = 0
                for line in completed.stdout.split("\n"):
                    if not line.startswith("{"):
                        continue
                    message = loads_exact(line)
                    if (
                        isinstance(message, dict)
                        and message.get("reason") == "compiler-artifact"
                    ):
                        if message.get("fresh") is True:
                            fresh += 1
                        else:
                            compiled += 1
                return Path(str(reference["path"])), {
                    "schema": PROVISION_SCHEMA,
                    "build_s": time.perf_counter() - started,
                    "build_target_dir": str(target),
                    "build_output_sha256": reference["sha256"],
                    "build_output_size_bytes": reference["size_bytes"],
                    "cargo_fresh_artifact_count": fresh,
                    "cargo_compiled_artifact_count": compiled,
                    "generation_artifact": generation_ref,
                    "tool_identity_reuse": reuse_telemetry,
                }
    finally:
        file_locks._release_file_lock(lock)


def read_generation(
    telemetry: Mapping[str, object],
) -> dict[str, object]:
    """Read the provisioner's bounded, content-addressed generation record."""
    raw = telemetry.get("generation_artifact")
    if not isinstance(raw, Mapping):
        raise ValueError("supervisor provisioning has no immutable generation")
    target = Path(str(telemetry["build_target_dir"]))
    with store_use(target):
        return custody_cas.read_ref(raw, expected_root=target.parent / "custody-cas")


def publish_receipt(
    telemetry: Mapping[str, object], *, cas_root: Path
) -> dict[str, object]:
    """Copy the immutable generation record into this execution's evidence."""
    generation = read_generation(telemetry)
    return {
        **telemetry,
        "generation_artifact": custody_cas.put_json(cas_root, generation).as_dict(),
    }


def validate_receipt(
    telemetry: object,
    *,
    binary: Mapping[str, object],
    cas_root: Path,
    expected_target: Path,
) -> None:
    """Check the copied generation without depending on a retained build cache."""
    if (
        not isinstance(telemetry, Mapping)
        or telemetry.get("schema") != PROVISION_SCHEMA
    ):
        raise ValueError("supervisor provisioning has no supported generation receipt")
    reference = telemetry.get("generation_artifact")
    if not isinstance(reference, Mapping):
        raise ValueError("supervisor provisioning has no immutable generation")
    generation = custody_cas.read_ref(reference, expected_root=cas_root)
    inputs = generation.get("inputs")
    output = generation.get("binary")
    if (
        set(generation)
        != {
            "schema",
            "kind",
            "inputs",
            "input_sha256",
            "build_target_dir",
            "binary",
            "freshness_authority",
        }
        or generation.get("schema") != custody_cas.ARTIFACT_SCHEMA
        or generation.get("kind") != GENERATION_SCHEMA
        or not isinstance(inputs, Mapping)
        or inputs.get("profile") != "release"
        or generation.get("input_sha256") != canonical_json_sha256(inputs)
        or generation.get("freshness_authority") != "cargo-build-locked"
        or generation.get("build_target_dir") != str(expected_target)
        or telemetry.get("build_target_dir") != str(expected_target)
        or not isinstance(output, Mapping)
        or set(output) != {"name", "sha256", "size_bytes"}
        or output.get("name") != Path(str(binary.get("path"))).name
        or output.get("sha256") != binary.get("sha256")
        or output.get("size_bytes") != binary.get("size_bytes")
        or telemetry.get("build_output_sha256") != binary.get("sha256")
        or telemetry.get("build_output_size_bytes") != binary.get("size_bytes")
    ):
        raise ValueError(
            "supervisor generation differs from admitted build or executable"
        )
    # Historical evidence validates its own exact observation and result binding.
    # It must never compare a past build with this verifier's current environment.
    CargoEnvironmentInputs.from_dict(inputs.get("cargo_environment"))
