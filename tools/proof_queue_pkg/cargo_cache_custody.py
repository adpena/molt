"""Proof-queue Cargo targets: storage-record coordinates (storage_authority.md).

A cargo-workspace command builds into one target per workspace identity, and
every run of that identity reuses it: Cargo's fingerprints and build-directory
lock own its correctness, and run receipts attest nothing more. Any other
command builds into a fresh target per run and never reuses one. The storage
record (``molt.artifact_index``) is the only owner of either. Acquisition
takes the target's run-owner lock, waiting up to 30 s, and passes that
descriptor to the command, so every descendant that inherits it keeps the
target owned: the collector skips an owned target, and a survivor of an
earlier run refuses the next one (``TargetHeld``) instead of sharing the
target silently.
"""

from __future__ import annotations


from dataclasses import dataclass
from pathlib import Path
import platform
import re
import secrets
import sys
import time
from typing import Mapping, Sequence

from molt import artifact_index, file_publication
from molt.file_locks import FileLockTimeout
from molt.process_environment import ProcessEnvironment
from molt.exact_json import canonical_json_sha256
from tools.disk_guard import admit_build_capacity
from tools.proof_queue_pkg import (
    cargo_output_environment,
    cargo_output_layout,
    command_identity,
    custody_cas,
    supervisor_custody,
    toolchain_capture,
)

SCHEMA = "molt.proof-cargo-cache.v2"
# Custody schemas earlier code wrote. A row that carries one is history:
# readers issue no receipt for it and validate none of its Cargo evidence.
HISTORICAL_SCHEMAS = frozenset({"molt.proof-cargo-cache.v1"})
TERMINAL_RECEIPT_SCHEMA = "molt.proof-cargo-cache-terminal-receipt.v3"
LIFECYCLE_PROJECTION_SCHEMA = "molt.proof-cargo-cache-generation-lifecycle.v2"
_INPUT_KIND = "molt.proof-cargo-cache-inputs.v2"
_TERMINAL_RECEIPT_KIND = TERMINAL_RECEIPT_SCHEMA
_HEX_64 = re.compile(r"[0-9a-f]{64}")
# The longest acquisition waits for a concurrent run or a survivor to exit.
_HOLDER_WAIT_S = 30.0


class TargetHeld(RuntimeError):
    """Another owner holds the target's run-owner lock: a concurrent run of
    the same workspace, or a survivor of an earlier run that inherited it."""

    def __init__(self, target: Path) -> None:
        self.target = target
        super().__init__(
            f"Cargo target {target} is owned by a surviving process of an "
            f"earlier run or by a concurrent run (waited {_HOLDER_WAIT_S:.0f} s)"
        )


def _artifact(root: Path, kind: str, **payload: object) -> dict[str, object]:
    return custody_cas.put_json(
        root, {"schema": custody_cas.ARTIFACT_SCHEMA, "kind": kind, **payload}
    ).as_dict()


def _read(reference: object, root: Path, kind: str) -> dict[str, object]:
    if not isinstance(reference, Mapping):
        raise ValueError("Cargo cache custody artifact reference is missing")
    payload = custody_cas.read_ref(reference, expected_root=root)
    if payload.get("kind") != kind:
        raise ValueError("Cargo cache custody artifact kind mismatch")
    return payload


def input_identity(
    *,
    source: Mapping[str, object],
    toolchains: Mapping[str, object],
    command: Sequence[str],
    outputs: cargo_output_environment.CargoOutputEnvironment,
    env: Mapping[str, str],
) -> dict[str, object]:
    # These names are execution transport, not Cargo compilation inputs. All
    # other selected variables (including target triple/profile flags) remain.
    ignored = command_identity._QUEUE_CUSTODY_ENV_NAMES
    environment = ProcessEnvironment(env)
    semantic_env = ProcessEnvironment(
        outputs.caller_environment(environment), rule=environment.rule
    ).without(ignored)
    return {
        "schema": _INPUT_KIND,
        "host": {"os": sys.platform, "arch": platform.machine()},
        "source": dict(source),
        "toolchain_files": [
            row.as_dict() for row in toolchain_capture.frozen_files(toolchains)
        ],
        "command": list(command),
        "output_environment": outputs.identity(),
        "environment_sha256": canonical_json_sha256(semantic_env.child_block()),
        **(
            {
                # Python import closure includes the editable checkout and pyc
                # bytes. Those remain exact execution evidence, not a storage
                # partition. Keep the selected interpreter/launcher and location;
                # other toolchains retain their compiler/native/SDK file closure.
                "workspace_toolchains_sha256": canonical_json_sha256(
                    {
                        name: {
                            "process_images": tool["process_images"],
                            "location": tool["location"],
                        }
                        if isinstance(tool, Mapping)
                        and tool.get("schema") == "molt.proof-python-toolchain.v3"
                        else [
                            row.as_dict()
                            for row in toolchain_capture.frozen_files(tool)
                        ]
                        for name, tool in toolchains.items()
                    }
                ),
                "workspace_environment_sha256": canonical_json_sha256(
                    outputs.workspace_environment(semantic_env)
                ),
            }
            if outputs.cache_domain == "cargo-workspace"
            else {}
        ),
    }


def _workspace_identity(identity: Mapping[str, object]) -> str | None:
    if identity["output_environment"].get("cache_domain") != "cargo-workspace":
        return None
    # Source/command facts belong to each execution receipt. Cargo manages
    # edits, profiles, features and test filters within one source workspace.
    source = identity["source"]["root"]
    return canonical_json_sha256(
        {
            "source_root": source,
            **{
                name: identity[name]
                for name in (
                    "host",
                    "workspace_toolchains_sha256",
                    "output_environment",
                    "workspace_environment_sha256",
                )
            },
        }
    )


def _storage_identity(record: Mapping[str, object]) -> str:
    return str(record.get("workspace_sha256", record["input_sha256"]))


def validate_prelaunch(
    row: Mapping[str, object],
    *,
    cas_root: Path,
    command: Sequence[str],
    outputs: cargo_output_environment.CargoOutputEnvironment,
    env: Mapping[str, str],
    toolchains: Mapping[str, object],
    source_root: str,
    source_snapshot: Mapping[str, object],
    source_content: Mapping[str, object],
    cargo_output_root: Mapping[str, object] | None = None,
) -> None:
    """Validate one target's prelaunch custody against the admitted run."""
    if row.get("schema") != SCHEMA or row.get("run_owned") is not True:
        raise ValueError("Cargo cache has no exclusive prelaunch custody")
    if row.get("cargo_target_layout") != cargo_output_layout.TARGET_LAYOUT:
        raise ValueError("Cargo target layout version is unknown")
    if not cargo_output_layout.same_root(
        row.get("cargo_output_root"), cargo_output_root
    ):
        raise ValueError("Cargo cache output root differs from admitted envelope")
    layout = cargo_output_layout.CargoOutputLayout.create(
        result_root=cas_root.parent,
        declaration=cargo_output_root,
        source_root=Path(source_root),
    )
    if outputs.external_placement != (cargo_output_root is not None):
        raise ValueError("Cargo output roles differ from admitted placement")
    inputs = _read(row.get("inputs"), cas_root, _INPUT_KIND)
    identity = inputs.get("identity")
    source = _source_descriptor(source_root, source_content, source_snapshot, cas_root)
    expected = input_identity(
        source=source, toolchains=toolchains, command=command, outputs=outputs, env=env
    )
    if identity != expected or row.get("input_sha256") != canonical_json_sha256(
        expected
    ):
        raise ValueError(
            "Cargo cache source/toolchain/command/environment identity mismatch"
        )
    workspace = _workspace_identity(expected)
    if row.get("workspace_sha256") != workspace:
        raise ValueError("Cargo workspace differs from admitted cache domain")
    generation_id = row.get("generation_id")
    run_id = row.get("generation_run_id")
    nonce = row.get("execution_nonce_sha256")
    if (
        (generation_id is None) != (workspace is not None)
        or (generation_id is not None and not isinstance(generation_id, str))
        or not isinstance(run_id, str)
        or not run_id
        or not isinstance(nonce, str)
        or _HEX_64.fullmatch(nonce) is None
    ):
        raise ValueError("Cargo cache generation provenance is incomplete")
    target = Path(str(row.get("path")))
    if target != layout.target(_storage_identity(row), generation_id):
        raise ValueError("Cargo cache target is not its identity's coordinate")
    outputs.validate(env, target=target)
    state = row.get("state")
    if state == "cold":
        if row.get("initial_entry_count") != 0:
            raise ValueError("cold Cargo cache is not fresh")
        if row.get("initial_manifest_sha256") != canonical_json_sha256([]):
            raise ValueError("cold Cargo cache manifest is not empty")
        return
    if state != "reused" or workspace is None:
        raise ValueError("Cargo cache prelaunch state is invalid")


def _source_descriptor(
    root: str,
    content: Mapping[str, object],
    snapshot: Mapping[str, object],
    cas_root: Path,
) -> dict[str, object]:
    from tools.proof_queue_pkg.execution_environment import SOURCE_CONTENT_KIND

    if not isinstance(content, Mapping) or not isinstance(snapshot, Mapping):
        raise ValueError(
            "Cargo cache requires independent current source content custody"
        )
    payload = _read(content, cas_root, SOURCE_CONTENT_KIND)
    if payload.get("root") != root or snapshot.get("root") != root:
        raise ValueError("Cargo cache input source root differs from proof custody")
    return {"root": root, "content": dict(content), "git_snapshot": dict(snapshot)}


@dataclass
class CargoCacheLease:
    target: Path
    cas_root: Path
    hold: artifact_index.RunHold
    provenance: dict[str, object]
    environment: ProcessEnvironment
    closed: bool = False

    @property
    def inherited_fds(self) -> tuple[int, ...]:
        """The run-owner lock the command and its descendants inherit."""
        fd = self.hold.inherited_fd
        return () if fd is None else (fd,)

    def close(self) -> None:
        """Release this process's hold; inheriting descendants keep theirs."""
        if self.closed:
            return
        self.closed = True
        artifact_index.release_run(self.hold)


def _terminal_state(receipt: Mapping[str, object]) -> str:
    """Unsafe means a descendant of the run may still live and hold the target."""
    if receipt.get("process_cleanup_safe") is not True:
        return "terminal-cleanup-unsafe"
    return "terminal-cleanup-safe"


def _validate_terminal_payload(
    receipt: Mapping[str, object], provenance: Mapping[str, object]
) -> str:
    if receipt.get("schema") != TERMINAL_RECEIPT_SCHEMA:
        raise ValueError("Cargo cache terminal receipt schema mismatch")
    if not cargo_output_layout.same_root(
        receipt.get("cargo_output_root"), provenance.get("cargo_output_root")
    ):
        raise ValueError("Cargo cache terminal output root mismatch")
    outcome = supervisor_custody.validate_queue_terminal(receipt.get("queue_terminal"))
    if outcome["command_returncode"] != receipt.get("command_returncode") or type(
        outcome["command_returncode"]
    ) is not type(receipt.get("command_returncode")):
        raise ValueError(
            "Cargo cache terminal command result differs from queue outcome"
        )
    expected = {
        "cargo_target_layout": provenance.get("cargo_target_layout"),
        "workspace_sha256": provenance.get("workspace_sha256"),
        "run_id": provenance.get("generation_run_id"),
        "execution_nonce_sha256": provenance.get("execution_nonce_sha256"),
        "input_sha256": provenance.get("input_sha256"),
        "generation_id": provenance.get("generation_id"),
        "target": provenance.get("path"),
    }
    if any(receipt.get(name) != value for name, value in expected.items()):
        raise ValueError("Cargo cache terminal receipt binding mismatch")
    cleanup_safe = receipt.get("process_cleanup_safe")
    if not isinstance(cleanup_safe, bool):
        raise ValueError("Cargo cache terminal receipt binding is incomplete")
    custody = receipt.get("execution_custody_sha256")
    if cleanup_safe and (
        not isinstance(custody, str)
        or _HEX_64.fullmatch(custody) is None
        or not isinstance(receipt.get("guard_receipt"), Mapping)
        or not isinstance(receipt.get("process_supervisor"), Mapping)
    ):
        raise ValueError("Cargo cache cleanup-safe receipt lacks guard custody")
    return _terminal_state(receipt)


def _lifecycle_projection(
    *,
    state: str,
    provenance: Mapping[str, object],
    terminal_receipt: Mapping[str, object],
) -> dict[str, object]:
    return {
        "schema": LIFECYCLE_PROJECTION_SCHEMA,
        "state": state,
        "run_id": provenance["generation_run_id"],
        "execution_nonce_sha256": provenance["execution_nonce_sha256"],
        "input_sha256": provenance["input_sha256"],
        "generation_id": provenance.get("generation_id"),
        "target": provenance["path"],
        "terminal_receipt": dict(terminal_receipt),
    }


def validate_terminal_receipt(
    *,
    result_root: Path,
    projection: Mapping[str, object],
    provenance: Mapping[str, object],
    run_id: str,
    execution_nonce_sha256: str,
) -> dict[str, object]:
    """Validate one run's immutable terminal custody of its target."""
    if projection.get("schema") != LIFECYCLE_PROJECTION_SCHEMA:
        raise ValueError("Cargo cache lifecycle projection schema mismatch")
    if run_id != provenance.get(
        "generation_run_id"
    ) or execution_nonce_sha256 != provenance.get("execution_nonce_sha256"):
        raise ValueError("Cargo cache lifecycle consumer binding mismatch")
    reference = projection.get("terminal_receipt")
    receipt = _read(reference, result_root / "custody-cas", _TERMINAL_RECEIPT_KIND)[
        "receipt"
    ]
    if not isinstance(receipt, Mapping) or not isinstance(reference, Mapping):
        raise ValueError("Cargo cache terminal receipt artifact is malformed")
    state = _validate_terminal_payload(receipt, provenance)
    if dict(projection) != _lifecycle_projection(
        state=state, provenance=provenance, terminal_receipt=reference
    ):
        raise ValueError("Cargo cache lifecycle projection differs from its receipt")
    return dict(receipt)


def record_terminal_receipt(
    *,
    result_root: Path,
    provenance: Mapping[str, object],
    terminal_receipt: Mapping[str, object],
) -> dict[str, object]:
    """Publish one parent-validated terminal receipt and its projection."""
    state = _validate_terminal_payload(terminal_receipt, provenance)
    reference = _artifact(
        result_root / "custody-cas",
        _TERMINAL_RECEIPT_KIND,
        receipt=dict(terminal_receipt),
    )
    return _lifecycle_projection(
        state=state, provenance=provenance, terminal_receipt=reference
    )


def acquire(
    *,
    result_root: Path,
    source_root: Path,
    toolchains: Mapping[str, object],
    command: Sequence[str],
    outputs: cargo_output_environment.CargoOutputEnvironment,
    env: Mapping[str, str],
    requested_target: str | None,
    run_id: str,
    execution_nonce_sha256: str,
    timeout_s: float,
    source_snapshot: Mapping[str, object],
    source_content: Mapping[str, object],
    cargo_output_root: Mapping[str, object] | None = None,
) -> CargoCacheLease:
    started = time.perf_counter()
    if _HEX_64.fullmatch(execution_nonce_sha256) is None:
        raise ValueError("Cargo cache generation requires an execution nonce digest")
    layout = cargo_output_layout.CargoOutputLayout.create(
        result_root=result_root, declaration=cargo_output_root, source_root=source_root
    )
    if outputs.external_placement != (cargo_output_root is not None):
        raise ValueError("Cargo output roles differ from admitted placement")
    cas_root = result_root / "custody-cas"
    source_path = source_root.resolve(strict=True)
    source_manifest = _source_descriptor(
        str(source_path), source_content, source_snapshot, cas_root
    )
    identity = input_identity(
        source=source_manifest,
        toolchains=toolchains,
        command=command,
        outputs=outputs,
        env=env,
    )
    digest = canonical_json_sha256(identity)
    workspace = _workspace_identity(identity)
    generation_id = None if workspace is not None else secrets.token_hex(8)
    target = layout.target(workspace or digest, generation_id)
    if target.is_relative_to(source_path) or source_path.is_relative_to(target):
        raise ValueError("Cargo cache output overlaps admitted source")
    try:
        hold = artifact_index.hold_run(
            target, timeout_s=max(0.0, min(timeout_s, _HOLDER_WAIT_S))
        )
    except FileLockTimeout as exc:
        raise TargetHeld(target) from exc
    if hold is None:
        raise ValueError(f"proof Cargo target {target} is not a storage coordinate")
    try:
        # A shortfall runs the one collector on the output root, whose targets
        # are storage-record coordinates (``layout.targets_root``). It runs
        # after the hold, so it keeps this run's own target (RUN_OWNED).
        capacity_admission = admit_build_capacity(
            layout.capacity_paths(),
            env=env,
            artifact_root=layout.targets_root.parent,
        ).as_dict()
        reused = workspace is not None and hold.existed
        if not reused:
            custody_cas._durable_makedirs(target.parent)
            target.mkdir(exist_ok=False)
            file_publication.fsync_directory(target.parent)
        inputs = _artifact(cas_root, _INPUT_KIND, identity=identity)
        provenance: dict[str, object] = {
            "schema": SCHEMA,
            "cargo_target_layout": cargo_output_layout.TARGET_LAYOUT,
            "role": "build-output",
            "path": str(target),
            "run_owned": True,
            "state": "reused" if reused else "cold",
            **({"workspace_sha256": workspace} if workspace is not None else {}),
            "input_sha256": digest,
            "inputs": inputs,
            "initial_entry_count": None if reused else 0,
            "initial_manifest_sha256": None if reused else canonical_json_sha256([]),
            "requested_target": requested_target,
            "effective_target": str(target),
            "selection_s": time.perf_counter() - started,
            "disk_capacity_admission": capacity_admission,
            **({"generation_id": generation_id} if generation_id is not None else {}),
            "generation_run_id": run_id,
            **(
                {"cargo_output_root": dict(cargo_output_root)}
                if cargo_output_root is not None
                else {}
            ),
            "execution_nonce_sha256": execution_nonce_sha256,
        }
        bound_environment = ProcessEnvironment(
            outputs.bind(env, target=target), rule=ProcessEnvironment(env).rule
        )
        validate_prelaunch(
            provenance,
            cargo_output_root=cargo_output_root,
            cas_root=cas_root,
            command=command,
            outputs=outputs,
            env=bound_environment,
            toolchains=toolchains,
            source_root=str(source_path),
            source_snapshot=source_snapshot,
            source_content=source_content,
        )
        return CargoCacheLease(target, cas_root, hold, provenance, bound_environment)
    except BaseException:
        artifact_index.release_run(hold)
        raise
