"""Guard-owned scratch: terminal receipts, never age or PID, permit deletion.

The parent allocates and binds the target before exposing it to the child.
The parent guard publishes terminal evidence after process-tree closure. When
a guard dies or cannot prove closure, marker reconciliation proves it later
and hands that evidence to ``resolve_guard_scratch``.
Owner/terminal records and the OS lock live outside the deletable target.
A reclaimed generation holds no custody, so its receipts are removed: the
generation namespace holds only live, retained, blocked or unresolved work.

Every record here describes processes, so none crosses a durability barrier
(HF-382). A process crash loses no page-cache write. An OS crash kills every
process a record names, but it can persist the protocol's writes in any
order: a record may be absent, empty, or older than its neighbours, and a
namespace move may be undone while the receipt after it survives. Readers
hold the generation lock, so no writer is active; such residue preserves the
payload, blocks the generation and is reported once. Residue never grants
deletion: only a readable retained owner whose terminal receipt and payload
identity agree deletes a payload, and that receipt was written after the
closure it records; a reclaimed owner removes only receipts.
"""

from __future__ import annotations

from collections.abc import Callable, Generator, Iterable, Mapping
from contextlib import contextmanager
from dataclasses import asdict, dataclass, field as dataclass_field
from functools import partial
from pathlib import Path
import errno
import hashlib
from enum import StrEnum
import json
import os
import re
import reprlib
import secrets
import stat
import tempfile
import time
import warnings
import weakref

from molt.durable_file_identity import (
    DurableFileIdentity,
    file_identity,
)
from molt.exact_json import (
    ExactJsonError,
    canonical_json_sha256,
    encode_exact,
    read_exact,
    write_exact,
)
from molt.file_deletion import delete_path, unlink_file
from molt.path_custody import directory_walk_path
from molt.file_locks import (
    _FileLockHandle,
    _try_acquire_file_lock,
    _release_file_lock,
    _file_lock_owned_operation,
)
from molt.file_publication import (
    PublicationDurability,
    is_link_like,
    metadata_is_link_like,
    namespace_move_exclusive,
    namespace_publish_directory_exclusive,
    resolve_owned_path,
)
from molt.custody_layout import SCRATCH_DIRNAME
from molt.default_paths import hot_path
from molt.disk_capacity import (
    CapacityVolume,
    DiskCapacityError,
    require_scratch_capacity,
)
from molt.dx import (
    PROOF_SCRATCH_ROOT_ENV,
    artifact_root,
    proof_scratch_root,
    scratch_dir,
    scratch_storage,
)
from molt.memory_guard_paths import STATE_ROOT_ENV, memory_guard_state_root
from molt.toolchain_identity import StableRegularFileError
from molt.typed_cache import typed_cache


SCHEMA = "molt.guard-scratch.v2"
_TOKEN = re.compile(r"[0-9a-f]{32}")
_TARGET_NAME = re.compile(r"pt-[a-z0-9_]{8}")
_MAX_RECEIPT_BYTES = 65536
SCRATCH_ENV = "MOLT_GUARD_SCRATCH_ROOT"
# The generation namespace. A lease target is its sibling:
# <scratch>/gs/<token> owns <scratch>/pt-*.
_ROOT_DIRNAME = "gs"
# Reclaimed generations move here before their receipts are deleted.
_REMOVING_DIRNAME = "removing"
# Allocation receipt inside a lease target. A file identity alone cannot
# tell a replacement directory from the original: Linux reuses a freed inode
# number. The receipt's nonce, recorded in the owner, can.
_TARGET_RECEIPT = ".molt-scratch-target.json"
# Process-lifetime custody: an OS crash that loses a record also killed every
# process the record names, so a barrier would buy nothing (module docstring).
_RECORDS = PublicationDurability.RECONSTRUCTIBLE
# The removed archive producer's two failed-scratch block reasons (HF-694).
# Only explicit cleanup reads them (``_legacy_blocked_failure``); no current
# producer writes them.
_LEGACY_ARCHIVE_AWAITED = "failure evidence awaits archive"
# Guard exits retry a failed payload removal this many times. The sweep whose
# attempt exhausts them reports it as an error; later sweeps list it under
# ``awaiting_cleanup``, printed as one count line, and only explicit
# cleanup retries it.
_REMOVAL_ATTEMPTS = 3
# The owner keeps the first and the last few removal errors, each cut to a
# bound, so repeated explicit retries cannot outgrow the receipt reader.
_REMOVAL_ERRORS_KEPT = 3
_REMOVAL_ERROR_CHARS = 512
_LEGACY_ARCHIVE_UNAVAILABLE = "failure evidence preserved; archive unavailable: "


class ScratchFinalizationPhase(StrEnum):
    """Disjoint scratch-finalization operations; never deletion authority."""

    TERMINAL_PUBLICATION = "terminal_publication"
    PAYLOAD_RECLAMATION = "payload_reclamation"
    RECEIPT_REMOVAL = "receipt_removal"
    RETENTION_SWEEP = "retention_sweep"
    LEASE_RELEASE = "lease_release"


@dataclass(slots=True)
class ScratchFinalizationTimings:
    """One finalization's bounded wall-time diagnostics, including failures.

    None means unentered. Repeated releases add their actual intervals;
    callers must not nest measurements of the same operation.
    """

    _elapsed_s: dict[ScratchFinalizationPhase, float | None] = dataclass_field(
        default_factory=lambda: dict.fromkeys(ScratchFinalizationPhase)
    )

    @contextmanager
    def measure(self, phase: ScratchFinalizationPhase) -> Generator[None, None, None]:
        started = time.perf_counter()
        try:
            yield
        finally:
            elapsed = max(0.0, time.perf_counter() - started)
            previous = self._elapsed_s[phase]
            self._elapsed_s[phase] = elapsed + (0.0 if previous is None else previous)

    def json_payload(self) -> dict[str, float | None]:
        return {
            phase.value: self._elapsed_s[phase] for phase in ScratchFinalizationPhase
        }


class ScratchBusy(RuntimeError):
    """An active owner or another reclaimer holds the generation lock."""


class _CrashResidue(ValueError):
    """A receipt or move that only an interrupted protocol leaves behind.

    A writer publishes each record atomically under the generation lock, so a
    locked reader meets an absent or undecodable record, or a payload out of
    step with its owner, only after an OS crash reordered or dropped writes.
    A decodable record that names another generation is never residue.
    """


@dataclass(frozen=True, slots=True)
class ScratchRetention:
    """A newest-first retention bound: a maximum entry count and byte total.

    Guard scratch and proof-queue run evidence share this rule. A consumer
    visits entries newest first and keeps each one that `admits` allows.
    """

    count: int = 3
    bytes: int = 2 * 1024**3

    def __post_init__(self) -> None:
        if any(
            type(value) is not int or value < 0 for value in (self.count, self.bytes)
        ):
            raise ValueError("scratch retention limits must be nonnegative integers")

    def admits(self, *, kept_count: int, kept_bytes: int, size: int) -> bool:
        """Keep the next entry only while both bounds still hold."""
        return kept_count < self.count and kept_bytes + size <= self.bytes


@dataclass(frozen=True, slots=True)
class _ScratchTerminal:
    digest: str
    finished_ns: int
    retained_bytes: int
    success: bool
    # The lease target the payload left; None for an absent-source receipt.
    source_target: str | None


@dataclass(slots=True)
class GuardScratchLease:
    generation: Path
    target: Path
    owner: dict[str, object]
    lock: _FileLockHandle | None
    # Set by the owner's finish when its generation reached reclaimed.
    reclaimed: bool = False
    # Set by the owner's finish when the shared pending namespace refused
    # its index: a whole-root diagnostic, built from the reclaim outcome.
    unindexed: str | None = None

    def release(self) -> None:
        if self.lock is not None:
            _release_file_lock(self.lock)
            self.lock = None


def scratch_root(repo_root: Path, environ: Mapping[str, str]) -> Path:
    """Return the preferred guard scratch namespace without admitting a run."""
    root, _, _ = _scratch_placement(repo_root, environ)
    return root


def scratch_roots(repo_root: Path, environ: Mapping[str, str]) -> tuple[Path, ...]:
    """Return the guard scratch namespaces that can hold this placement's leases."""
    root, _, alternate = _scratch_placement(repo_root, environ)
    return (root,) if alternate is None else (root, resolve_owned_path(alternate))


def outermost_lease_target(path: Path) -> Path | None:
    """The outermost guard lease target at or above ``path``, or None.

    A lease target holds the receipt its parent guard wrote
    (``acquire_guard_scratch``). A nested guard whose environment points into
    a test's storage allocates inside the outer lease, so the outermost
    receipt bounds the storage of the whole guarded process tree.
    """
    found: Path | None = None
    for directory in (path, *path.parents):
        if (directory / _TARGET_RECEIPT).is_file():
            found = directory
    return found


class StorageCustodyRefused(RuntimeError):
    """A process in a pytest tree tried to write outside its guard lease."""


def _runs_tests(environ: Mapping[str, str]) -> bool:
    return bool(environ.get("PYTEST_CURRENT_TEST") or environ.get("PYTEST_VERSION"))


@typed_cache(maxsize=None)
def _posix_test_ancestor() -> bool:
    """An outer guard may host pytest without any initial pytest markers."""
    from molt.process_model import ancestor_invocations
    from molt.pytest_memory_guard_bootstrap import (
        PYTEST_OUTER_GUARD_REEXEC_ENV,
        python_pytest_invocation_args,
    )

    return any(
        _runs_tests(env)
        or env.get(PYTEST_OUTER_GUARD_REEXEC_ENV)
        or python_pytest_invocation_args(orig_argv=argv, runtime_argv=argv) is not None
        for argv, env in ancestor_invocations()
    )


@typed_cache(maxsize=None)
def _below_a_test_session(deleting: bool) -> bool:
    """Whether an ancestor runs tests or is the guard that hosts a session.

    Fixed for the process; the evidence is the host's typed plan
    (``process_model.ANCESTRY_EVIDENCE``). With kernel environments no
    descendant can drop the markers; the hosting guard's own marker counts
    only in an ancestor, since that guard allocates the session's lease on
    the real scratch root. Windows sees ancestors' command lines, not their
    environments: creation trusts them, deletion refuses under any visible
    pytest command or an unreadable snapshot. A host with no evidence
    refuses deletion. Neither sees a pytest ancestor started under another
    program name.
    """
    from molt.process_model import (
        ANCESTRY_EVIDENCE,
        AncestryEvidence,
        pytest_ancestor_command,
    )
    from molt.pytest_memory_guard_bootstrap import (
        PYTEST_OUTER_GUARD_REEXEC_ENV,
        reexeced_here,
    )

    match ANCESTRY_EVIDENCE:
        case AncestryEvidence.KERNEL_ENVIRONMENT:
            return _posix_test_ancestor()
        case AncestryEvidence.COMMAND_LINES:
            # Windows spawns the hosting guard from the pytest launcher
            # (``handoff_to_outer_guard``); that guard is not in the tree.
            hosting_guard = reexeced_here(os.environ, PYTEST_OUTER_GUARD_REEXEC_ENV)
            return (
                deleting
                and not hosting_guard
                and pytest_ancestor_command() is not False
            )
        case AncestryEvidence.NONE:
            return deleting


def test_storage_lease(
    path: Path, environ: Mapping[str, str] | None = None
) -> Path | None:
    """The guard scratch lease that holds ``path`` when this process is in a
    pytest tree, else None.

    A lease alone does not make storage a test's: host guarded commands hold
    leases too. Under both, the session owns ``path`` (its base directory
    lies in its lease), so durable repository state may live there for the
    session's life (``dx``'s artifact-root binding check).
    """
    lease = outermost_lease_target(Path(os.path.abspath(path)))
    if lease is None:
        return None
    view = os.environ if environ is None else environ
    return lease if _runs_tests(view) or _below_a_test_session(False) else None


def storage_custody_refusal(
    paths: Iterable[Path],
    action: str,
    environ: Mapping[str, str] | None = None,
    *,
    deleting: bool = False,
) -> str | None:
    """Why this process must not ``action`` at ``paths``, or None.

    The one custody authority for tests: a process in a pytest tree (this
    process runs tests, or an ancestor does) writes storage only inside a
    guard scratch lease, the directory holding the receipt its parent guard
    wrote. Every test's base directory is one; a host artifact root never
    is. No environment variable names an allowed path.

    Cost: callers ask only when they are about to create storage or APPLY
    the collector. Paths inside a lease and a process that runs tests
    decide from stats and its own environment. An installed compiler has
    no test custody and stops there. Only a checkout process writing
    outside a lease reads its ancestors (about 1.5 ms, once per process).
    """
    outside = [
        path
        for path in paths
        if outermost_lease_target(Path(os.path.abspath(path))) is None
    ]
    if not outside:
        return None
    if not _runs_tests(os.environ if environ is None else environ):
        from molt.source_root import compiler_source_root, installed_distribution_root

        if installed_distribution_root(compiler_source_root()) is not None:
            return None
        if not _below_a_test_session(deleting):
            return None
    return (
        f"{action} refused at {outside[0]}: this process is in a pytest tree "
        "and the path lies outside every guard scratch lease"
    )


def require_storage_custody(
    paths: Iterable[Path], action: str, *, deleting: bool = False
) -> None:
    if (
        refusal := storage_custody_refusal(paths, action, deleting=deleting)
    ) is not None:
        raise StorageCustodyRefused(refusal)


def bound_scratch_roots(
    repo_root: Path, environ: Mapping[str, str]
) -> tuple[Path, ...]:
    """Find the roots of a hot binding for retention outside queue state."""
    preferred, artifact_scratch, _ = _artifact_scratch_roots(repo_root, environ)
    if preferred == artifact_scratch:
        return ()
    return resolve_owned_path(preferred), resolve_owned_path(artifact_scratch)


def _scratch_placement(
    repo_root: Path, environ: Mapping[str, str]
) -> tuple[Path, Path | None, Path | None]:
    # A short root preserves Windows compiler/linker path budget.
    # A queue-issued state root supplies default data placement. An explicit
    # storage root selects data independently; control state stays unchanged.
    storage = scratch_storage(environ)
    if storage.mode == "memory":
        assert storage.root is not None
        # Refuse missing unique-mount capability before allocating a generation.
        file_identity(storage.root)
    if storage.root is None and environ.get(STATE_ROOT_ENV, "").strip():
        root = memory_guard_state_root(repo_root, environ).parent / _ROOT_DIRNAME
        return resolve_owned_path(root / "v2"), None, None
    preferred, artifact_scratch, artifact = _artifact_scratch_roots(repo_root, environ)
    # Proofs build isolated Cargo workspaces below their scratch lease too.
    # Keep these on the admitted artifact volume, including child pytest runs.
    target = environ.get("CARGO_TARGET_DIR")
    if target and storage.root is None and Path(target).is_relative_to(artifact):
        preferred = artifact_scratch
    return (
        resolve_owned_path(preferred),
        artifact,
        artifact_scratch if preferred != artifact_scratch else None,
    )


def _artifact_scratch_roots(
    repo_root: Path, environ: Mapping[str, str]
) -> tuple[Path, Path, Path]:
    artifact = artifact_root(repo_root, environ)
    selected = scratch_dir(repo_root, _ROOT_DIRNAME, environ, artifact=artifact)
    preferred = selected
    if selected.parent == artifact / SCRATCH_DIRNAME:
        preferred = hot_path(artifact, SCRATCH_DIRNAME, _ROOT_DIRNAME)
    return preferred / "v2", selected / "v2", artifact


def _generation(root: Path, token: str) -> Path:
    if _TOKEN.fullmatch(token) is None:
        raise ValueError("scratch requires an exact guard token")
    return resolve_owned_path(root / token)


def _live_identity(path: Path) -> tuple[int, int]:
    metadata = path.lstat()
    if (
        not stat.S_ISDIR(metadata.st_mode)
        or metadata_is_link_like(metadata)
        or not metadata.st_ino
    ):
        raise ValueError("scratch target must be a direct directory")
    return metadata.st_dev, metadata.st_ino


def _identity(path: Path) -> dict[str, str]:
    _live_identity(path)
    return file_identity(path).payload()


def _same_identity(left: object, right: object) -> bool:
    """Decode persisted identities before comparing filesystem custody."""
    try:
        return DurableFileIdentity.from_payload(
            left
        ) == DurableFileIdentity.from_payload(right)
    except ValueError:
        return False


def _same_owner(left: Mapping[str, object], right: Mapping[str, object]) -> bool:
    if not _same_identity(left.get("target_identity"), right.get("target_identity")):
        return False
    return {key: value for key, value in left.items() if key != "target_identity"} == {
        key: value for key, value in right.items() if key != "target_identity"
    }


def _target(generation: Path, owner: Mapping[str, object]) -> Path:
    raw = owner.get("target")
    if not isinstance(raw, str):
        raise ValueError("scratch target path is missing")
    target = resolve_owned_path(Path(raw))
    if owner.get("state") in {"leased", "indeterminate"}:
        if (
            target.parent != generation.parent
            or _TARGET_NAME.fullmatch(target.name) is None
        ):
            raise ValueError("scratch target is outside its exact allocation namespace")
    elif target != generation / "payload":
        raise ValueError("terminal scratch must be inside its own generation")
    return target


@contextmanager
def _locked(generation: Path) -> Generator[None]:
    """Hold one existing generation's lock; never create or revive custody.

    A remover moves a reclaimed generation away without its lock. Opening
    the lock must not create the generation again, and a generation that
    moved between the check and the lock is gone.
    """
    resolve_owned_path(generation)
    identity = _live_identity(generation)
    try:
        handle = _try_acquire_file_lock(
            resolve_owned_path(generation / "lock"), create=False
        )
    except FileNotFoundError as error:
        # A live owner holds its lock file; a remover moves the whole
        # generation. A generation left without one lost it to a crash.
        if _live_identity(generation) != identity:
            raise
        raise _CrashResidue(f"scratch generation lock is absent: {error}") from error
    if handle is None:
        raise ScratchBusy(f"scratch generation is busy: {generation}")
    try:
        resolve_owned_path(generation)
        if _live_identity(generation) != identity:
            raise FileNotFoundError(
                errno.ENOENT, "scratch generation was removed", str(generation)
            )
        yield
    finally:
        _release_file_lock(handle)


def _owner_mismatch(
    generation: Path, field: str, expected: object, observed: object
) -> ValueError:
    formatter = reprlib.Repr()
    formatter.maxstring = 512

    def display(value: str) -> str:
        # Diagnostics must not echo custody tokens or unbounded child metadata.
        return formatter.repr(re.sub(r"[0-9a-f]{32}", "<token>", value, flags=re.I))

    details = []
    for label, value in (("expected", expected), ("observed", observed)):
        detail = f"{label}_type={type(value).__name__}"
        if isinstance(value, str):
            if field == "token":
                detail += f" {label}=<redacted,length={len(value)}>"
            else:
                detail += f" {label}={display(value)}"
        details.append(detail)
    return ValueError(
        f"scratch owner mismatch: {display(str(generation))}; field={field}; "
        + "; ".join(details)
    )


def _same_owned_path(expected: object, observed: object) -> bool:
    if not isinstance(expected, str) or not isinstance(observed, str):
        return False
    canonical = resolve_owned_path(Path(expected))
    # Identical spelling still crosses the custody validator once. Reusing its
    # result within this comparison is not a cache across locks or mutations.
    return expected == observed or canonical == resolve_owned_path(Path(observed))


def _read_receipt(path: Path, *, label: str, absent_is_residue: bool = True) -> object:
    """Decode one receipt; name what only a crash leaves as residue.

    An empty, torn or undecodable leaf is residue, and so is one over the
    receipt size bound or outside the exact interchange format: no current
    writer produces it, and its generation must block alone rather than fail
    every sweep that meets it (HF-479). An absent leaf is residue only where
    the protocol published it before the reader can look; a pending index can
    vanish under another locked transition instead.
    """
    try:
        return read_exact(
            resolve_owned_path(path), max_bytes=_MAX_RECEIPT_BYTES, label=label
        )
    except StableRegularFileError as error:
        # The stable reader reports an absent leaf through its own error.
        if not absent_is_residue or not isinstance(error.__cause__, FileNotFoundError):
            raise
        # A POSIX remover can move a reclaimed generation after _locked
        # acquired its file. Missing the whole namespace is completion, not
        # a lost receipt in a surviving generation. Let both readers use
        # their existing absent-generation disposition.
        if not os.path.lexists(path.parent):
            raise
        raise _CrashResidue(f"{label} is absent: {path}") from error
    except (json.JSONDecodeError, UnicodeDecodeError, ExactJsonError) as error:
        raise _CrashResidue(f"{label} is undecodable: {path}: {error}") from error


def _owner(generation: Path) -> dict[str, object]:
    if generation.parent.name != "v2":
        raise ValueError("foreign scratch version; retained by the storage authority")
    value = _read_receipt(generation / "owner.json", label="scratch owner")
    if not isinstance(value, dict):
        raise _owner_mismatch(generation, "owner", {}, value)
    for field, expected in (
        ("schema", SCHEMA),
        ("token", generation.name),
        ("generation", str(generation)),
    ):
        observed = value.get(field)
        matches = (
            _same_owned_path(expected, observed)
            if field == "generation"
            else observed == expected
        )
        if not matches:
            raise _owner_mismatch(generation, field, expected, observed)
    states = {
        "leased",
        "indeterminate",
        "retiring",
        "retained",
        "reclaiming",
        "reclaimed",
        "blocked",
    }
    state = value.get("state")
    if not isinstance(state, str) or state not in states:
        raise _owner_mismatch(
            generation, "state", "one of " + ", ".join(sorted(states)), state
        )
    if not isinstance(value.get("target_identity"), dict):
        raise _owner_mismatch(
            generation, "target_identity", {}, value.get("target_identity")
        )
    DurableFileIdentity.from_payload(value["target_identity"])
    return value


def windows_temporary_directory_mode(mode: int) -> int:
    """Retain inherited Windows ACLs instead of installing a user-only DACL."""
    return 0o755 if mode == 0o700 else mode


def new_temporary_directory(root: Path, *, prefix: str = "tmp") -> Path:
    """Atomically allocate under admitted custody, preserving Windows inherited ACLs."""
    if not isinstance(prefix, str) or any(
        value in prefix for value in ("/", "\\", "\0")
    ):
        raise ValueError("temporary directory prefix must be a confined basename")
    root = root.resolve(strict=True)
    mode = windows_temporary_directory_mode(0o700) if os.name == "nt" else 0o700
    for _attempt in range(100):
        name = "".join(
            secrets.choice("abcdefghijklmnopqrstuvwxyz0123456789_") for _ in range(8)
        )
        path = root / (prefix + name)
        try:
            path.mkdir(mode=mode)
        except FileExistsError:
            continue
        return path
    raise FileExistsError("cannot allocate a unique guard-owned scratch directory")


def _cleanup_temporary_directory(
    path: Path, identity: tuple[int, int], *, warn: bool = False
) -> None:
    try:
        current = _live_identity(path)
    except FileNotFoundError:
        return
    if current != identity:
        raise ValueError("temporary directory allocation changed before cleanup")
    removed, error = delete_path(path)
    if not removed:
        raise OSError(f"cannot clean owned temporary directory {path}: {error}")
    if warn:
        warnings.warn(
            f"Implicitly cleaning up owned temporary directory {path}", ResourceWarning
        )


class OwnedTemporaryDirectory:
    """One host-correct directory allocation and its identity-fenced lifetime."""

    def __init__(self, *, prefix: str = "tmp", dir: str | Path | None = None) -> None:
        self._initialize(
            new_temporary_directory(
                Path(tempfile.gettempdir()) if dir is None else Path(dir), prefix=prefix
            )
        )

    @classmethod
    def for_guard(
        cls, environ: Mapping[str, str], *, prefix: str
    ) -> OwnedTemporaryDirectory:
        """Bind the identity of a helper allocation under its execution lease."""
        owner = cls.__new__(cls)
        owner._initialize(new_guarded_directory(environ, prefix=prefix))
        return owner

    @classmethod
    def for_publication(
        cls, destination: Path, *, purpose: str
    ) -> OwnedTemporaryDirectory:
        """Own and report a private staging tree beside its publication."""
        from molt import input_report
        from molt.file_publication import staged_file_path

        stage = staged_file_path(destination, purpose=purpose, suffix=".stage")
        mode = windows_temporary_directory_mode(0o700) if os.name == "nt" else 0o700
        stage.mkdir(mode=mode)
        owner = cls.__new__(cls)
        owner._initialize(stage)
        input_report.report_build_stage(stage)
        return owner

    def _initialize(self, path: Path) -> None:
        self._path = path
        self.name = str(self._path)
        self._identity = _live_identity(self._path)
        self._finalizer = weakref.finalize(
            self, _cleanup_temporary_directory, self._path, self._identity, warn=True
        )

    def __enter__(self) -> str:
        return self.name

    def __exit__(self, exc_type: object, exc: object, traceback: object) -> None:
        self.cleanup()

    def retain(self) -> Path:
        """Keep this allocation after the owner dies; explicit cleanup stays available."""
        self._finalizer.detach()
        return self._path

    def cleanup(self) -> None:
        self._finalizer.detach()
        _cleanup_temporary_directory(self._path, self._identity)


def acquire_guard_scratch(
    repo_root: Path, environ: Mapping[str, str]
) -> GuardScratchLease:
    """Parent-only allocation; never recover ownership from child-writable data.

    Admission runs first: the run does not start unless the scratch volume
    has the scratch budget free.
    """
    token = environ["MOLT_MEMORY_GUARD_TOKEN"]
    marker = resolve_owned_path(Path(environ["MOLT_MEMORY_GUARD_MARKER"]))
    root, artifact, alternate = _scratch_placement(repo_root, environ)
    try:
        require_scratch_capacity([root], env=environ, artifact_root=artifact)
    except DiskCapacityError as error:
        shortfall = error.shortfall()
        if (
            alternate is None
            or shortfall is None
            or shortfall.volume is not CapacityVolume.HOT
        ):
            raise
        assert artifact is not None
        measured_hot = error.rejected[0].measured_path
        assert measured_hot is not None
        artifact_device = artifact.stat().st_dev
        if artifact_device == measured_hot.stat().st_dev:
            raise
        root = resolve_owned_path(alternate)
        receipt = require_scratch_capacity([root], env=environ, artifact_root=artifact)
        measured_artifact = receipt.probes[0].measured_path
        assert measured_artifact is not None
        if measured_artifact.stat().st_dev != artifact_device:
            raise ValueError(f"guard scratch is outside the artifact volume: {root}")
    generation = _generation(root, token)
    require_storage_custody((generation,), "guard scratch allocation")
    generation.mkdir(parents=True)
    handle = _try_acquire_file_lock(resolve_owned_path(generation / "lock"))
    if handle is None:
        raise RuntimeError("new scratch generation unexpectedly locked")
    target: Path | None = None
    try:
        target = new_temporary_directory(generation.parent, prefix="pt-")
        nonce = secrets.token_hex(16)
        _write_target_receipt(target, nonce)
        owner = {
            "schema": SCHEMA,
            "token": token,
            "generation": str(generation),
            "guard_marker": str(marker),
            "target": str(target),
            "target_identity": _identity(target),
            "target_receipt": nonce,
            "state": "leased",
        }
        write_exact(
            generation / "owner.json", owner, exclusive=True, durability=_RECORDS
        )
        return GuardScratchLease(generation, target, owner, handle)
    except BaseException as error:
        _release_file_lock(handle)
        error.add_note(
            f"scratch allocation preserved: generation={generation} target={target}"
        )
        raise


def _write_target_receipt(target: Path, nonce: str) -> None:
    """Write the allocation receipt with no durability barrier.

    A crash that loses or truncates it only blocks adoption of this target,
    which fails closed; every guarded launch is spared an fsync.
    """
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0)
    with os.fdopen(os.open(target / _TARGET_RECEIPT, flags, 0o600), "wb") as stream:
        stream.write(encode_exact({"schema": SCHEMA, "nonce": nonce}))


def _generation_of_target(target: Path, token: str) -> Path:
    """Return the generation that owns a lease target (``acquire_guard_scratch``)."""
    return _generation(resolve_owned_path(target.parent), token)


def guard_scratch(environ: Mapping[str, str]) -> Path:
    """Consume the parent's allocation; child metadata never grants deletion.

    The generation comes from the allocation this process inherited, its
    lease target and guard token, never from a state root. A process may
    point the guards it starts at another state root (the test session
    does); that cannot move the lease it already holds.
    """
    raw_target = environ.get(SCRATCH_ENV, "").strip()
    if not raw_target:
        raise ValueError("scratch is not the active parent's allocation")
    generation = _generation_of_target(
        Path(raw_target), environ.get("MOLT_MEMORY_GUARD_TOKEN", "")
    )
    owner = _owner(generation)
    target = _target(generation, owner)
    if (
        owner["state"] != "leased"
        or not _same_owned_path(
            owner.get("guard_marker"), environ.get("MOLT_MEMORY_GUARD_MARKER")
        )
        or not _same_owned_path(str(target), environ.get(SCRATCH_ENV))
        or not _same_identity(_identity(target), owner["target_identity"])
    ):
        raise ValueError("scratch is not the active parent's allocation")
    return target


def environment_outliving_guard(environ: Mapping[str, str]) -> dict[str, str]:
    """The environment for a process that outlives the guard that started it.

    A persistent daemon (a backend suite daemon, Lima's hostagent) must not
    name what its starting guard retires when its command returns: the
    guard's token and marker, its scratch root, and every temporary-directory
    variable that points into that scratch. The other variables stay.
    """
    result = dict(environ)
    scratch = result.pop(SCRATCH_ENV, None)
    result.pop("MOLT_MEMORY_GUARD_TOKEN", None)
    result.pop("MOLT_MEMORY_GUARD_MARKER", None)
    if scratch:
        root = Path(scratch).resolve()
        for key in ("PYTEST_DEBUG_TEMPROOT", "TMPDIR", "TMP", "TEMP"):
            raw = result.get(key)
            if raw:
                try:
                    Path(raw).resolve().relative_to(root)
                except ValueError:
                    continue
                result.pop(key, None)
    return result


def tree_bytes(target: Path) -> int:
    """Sum regular-file bytes below one directory; never follow a link.

    A scratch allocation receipt is custody, not payload, so it never counts.
    """
    root = directory_walk_path(target, target.lstat()) if os.name == "nt" else target
    total = 0
    receipt = root / _TARGET_RECEIPT
    stack = [root]
    while stack:
        with os.scandir(stack.pop()) as entries:
            for entry in entries:
                path = Path(entry.path)
                if path == receipt:
                    continue
                metadata = entry.stat(follow_symlinks=False)
                if metadata_is_link_like(metadata):
                    continue
                if stat.S_ISDIR(metadata.st_mode):
                    stack.append(path)
                else:
                    total += metadata.st_size
    return total


def _terminal(generation: Path, owner: Mapping[str, object]) -> _ScratchTerminal:
    _target(generation, owner)
    terminal = _read_receipt(generation / "terminal.json", label="scratch terminal")
    if not isinstance(terminal, dict):
        raise ValueError("scratch terminal receipt does not authorize reclamation")
    digest = canonical_json_sha256(terminal)
    success = terminal.get("success")
    finished_ns = terminal.get("finished_ns")
    retained_bytes = terminal.get("retained_bytes")
    if (
        terminal.get("schema") != SCHEMA
        or terminal.get("token") != owner["token"]
        or not _same_identity(terminal.get("target_identity"), owner["target_identity"])
        or not _same_owned_path(terminal.get("target"), owner.get("target"))
        or not _same_owned_path(str(generation), terminal.get("generation"))
        or terminal.get("closed") is not True
        or type(success) is not bool
        or type(finished_ns) is not int
        or finished_ns < 0
        or type(retained_bytes) is not int
        or retained_bytes < 0
        or digest != owner.get("terminal_digest")
    ):
        raise ValueError("scratch terminal receipt does not authorize reclamation")
    source = terminal.get("source_target")
    return _ScratchTerminal(
        digest=digest,
        finished_ns=finished_ns,
        retained_bytes=retained_bytes,
        success=success,
        source_target=(
            source
            if isinstance(source, str)
            and terminal.get("source_target_absent") is not True
            else None
        ),
    )


def _require_move_committed(
    owner: Mapping[str, object], terminal: _ScratchTerminal
) -> None:
    """Refuse an owner whose payload still sits at its lease target.

    Retirement moves the payload into its generation and only then records
    a terminal state. An OS crash can keep that state and undo the move; the
    payload is then not gone but outside, and only its identity shows it.
    """
    if terminal.source_target is None:
        return
    try:
        undone = _same_identity(
            _identity(Path(terminal.source_target)), owner["target_identity"]
        )
    except (OSError, ValueError):
        return
    if undone:
        raise _CrashResidue("the payload move into the generation was undone")


def _index_path(generation: Path) -> Path:
    return resolve_owned_path(
        generation.parent / "pending" / (generation.name + ".json")
    )


def _drop_index(generation: Path) -> None:
    _index_path(generation).unlink(missing_ok=True)


def _publish_index(generation: Path, terminal_digest: str) -> None:
    # The shared discovery namespace contains committed entries only. Atomic
    # JSON's private write stages belong behind this generation's held lock,
    # never beside entries that another guard may be enumerating. A stage
    # that a crash left behind was never committed, so the lock holder
    # replaces it.
    staged = resolve_owned_path(generation / "pending.json")
    write_exact(
        staged,
        {"schema": SCHEMA, "terminal_digest": terminal_digest},
        durability=_RECORDS,
    )
    destination = _index_path(generation)
    destination.parent.mkdir(parents=True, exist_ok=True)
    namespace_move_exclusive(staged, destination)


@dataclass(frozen=True, slots=True)
class _RemovalAttempts:
    """Failed removal attempts: their count and a bounded error sample."""

    count: int
    errors: tuple[str, ...]

    @classmethod
    def of(cls, owner: Mapping[str, object]) -> _RemovalAttempts:
        count = owner.get("removal_attempts", 0)
        errors = owner.get("removal_errors", [])
        if (
            type(count) is not int
            or count < 0
            or not isinstance(errors, list)
            or not all(isinstance(error, str) for error in errors)
            or len(errors) > min(count, 2 * _REMOVAL_ERRORS_KEPT)
        ):
            raise ValueError("scratch removal attempt record is malformed")
        return cls(count, tuple(errors))

    def summary(self) -> str:
        shown = "; ".join(self.errors)
        if self.count > len(self.errors):
            first = "; ".join(self.errors[:_REMOVAL_ERRORS_KEPT])
            last = "; ".join(self.errors[_REMOVAL_ERRORS_KEPT:])
            shown = f"{first}; ...; {last}"
        return f"payload removal failed {self.count} times: {shown}"


def _removal_failed(owner: dict[str, object], error: str) -> dict[str, object]:
    """The retained, indexed owner after one more failed removal attempt."""
    attempts = _RemovalAttempts.of(owner)
    error = error[:_REMOVAL_ERROR_CHARS]
    errors = [*attempts.errors, error]
    if len(errors) > 2 * _REMOVAL_ERRORS_KEPT:
        errors = errors[:_REMOVAL_ERRORS_KEPT] + errors[-_REMOVAL_ERRORS_KEPT:]
    return {
        **owner,
        "state": "retained",
        "removal_attempts": attempts.count + 1,
        "removal_errors": errors,
        "error": f"payload removal failed {attempts.count + 1} time(s): {error}",
    }


def _recover_transition_locked(
    generation: Path, owner: dict[str, object]
) -> dict[str, object]:
    if owner["state"] in {"retiring", "reclaiming"}:
        terminal = _terminal(generation, owner)
        target = _target(generation, owner)
        if not os.path.lexists(target):
            _require_move_committed(owner, terminal)
        intact = target.exists() and _same_identity(
            _identity(target), owner["target_identity"]
        )
        if owner["state"] == "reclaiming" and not target.exists():
            owner = {**owner, "state": "reclaimed", "error": None}
        elif owner["state"] == "retiring" and intact:
            owner = {**owner, "state": "retained"}
        elif (
            owner["state"] == "reclaiming"
            and intact
            and _RemovalAttempts.of(owner).count
        ):
            # A retry of a removal that already failed is the same retained,
            # indexed payload; its interruption is one more failed attempt.
            owner = _removal_failed(owner, "removal interrupted while reclaiming")
        else:
            owner = {
                **owner,
                "state": "blocked",
                "error": "interrupted scratch transition; payload preserved without retry",
            }
        write_exact(generation / "owner.json", owner, durability=_RECORDS)
    return owner


def _block_uncommitted_retirement_locked(
    generation: Path, owner: dict[str, object], indexed_digest: object
) -> dict[str, object]:
    """Resolve a terminal receipt that its leased owner never adopted.

    Retirement writes the terminal receipt and then the index before the
    owner records the terminal digest, so an interruption between them leaves
    a leased (or indeterminate) owner beside a terminal it never adopted:
    the pending sweep finds it through the index, adoption through the
    receipt itself. Verify that terminal against the retiring owner the
    finisher would have committed, then record the transition as blocked
    with the payload preserved and retire any index: the interruption is
    reported once instead of failing every later guarded command on the host.
    """
    committed = {
        key: value for key, value in owner.items() if key not in {"error", "closure"}
    }
    committed.update(
        target=str(resolve_owned_path(generation / "payload")),
        state="retiring",
        terminal_digest=indexed_digest,
    )
    _terminal(generation, committed)
    blocked = {
        **committed,
        "state": "blocked",
        "error": "interrupted before the terminal owner commit; payload preserved without retry",
    }
    write_exact(generation / "owner.json", blocked, durability=_RECORDS)
    _drop_index(generation)
    return blocked


def _legacy_archive_paths(
    generation: Path, owner: Mapping[str, object]
) -> tuple[Path, ...]:
    """Locate only the old producer's indexed archive, without reading its manifest.

    The bounded source index carries coordinates; the external per-file manifest
    can exceed 16 MiB. Neither hashing nor copying regenerable bytes is needed.
    Keep malformed/foreign coordinates as a loud retention error.
    """
    source_index = generation / "storage-index.json"
    if not os.path.lexists(source_index):
        if "evidence_index" in owner:
            raise ValueError("failed scratch archive lacks its source index")
        return ()
    record = _read_receipt(source_index, label="legacy scratch archive index")
    if (
        not isinstance(record, dict)
        or record.get("schema") != "molt.evidence-index.v1"
        or record.get("class") != "scratch-evidence"
        or not _same_owned_path(record.get("source"), str(generation))
        or not isinstance(record.get("archive"), str)
        or not isinstance(owner.get("evidence_root"), str)
    ):
        raise ValueError("invalid legacy scratch archive coordinates")
    archive = Path(record["archive"])
    root = Path(str(owner["evidence_root"]))
    if (
        not archive.is_absolute()
        or not root.is_absolute()
        or resolve_owned_path(archive.parent) != resolve_owned_path(root)
        or not re.fullmatch(
            hashlib.sha256(os.fsencode(generation)).hexdigest()[:16]
            + r"-[0-9a-f]{32}\.tar\.gz",
            archive.name,
        )
        or root == generation
        or generation in root.parents
    ):
        raise ValueError("legacy scratch archive escaped its evidence root")
    index = archive.with_suffix(".index.json")
    if "evidence_index" in owner and not _same_owned_path(
        owner["evidence_index"], str(index)
    ):
        raise ValueError("legacy scratch archive indices disagree")
    paths = (archive, index)
    for path in paths:
        if os.path.lexists(path) and (
            not stat.S_ISREG(path.lstat().st_mode) or is_link_like(path)
        ):
            raise ValueError("legacy scratch archive must be a direct regular file")
    return paths


def _has_legacy_archive(generation: Path, owner: Mapping[str, object]) -> bool:
    """The removed archive producer left coordinates that explicit cleanup owns."""
    return (
        os.path.lexists(generation / "storage-index.json") or "evidence_index" in owner
    )


def _is_legacy_archive_block(owner: Mapping[str, object]) -> bool:
    reason = owner.get("error")
    return (
        owner.get("state") == "blocked"
        and isinstance(reason, str)
        and (
            reason == _LEGACY_ARCHIVE_AWAITED
            or reason.startswith(_LEGACY_ARCHIVE_UNAVAILABLE)
        )
    )


def _legacy_blocked_failure(
    generation: Path, owner: Mapping[str, object]
) -> dict[str, object] | None:
    """Read an old archive-protocol block as the failure it records, or None.

    The removed producer blocked a failed run's scratch while it archived it,
    and left it blocked when the archive was interrupted or unavailable; a
    sweep then dropped its pending index. An old adopter left a newer lease
    the same way. Explicit cleanup accepts exactly those two reasons, and
    only after the terminal receipt, payload identity and allocation receipt
    verify. The payload is then a retained failure; an absent-source receipt
    never had one and is reclaimed. Every other block stays blocked.
    """
    if not _is_legacy_archive_block(owner):
        return None
    terminal = _terminal(generation, owner)
    if terminal.success:
        raise ValueError("legacy archive block records a successful run")
    target = _target(generation, owner)
    accepted = {key: value for key, value in owner.items() if key != "error"}
    if terminal.source_target is None and not os.path.lexists(target):
        return {**accepted, "state": "reclaimed"}
    if not _same_identity(
        _payload_identity(target), owner["target_identity"]
    ) or not _holds_target_receipt(target, owner):
        raise ValueError("legacy archive block does not hold its own payload")
    return {**accepted, "state": "retained"}


def _require_target_receipt(target: Path, owner: Mapping[str, object]) -> None:
    """Refuse a retained payload that no longer proves its allocation.

    A freed inode can be reused by another directory; the allocation's nonce,
    carried inside the payload, tells them apart. Only this owner's own
    recorded removal attempt may have deleted the receipt, so that alone
    excuses an absent one. Anything else is residue: blocked and reported
    once, never deleted.
    """
    if _holds_target_receipt(target, owner):
        return
    if (
        not os.path.lexists(target / _TARGET_RECEIPT)
        and _RemovalAttempts.of(owner).count
    ):
        return
    raise _CrashResidue("scratch payload lacks its allocation receipt")


def _reclaim_locked(
    generation: Path, owner: dict[str, object], *, verify_only: bool = False
) -> dict[str, object]:
    """Delete one retained payload; the caller removes a reclaimed generation.

    The pending index stays until ``_remove_reclaimed_generation`` commits, so
    a removal that cannot run now is found again by the next sweep. A
    deletion that reports failure is not an interrupted transition: the
    payload stays retained, indexed and identity-bound, the owner records
    the attempt's error, and a later sweep retries it (``_REMOVAL_ATTEMPTS``).
    A pytest tree mutates only generations inside its own lease, so a test
    double's refusal can never be recorded on a real root.
    """
    if not verify_only:
        require_storage_custody(
            (generation,), "guard scratch reclamation", deleting=True
        )
    if not verify_only and _has_legacy_archive(generation, owner):
        raise ValueError(
            "legacy scratch archive requires explicit dry-run/apply cleanup"
        )
    if owner["state"] == "reclaimed":
        terminal = _terminal(generation, owner)
        if os.path.lexists(_target(generation, owner)):
            # The owner's reclaimed record outlived the deletion it follows.
            raise _CrashResidue("reclaimed scratch payload survives its deletion")
        _require_move_committed(owner, terminal)
        return owner
    if owner["state"] != "retained":
        raise ValueError("scratch is not terminal and reclaimable")
    terminal = _terminal(generation, owner)
    target = _target(generation, owner)
    if not _same_identity(_payload_identity(target), owner["target_identity"]):
        raise ValueError("scratch target generation changed before reclamation")
    _require_target_receipt(target, owner)
    if verify_only:
        return owner
    owner = {**owner, "state": "reclaiming"}
    write_exact(generation / "owner.json", owner, durability=_RECORDS)
    # The generation owns its payload, which may hold sealed published images.
    ok, error = delete_path(target, owning_root=generation)
    owner = (
        {**owner, "state": "reclaimed", "error": None}
        if ok
        else _removal_failed(owner, str(error))
    )
    write_exact(generation / "owner.json", owner, durability=_RECORDS)
    return owner


def _locked_resolution[T](
    generation: Path, body: Callable[[], T]
) -> tuple[T | None, str | None]:
    """Run ``body`` under the generation lock and block crash residue once.

    Returns the body's value and no report, or None and the residue report.
    A generation without its lock file has no owner that could hold one, so
    it is residue before any lock is taken.
    """
    try:
        with _locked(generation):
            try:
                return body(), None
            except _CrashResidue as residue:
                return None, _block_residue_locked(generation, residue)
    except _CrashResidue as residue:
        return None, _block_residue_locked(generation, residue)


def _payload_identity(target: Path) -> dict[str, str]:
    """Identity of a retained payload; an absent one is crash residue.

    The owner records ``retained`` only after the payload moved in, and an
    OS crash can keep that record while undoing the move.
    """
    try:
        return _identity(target)
    except FileNotFoundError as error:
        raise _CrashResidue(f"retained scratch payload is absent: {target}") from error


def _block_residue_locked(generation: Path, residue: _CrashResidue) -> str:
    """Preserve a generation whose receipts a crash left out of step.

    The caller holds the generation lock, or proved that no lock file exists,
    so no writer is active. A readable owner records ``blocked``; an
    unreadable one stays as evidence. Either way the index leaves the pending
    namespace, so the sweep reports the residue once, never on every guard
    exit, and nothing retries a deletion.
    """
    error = f"interrupted scratch receipts: {residue}; payload preserved without retry"
    try:
        owner = _owner(generation)
    except _CrashResidue:
        owner = None
    if owner is not None and owner["state"] != "blocked":
        write_exact(
            generation / "owner.json",
            {**owner, "state": "blocked", "error": error},
            durability=_RECORDS,
        )
    _drop_index(generation)
    return f"{generation}: {error}"


def _remove_reclaimed_generation(generation: Path) -> str | None:
    """Remove the receipts of one reclaimed generation; return a deferral.

    Call without the generation lock, after the locked authority verified
    ``reclaimed``. That state is final, so no transition can race this one.
    The atomic move into ``removing/`` ends the generation for every reader:
    a contender that locked it just before finds it absent, which means
    removed. Windows cannot move a directory while a contender holds its lock
    file open. The pending index then stays, and the next sweep removes it.
    The tombstone goes before the index: an index that outlives its
    generation is resolved by the next sweep, so a shared pending namespace
    that refuses the drop strands no receipts. Raises OSError or ValueError
    only for whole-root namespace failures; callers report them.
    """
    removing = resolve_owned_path(generation.parent / _REMOVING_DIRNAME)
    removing.mkdir(exist_ok=True)
    tombstone = removing / generation.name
    try:
        # No durability barrier: a crash that rolls the move back leaves a
        # reclaimed generation with its index, which the next sweep removes.
        namespace_move_exclusive(resolve_owned_path(generation), tombstone)
    except (OSError, ValueError) as error:
        if os.path.lexists(generation):
            return f"{generation}: reclaimed receipt removal deferred: {error}"
        # Another remover committed this final transition and owns the
        # tombstone; it also drops the index.
        return None
    ok, error = delete_path(tombstone)
    if not ok:
        raise OSError(f"reclaimed scratch receipts remain at {tombstone}: {error}")
    _drop_index(generation)
    return None


def _retire_locked(
    generation: Path,
    owner: dict[str, object],
    target: Path,
    *,
    success: bool,
    closure: Mapping[str, object],
    finished_ns: int,
) -> tuple[dict[str, object], str | None]:
    """Move a closed run's payload into its generation and index the work.

    Returns the owner and the shared pending namespace's refusal of this
    index, if any. Without an index no sweep finds the payload once the lock
    is released, so the owner's finish reclaims it at once (it is
    regenerable) and reports the outcome as a whole-root diagnostic, never
    as this run's custody failure. A dead guard's marker stays active until
    resolution republishes the index, so adoption keeps its payload.
    """
    destination = resolve_owned_path(generation / "payload")
    terminal = {
        "schema": SCHEMA,
        "token": owner["token"],
        "generation": str(generation),
        "target_identity": owner["target_identity"],
        "target": str(destination),
        "source_target": str(target),
        "closed": True,
        "success": success,
        "closure": closure_facts(closure),
        "finished_ns": finished_ns,
        "retained_bytes": 0 if success else tree_bytes(target),
    }
    write_exact(
        generation / "terminal.json", terminal, exclusive=True, durability=_RECORDS
    )
    owner = {
        **owner,
        "target": str(destination),
        "state": "retiring",
        "terminal_digest": canonical_json_sha256(terminal),
    }
    # The pending-work index is a projection, not deletion authority.
    # Index first: interruption must not leave a retired payload undiscoverable.
    unindexed: str | None = None
    try:
        _publish_index(generation, owner["terminal_digest"])
    except (OSError, ValueError) as error:
        unindexed = str(error)
    write_exact(generation / "owner.json", owner, durability=_RECORDS)
    try:
        # Both resolved absolute paths are bound to this allocation and
        # its exact generation before any recursive move/deletion occurs.
        namespace_publish_directory_exclusive(target, destination, durability=_RECORDS)
    except OSError as error:
        owner = {**owner, "state": "blocked", "error": str(error)}
        write_exact(generation / "owner.json", owner, durability=_RECORDS)
        if unindexed is None:
            _drop_index(generation)
        return owner, unindexed
    owner = {**owner, "state": "retained"}
    write_exact(generation / "owner.json", owner, durability=_RECORDS)
    return owner, unindexed


def closure_facts(closure: Mapping[str, object]) -> dict[str, object]:
    """The closure evidence a scratch record keeps, bounded in size.

    A guard's closure lists every nested guard generation it closed, and a long
    run closes hundreds: on 2026-10-22 a 306-generation closure made a 69 KiB
    terminal that the 64 KiB receipt reader then refused on every later
    retention sweep, so every guarded command on the host failed. A record
    keeps the scalar facts and, for each collection, its length and digest;
    the guard result keeps the full evidence.
    """
    return {
        key: (
            {"count": len(value), "sha256": canonical_json_sha256(value)}
            if isinstance(value, (list, dict))
            else value
        )
        for key, value in closure.items()
    }


def _holds_target_receipt(target: Path, owner: Mapping[str, object]) -> bool:
    """The target still holds the receipt its allocation wrote.

    An owner from before receipts existed names none; its recorded file
    identity is then the only identity it has.
    """
    nonce = owner.get("target_receipt")
    if nonce is None:
        return True
    try:
        receipt = read_exact(
            resolve_owned_path(target / _TARGET_RECEIPT),
            max_bytes=_MAX_RECEIPT_BYTES,
            label="scratch target receipt",
        )
    except (OSError, ValueError):
        return False
    return receipt == {"schema": SCHEMA, "nonce": nonce}


def _adopt_locked(
    generation: Path, owner: dict[str, object], closure: Mapping[str, object]
) -> dict[str, object]:
    """Terminalize a dead guard's lease from the caller's closure proof.

    The payload takes the owner's own failure path. It records no finish
    time (``finished_ns`` 0), so retention keeps it only behind real failures.
    A payload that is already gone resolves with a receipt that says so. A
    target that is now another directory stays blocked and is reported.
    """
    terminal_path = resolve_owned_path(generation / "terminal.json")
    if os.path.lexists(terminal_path):
        # The dead finisher wrote terminal evidence that its owner never
        # committed: a crash, or a failure before its index was published.
        # Verify it as that finisher's own and preserve the payload.
        evidence = _read_receipt(terminal_path, label="scratch terminal")
        return _block_uncommitted_retirement_locked(
            generation, owner, canonical_json_sha256(evidence)
        )
    if os.path.lexists(_index_path(generation)):
        # A finisher's index names a terminal receipt that a crash dropped.
        raise _CrashResidue("pending index outlived its terminal receipt")
    target = _target(generation, owner)
    destination = resolve_owned_path(generation / "payload")
    try:
        identity = _identity(target)
    except FileNotFoundError:
        identity = None
    if identity is None and os.path.lexists(destination):
        # The payload move survived a crash that dropped every receipt
        # after the lease; the target is inside, not gone.
        raise _CrashResidue("lease target moved into its generation uncommitted")
    if identity is None:
        terminal = {
            "schema": SCHEMA,
            "token": owner["token"],
            "generation": str(generation),
            "target_identity": owner["target_identity"],
            "target": str(destination),
            "source_target": str(target),
            "source_target_absent": True,
            "closed": True,
            "success": False,
            "closure": closure_facts(closure),
            "finished_ns": 0,
            "retained_bytes": 0,
        }
        write_exact(
            generation / "terminal.json",
            terminal,
            exclusive=True,
            durability=_RECORDS,
        )
        owner = {
            **owner,
            "target": str(destination),
            "state": "reclaimed",
            "terminal_digest": canonical_json_sha256(terminal),
            "error": None,
        }
        _publish_index(generation, owner["terminal_digest"])
        write_exact(generation / "owner.json", owner, durability=_RECORDS)
        return owner
    if not _same_identity(
        identity, owner["target_identity"]
    ) or not _holds_target_receipt(target, owner):
        owner = {
            **owner,
            "state": "blocked",
            "error": "abandoned scratch target is another directory; preserved",
        }
        write_exact(generation / "owner.json", owner, durability=_RECORDS)
        return owner
    # A refused index leaves the payload retained; resolution republishes the
    # index, and the guard marker stays active until it can.
    owner, _unindexed = _retire_locked(
        generation, owner, target, success=False, closure=closure, finished_ns=0
    )
    return owner


def scratch_generation(token: str, outcome: Mapping[str, object]) -> Path | None:
    """Return the generation that one guard's scratch outcome names.

    A finished outcome names a receipt inside its generation. A live lease
    names only its target, and ``acquire_guard_scratch`` places that target
    beside the generation namespace. An outcome with neither holds no
    unresolved scratch: a reclaimed generation is already removed.
    """
    receipt = outcome.get("receipt")
    if isinstance(receipt, str):
        return resolve_owned_path(Path(receipt).parent)
    target = outcome.get("target")
    if isinstance(target, str):
        return _generation_of_target(Path(target), token)
    return None


def resolve_guard_scratch(
    generation: Path,
    *,
    guard_marker: Path,
    closure: Mapping[str, object] | None,
) -> dict[str, object]:
    """Resolve one finished guard's scratch generation through this authority.

    ``closure`` is the caller's proof that no process of the guard's run
    remains, or None without that proof. A leased or indeterminate payload
    is adopted only with a proof; a busy lock means a live owner. Retained,
    blocked and interrupted generations belong to the pending sweep, so they
    count as resolved here. ``resolved`` False keeps the guard marker active.
    """
    generation = resolve_owned_path(generation)
    if generation.parent.name != "v2":
        return {
            "generation": str(generation),
            "state": "foreign-version",
            "resolved": closure is not None,
        }
    if not os.path.lexists(generation):
        return {"generation": str(generation), "state": "absent", "resolved": True}

    def resolve_locked() -> tuple[str, bool, str | None]:
        """Return the state, whether it is resolved, and a removal deferral."""
        owner = _owner(generation)
        if not _same_owned_path(owner.get("guard_marker"), str(guard_marker)):
            raise ValueError("scratch generation belongs to another guard marker")
        if owner["state"] in {"leased", "indeterminate"}:
            if closure is None:
                return str(owner["state"]), False, None
            owner = _adopt_locked(generation, owner, closure)
        if owner["state"] == "reclaimed":
            _reclaim_locked(generation, owner, verify_only=True)
            if not _has_legacy_archive(generation, owner):
                return "reclaimed", True, None
        if owner["state"] in {
            "retiring",
            "retained",
            "reclaiming",
            "reclaimed",
        } and not (os.path.lexists(_index_path(generation))):
            # The pending sweep owns this state through its index, which a
            # crash may have dropped; the index is a projection of the owner.
            _terminal(generation, owner)
            _publish_index(generation, str(owner["terminal_digest"]))
        if owner["state"] == "reclaimed":
            # Old archive coordinates belong to explicit cleanup, never to a
            # guard's exit path: keep the receipts discoverable for it.
            return (
                "reclaimed",
                True,
                f"{generation}: legacy scratch archive awaits explicit cleanup",
            )
        return str(owner["state"]), True, None

    try:
        resolution, residue = _locked_resolution(generation, resolve_locked)
    except ScratchBusy:
        return {"generation": str(generation), "state": "busy", "resolved": False}
    except (OSError, ValueError, RuntimeError) as error:
        if not os.path.lexists(generation):
            return {"generation": str(generation), "state": "absent", "resolved": True}
        return {
            "generation": str(generation),
            "state": "error",
            "resolved": False,
            "error": str(error),
        }
    if resolution is None:
        # Crash residue blocked the generation, which keeps its payload; the
        # marker may retire.
        return {
            "generation": str(generation),
            "state": "blocked",
            "resolved": True,
            "error": residue,
        }
    state, resolved, deferral = resolution
    outcome: dict[str, object] = {
        "generation": str(generation),
        "state": state,
        "resolved": resolved,
    }
    if deferral is not None:
        outcome["deferred"] = deferral
    elif state == "reclaimed":
        try:
            outcome["deferred"] = _remove_reclaimed_generation(generation)
        except (OSError, ValueError) as error:
            outcome["error"] = str(error)
    return outcome


def inspect_guard_scratch(generation: Path) -> str:
    """Read one generation's state without its lock, for dry runs only."""
    try:
        generation = resolve_owned_path(generation)
        if generation.parent.name != "v2":
            return "foreign-version"
        if not os.path.lexists(generation):
            return "absent"
        return str(_owner(generation)["state"])
    except (OSError, ValueError) as error:
        return f"error: {error}"


def finish_guard_scratch(
    lease: GuardScratchLease,
    *,
    closed: bool,
    success: bool,
    evidence: Mapping[str, object],
    timings: ScratchFinalizationTimings,
    retention: ScratchRetention = ScratchRetention(),
) -> dict[str, object]:
    """Called only by the owning guard after its existing closure boundary."""
    generation = lease.generation
    root = generation.parent
    handle = lease.lock
    if handle is None:
        raise ValueError(
            "scratch parent has released its lease or lacks live ownership"
        )
    entered = False
    try:
        with _file_lock_owned_operation(handle, expected_lock_path=generation / "lock"):
            entered = True
            early = _finish_guard_scratch_owned(
                lease,
                closed=closed,
                success=success,
                evidence=evidence,
                timings=timings,
            )
    finally:
        if entered:
            with timings.measure(ScratchFinalizationPhase.LEASE_RELEASE):
                lease.release()
    if early is not None:
        return early
    # Shared-namespace failures below are whole-root diagnostics: this
    # run's payload already reached its terminal state under its own lock.
    diagnostics: list[tuple[str, str]] = []
    if lease.unindexed is not None:
        diagnostics.append(("errors", lease.unindexed))
    if lease.reclaimed:
        # The owner verified reclaimed under its own lock, and that state is
        # final: remove the receipts now instead of through a sweep's lock.
        try:
            with timings.measure(ScratchFinalizationPhase.RECEIPT_REMOVAL):
                deferral = _remove_reclaimed_generation(generation)
        except (OSError, ValueError) as error:
            diagnostics.append(("errors", f"{generation}: {error}"))
        else:
            if deferral is not None:
                diagnostics.append(("deferred", deferral))
    with timings.measure(ScratchFinalizationPhase.RETENTION_SWEEP):
        sweep = reclaim_terminal_scratch(root, retention=retention)
    for key, diagnostic in diagnostics:
        entries = sweep[key]
        assert isinstance(entries, list)
        entries.append(diagnostic)
    try:
        final_owner = _owner(generation)
    except (OSError, ValueError):
        if os.path.lexists(generation):
            raise
        # The generation reached reclaimed and its receipts were removed,
        # by this sweep or a concurrent one under the same final transition.
        return {
            "state": "reclaimed",
            "receipt": None,
            "error": None,
            "retention": sweep,
        }
    return {
        "state": final_owner["state"],
        "receipt": str(generation / "owner.json"),
        "error": final_owner.get("error"),
        "retention": sweep,
    }


def _finish_guard_scratch_owned(
    lease: GuardScratchLease,
    *,
    closed: bool,
    success: bool,
    evidence: Mapping[str, object],
    timings: ScratchFinalizationTimings,
) -> dict[str, object] | None:
    """Terminal publication/reclamation while the caller pins exact custody."""
    generation = lease.generation
    try:
        with timings.measure(ScratchFinalizationPhase.TERMINAL_PUBLICATION):
            owner = _owner(generation)
            if not _same_owner(owner, lease.owner):
                raise ValueError("scratch owner changed from the parent's allocation")
            target = _target(generation, owner)
            if not _same_identity(_identity(target), owner["target_identity"]):
                raise ValueError("scratch target changed before terminal publication")
            if not closed:
                owner = {
                    **owner,
                    "state": "indeterminate",
                    "closure": closure_facts(evidence),
                }
                write_exact(generation / "owner.json", owner, durability=_RECORDS)
                return {
                    "state": "indeterminate",
                    "receipt": str(generation / "owner.json"),
                }
            owner, refused = _retire_locked(
                generation,
                owner,
                target,
                success=success,
                closure=evidence,
                finished_ns=time.time_ns(),
            )
            if owner["state"] == "blocked":
                return {
                    "state": "blocked",
                    "receipt": str(generation / "owner.json"),
                    "error": owner.get("error"),
                }
        # A failed payload waits for retention only where the sweep can find it.
        if success or refused is not None:
            with timings.measure(ScratchFinalizationPhase.PAYLOAD_RECLAMATION):
                owner = _reclaim_locked(generation, owner)
            lease.reclaimed = owner["state"] == "reclaimed"
        if refused is not None:
            # The message states the reclaim's outcome. A removal that failed
            # leaves an unindexed retained payload; explicit cleanup finds it.
            lease.unindexed = (
                f"{generation}: pending index refused; payload reclaimed: {refused}"
                if lease.reclaimed
                else f"{generation}: pending index refused; payload retained "
                f"without an index until explicit cleanup: {refused}; "
                f"{owner.get('error')}"
            )
        return None
    except BaseException as error:
        # Preserve the original error even if storage failure also prevents the
        # diagnostic write. Never overwrite owner metadata changed by the child.
        try:
            write_exact(
                resolve_owned_path(generation / "finish-error.json"),
                {
                    "schema": SCHEMA,
                    "generation": str(generation),
                    "source_target": str(lease.target),
                    "closed": closed,
                    "closure": closure_facts(evidence),
                    "error_type": type(error).__name__,
                    "error": str(error),
                    "finished_ns": time.time_ns(),
                },
                exclusive=True,
                durability=_RECORDS,
            )
            if _same_owner(_owner(generation), lease.owner):
                write_exact(
                    generation / "owner.json",
                    {**lease.owner, "state": "indeterminate", "error": str(error)},
                    durability=_RECORDS,
                )
        except BaseException as receipt_error:
            error.add_note(
                f"scratch failure receipt could not be completed: {receipt_error}"
            )
        error.add_note(f"scratch preserved; evidence: {generation}")
        raise


@dataclass(frozen=True, slots=True)
class _PendingVisit:
    """What one locked visit of an indexed generation found."""

    error: str | None = None
    removal: bool = False
    # (finished_ns, retained_bytes, generation, terminal digest, success)
    candidate: tuple[int, int, Path, str, bool] | None = None


def _candidate(
    generation: Path, owner: Mapping[str, object]
) -> tuple[int, int, Path, str, bool]:
    """Order one verified terminal generation for the retention bound."""
    terminal = _terminal(generation, owner)
    return (
        terminal.finished_ns,
        terminal.retained_bytes if owner["state"] == "retained" else 0,
        generation,
        terminal.digest,
        terminal.success,
    )


def _visit_pending_locked(
    generation: Path, entry: Path, *, dry_run: bool = False, legacy: bool = False
) -> _PendingVisit:
    """Classify one indexed generation while the caller holds its lock.

    ``legacy`` is explicit cleanup: an old archive-protocol block becomes a
    candidate instead of an error (``_legacy_blocked_failure``).
    """
    owner = _owner(generation)
    # A directory snapshot is discovery, not a lease on an index. Its owner
    # may have completed reclamation since enumeration. Accept that
    # transition only from the locked, verified terminal authority; a
    # missing retained owner's index is still an error.
    if owner["state"] == "reclaimed":
        _reclaim_locked(generation, owner, verify_only=True)
        return _PendingVisit(candidate=_candidate(generation, owner))
    if owner["state"] == "blocked":
        accepted = _legacy_blocked_failure(generation, owner) if legacy else None
        if accepted is not None:
            return _PendingVisit(candidate=_candidate(generation, accepted))
        if not dry_run:
            _drop_index(generation)
        return _PendingVisit(error=f"{generation}: {owner.get('error')}")
    index = _read_receipt(entry, label="scratch pending index", absent_is_residue=False)
    if (
        isinstance(index, dict)
        and index.get("schema") == SCHEMA
        and "terminal_digest" not in owner
        and owner["state"] in {"leased", "indeterminate"}
    ):
        if dry_run:
            return _PendingVisit(error=f"{generation}: uncommitted terminal owner")
        owner = _block_uncommitted_retirement_locked(
            generation, owner, index.get("terminal_digest")
        )
        return _PendingVisit(error=f"{generation}: {owner.get('error')}")
    if (
        not isinstance(index, dict)
        or index.get("schema") != SCHEMA
        or index.get("terminal_digest") != owner.get("terminal_digest")
    ):
        raise ValueError("scratch pending index differs from terminal owner")
    if owner["state"] in {"retiring", "reclaiming"}:
        if dry_run:
            return _PendingVisit(error=f"{generation}: interrupted transition")
        # Repair only the receipt of an already-completed namespace
        # transition; never retry an interrupted payload deletion.
        owner = _recover_transition_locked(generation, owner)
        if owner["state"] == "blocked":
            _drop_index(generation)
            return _PendingVisit(error=f"{generation}: {owner.get('error')}")
        if owner["state"] == "reclaimed":
            return _PendingVisit(removal=True)
    if owner["state"] != "retained":
        return _PendingVisit()
    target = _target(generation, owner)
    if not _same_identity(_payload_identity(target), owner["target_identity"]):
        raise ValueError("retained scratch payload identity changed")
    _require_target_receipt(target, owner)
    return _PendingVisit(candidate=_candidate(generation, owner))


@dataclass(frozen=True, slots=True)
class _HeldScratch:
    """An unindexed generation that explicit cleanup keeps and reports.

    No verified terminal record grants its deletion, so it is never deleted
    here. ``payload`` is the directory that holds the generation's own
    payload identity, if one does, and ``payload_bytes`` its regular-file
    bytes.
    """

    generation: str
    state: str | None
    reason: str
    payload: str | None
    payload_bytes: int | None


def _held_payload(
    generation: Path, owner: Mapping[str, object]
) -> tuple[str | None, int | None]:
    """Find and measure the payload a held generation keeps; follow no link."""
    places: list[object] = [generation / "payload", owner.get("target")]
    try:
        terminal = _read_receipt(generation / "terminal.json", label="scratch terminal")
    except (OSError, ValueError):
        terminal = None
    if isinstance(terminal, dict):
        places.append(terminal.get("source_target"))
    for place in places:
        if not isinstance(place, (str, Path)):
            continue
        path = Path(place)
        try:
            if _same_identity(_identity(path), owner["target_identity"]):
                return str(path), tree_bytes(path)
        except (OSError, ValueError):
            continue
    return None, None


def _visit_unindexed(
    generation: Path,
) -> tuple[int, int, Path, str, bool] | _HeldScratch | None:
    """Classify one generation that has no pending index (explicit cleanup).

    A lease belongs to its guard marker and is skipped, and a busy lock is a
    live owner (``ScratchBusy``). An old archive-protocol block, and a
    retained or reclaimed payload whose index was refused, become candidates
    after the same locked verification as an indexed one; apply republishes
    their index. Every other block or interrupted transition, an unreadable
    owner and a link are held and reported with the bytes they keep,
    measured after the lock is released. Nothing here writes. A generation
    gone since the scan listed it was removed by its own reclaimed
    transition, so it is skipped.
    """
    if not os.path.lexists(generation):
        return None
    if is_link_like(generation) or not generation.is_dir():
        return _HeldScratch(
            str(generation), None, "not a direct directory; not followed", None, None
        )
    try:
        owner = _owner(generation)
    except (OSError, ValueError) as error:
        if not os.path.lexists(generation):
            return None
        return _HeldScratch(str(generation), None, str(error), None, None)
    if owner["state"] in {"leased", "indeterminate"}:
        return None
    try:
        with _locked(generation):
            owner = _owner(generation)
            if owner["state"] in {"leased", "indeterminate"}:
                return None
            accepted = (
                _legacy_blocked_failure(generation, owner)
                if owner["state"] == "blocked"
                else owner
            )
            if accepted is not None and accepted["state"] in {"retained", "reclaimed"}:
                _reclaim_locked(generation, accepted, verify_only=True)
                return _candidate(generation, accepted)
    except _CrashResidue as residue:
        # A crash took its lock or receipts; no owner can hold it. Report it.
        return _HeldScratch(
            str(generation), str(owner["state"]), str(residue), None, None
        )
    payload, payload_bytes = _held_payload(generation, owner)
    return _HeldScratch(
        str(generation),
        str(owner["state"]),
        str(owner.get("error") or f"unindexed {owner['state']} generation"),
        payload,
        payload_bytes,
    )


def reclaim_terminal_scratch(
    root: Path,
    *,
    retention: ScratchRetention = ScratchRetention(),
    dry_run: bool = False,
    resolve_legacy_archives: bool = False,
) -> dict[str, object]:
    """Bound completed failure scratch; active and blocked data stay put.

    Dry runs do not repair or remove receipts. The removed archive
    protocol's leftovers (indexed archives and the two legacy block reasons)
    and unindexed payloads are resolved only by explicit cleanup,
    ``resolve_legacy_archives``, never by work added to a guard's exit path.
    Explicit cleanup lists every other unindexed block under ``held``.

    A generation whose directory is gone was removed by its own reclaimed
    transition; its index entry is resolved, not an error. Crash residue
    blocks its generation and is reported once (module docstring). The
    namespaces every run shares (the root, ``pending`` and ``removing``)
    report their failures here, raised or not, as diagnostics.
    """
    try:
        root = resolve_owned_path(root)
        pending = resolve_owned_path(root / "pending")
        try:
            entries = sorted(pending.iterdir())
        except FileNotFoundError:
            entries = []
    except (OSError, ValueError) as error:
        # Discovery belongs to other completed runs. Its failure is a
        # diagnostic result, never failure of this child's own finalization.
        return {
            **({"would_reclaim": []} if dry_run else {}),
            "reclaimed": [],
            "retained_bytes": 0,
            "retained_count": 0,
            "protected_count": 0,
            "errors": [f"{Path(root) / 'pending'}: {error}"],
            "deferred": [],
            "held": [],
            "awaiting_cleanup": [],
        }
    candidates: list[tuple[int, int, Path, str, bool]] = []
    errors: list[str] = []
    deferred: list[str] = []
    awaiting_cleanup: list[str] = []
    removals: list[Path] = []
    protected_count = 0
    for entry in entries:
        if entry.suffix != ".json" or _TOKEN.fullmatch(entry.stem) is None:
            errors.append(f"{entry}: invalid scratch pending entry")
            continue
        generation: Path | None = None
        try:
            generation = _generation(root, entry.stem)
            visit_locked = partial(
                _visit_pending_locked,
                generation,
                entry,
                dry_run=dry_run,
                legacy=resolve_legacy_archives,
            )
            if dry_run:
                with _locked(generation):
                    visit = visit_locked()
                residue = None
            else:
                visit, residue = _locked_resolution(generation, visit_locked)
        except ScratchBusy:
            protected_count += 1
            continue
        except (OSError, ValueError, RuntimeError) as error:
            if generation is not None and not os.path.lexists(generation):
                if not dry_run:
                    try:
                        _drop_index(generation)
                    except (OSError, ValueError) as drop_error:
                        errors.append(f"{entry}: {drop_error}")
                continue
            errors.append(f"{entry}: {error}")
            continue
        if visit is None:
            assert residue is not None
            errors.append(residue)
            continue
        if visit.error is not None:
            errors.append(visit.error)
        if visit.removal:
            removals.append(generation)
        if visit.candidate is not None:
            candidates.append(visit.candidate)
    held: list[dict[str, object]] = []
    if resolve_legacy_archives:
        # Legacy blocks and refused indexes left generations no index names;
        # only a scan of the generation namespace finds them.
        indexed = {entry.stem for entry in entries}
        try:
            unindexed = sorted(
                path
                for path in root.iterdir()
                if _TOKEN.fullmatch(path.name) is not None and path.name not in indexed
            )
        except OSError as error:
            errors.append(f"{root}: {error}")
            unindexed = []
        for generation in unindexed:
            try:
                visit = _visit_unindexed(generation)
            except ScratchBusy:
                protected_count += 1
                continue
            except (OSError, ValueError, RuntimeError) as error:
                if os.path.lexists(generation):
                    errors.append(f"{generation}: {error}")
                continue
            if isinstance(visit, _HeldScratch):
                held.append(asdict(visit))
            elif visit is not None:
                candidates.append(visit)
    kept_bytes = 0
    kept_count = 0
    reclaimed: list[str] = []
    planned: list[dict[str, object]] = []
    for _, size, generation, digest, success in sorted(candidates, reverse=True):
        try:
            with _locked(generation):
                owner = _owner(generation)
                if owner.get("terminal_digest") != digest:
                    raise ValueError("scratch terminal generation changed")
                accepted = (
                    _legacy_blocked_failure(generation, owner)
                    if resolve_legacy_archives
                    else None
                )
                if accepted is not None:
                    owner = accepted
                # Verify before any write: a payload that changed since the
                # scan gets no index and keeps its old owner record.
                _reclaim_locked(generation, owner, verify_only=True)
                if resolve_legacy_archives and not dry_run:
                    # Bring an old block or an unindexed payload into the
                    # current lifecycle, index first, kept or not.
                    if not os.path.lexists(_index_path(generation)):
                        _publish_index(generation, digest)
                    if accepted is not None:
                        write_exact(
                            generation / "owner.json", owner, durability=_RECORDS
                        )
                if (
                    owner["state"] == "retained"
                    and not success
                    and retention.admits(
                        kept_count=kept_count, kept_bytes=kept_bytes, size=size
                    )
                ):
                    # The same locked verification above covers kept entries.
                    kept_count += 1
                    kept_bytes += size
                    continue
                attempts = _RemovalAttempts.of(owner)
                if attempts.count >= _REMOVAL_ATTEMPTS and not resolve_legacy_archives:
                    # Reported as an error once, by the sweep that exhausted
                    # its attempts. Every guard exit repeating it printed 14
                    # root-owned paths on each gate line (2026-12-07).
                    awaiting_cleanup.append(str(generation))
                    continue
                archive_paths = _legacy_archive_paths(generation, owner)
                if archive_paths and not resolve_legacy_archives:
                    raise ValueError(
                        "legacy scratch archive requires explicit dry-run/apply cleanup"
                    )
                if dry_run:
                    planned.append(
                        {
                            "generation": str(generation),
                            "payload_bytes": size,
                            "archives": [str(path) for path in archive_paths],
                            "archive_bytes": sum(
                                path.stat().st_size
                                for path in archive_paths
                                if path.exists()
                            ),
                        }
                    )
                    continue
                for path in archive_paths:
                    if os.path.lexists(path):
                        ok, error = delete_path(path, owning_root=path.parent)
                        if not ok:
                            raise OSError(
                                f"legacy scratch archive removal deferred: {error}"
                            )
                if archive_paths:
                    owner = {
                        key: value
                        for key, value in owner.items()
                        if key != "evidence_index"
                    }
                    write_exact(generation / "owner.json", owner, durability=_RECORDS)
                    unlink_file(generation / "storage-index.json")
                was_reclaimed = owner["state"] == "reclaimed"
                result = _reclaim_locked(generation, owner)
                if result["state"] == "reclaimed":
                    if not was_reclaimed:
                        reclaimed.append(str(generation))
                    removals.append(generation)
                elif _RemovalAttempts.of(result).count >= _REMOVAL_ATTEMPTS:
                    errors.append(
                        f"{generation}: {_RemovalAttempts.of(result).summary()}"
                    )
                else:
                    deferred.append(f"{generation}: {result.get('error')}")
        except ScratchBusy:
            protected_count += 1
        except (OSError, ValueError, RuntimeError) as error:
            if not os.path.lexists(generation):
                continue
            errors.append(f"{generation}: {error}")
    # Remove receipts only after each generation lock is released: Windows
    # cannot move a directory while this process holds a file inside it.
    for generation in removals:
        if dry_run:
            planned.append(
                {
                    "generation": str(generation),
                    "payload_bytes": 0,
                    "archives": [],
                    "archive_bytes": 0,
                }
            )
            continue
        try:
            deferral = _remove_reclaimed_generation(generation)
        except (OSError, ValueError) as error:
            errors.append(f"{generation}: {error}")
            continue
        if deferral is not None:
            deferred.append(deferral)
    return {
        **({"would_reclaim": planned} if dry_run else {}),
        "reclaimed": reclaimed,
        "retained_bytes": kept_bytes,
        "retained_count": kept_count,
        "protected_count": protected_count,
        "errors": errors,
        "deferred": deferred,
        "held": held,
        "awaiting_cleanup": awaiting_cleanup,
    }


def execution_scratch(environ: Mapping[str, str]) -> Path:
    """Select queue-admitted output scratch, or the direct guard's allocation.

    Nested guards may replace their own temporary root. Compiled fixtures must
    remain under the queue's derived-image root when one is published; its
    terminal retirement, rather than the nested guard, owns those outputs.
    """
    if environ.get(PROOF_SCRATCH_ROOT_ENV, "").strip():
        return proof_scratch_root(Path(__file__).resolve().parents[2], environ)
    return guard_scratch(environ)


def new_guarded_directory(environ: Mapping[str, str], *, prefix: str) -> Path:
    """Allocate a helper subtree owned by queue or guard terminal cleanup."""
    if re.fullmatch(r"[A-Za-z0-9_.-]{1,48}", prefix) is None:
        raise ValueError("scratch prefix must be a short basename")
    root = execution_scratch(environ)
    path = new_temporary_directory(root, prefix=prefix)
    if resolve_owned_path(path).parent != root:
        raise ValueError("scratch helper escaped its owning allocation")
    return path


def _main() -> int:
    """Explicit cleanup: the only caller that resolves legacy archive leftovers."""
    import argparse

    default = ScratchRetention()
    parser = argparse.ArgumentParser(
        description=(
            "Reclaim terminal guard scratch, including the removed archive "
            "protocol's leftovers."
        )
    )
    parser.add_argument("--root", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--dry-run", action="store_true")
    mode.add_argument("--apply", action="store_true")
    parser.add_argument("--count", type=int, default=default.count)
    parser.add_argument("--bytes", type=int, default=default.bytes)
    args = parser.parse_args()
    result = reclaim_terminal_scratch(
        args.root,
        retention=ScratchRetention(args.count, args.bytes),
        dry_run=args.dry_run,
        resolve_legacy_archives=True,
    )
    print(json.dumps(result, sort_keys=True, indent=2))
    return 1 if result["errors"] or result["deferred"] else 0


if __name__ == "__main__":
    raise SystemExit(_main())
