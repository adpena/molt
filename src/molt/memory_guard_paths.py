"""Canonical paths for packaged and repository memory-guard control-plane state."""

from __future__ import annotations

import os
from collections.abc import Mapping
from pathlib import Path

from molt.custody_layout import disk_scratch_roots_of

# The proof queue issues one external guard state root per run.
STATE_ROOT_ENV = "MOLT_MEMORY_GUARD_STATE_ROOT"
# Guard state is this control-state directory of the run's scratch.
STATE_DIRNAME = "memory_guard"
# Markers of unresolved custody. Every reader of this directory costs
# O(live custody), so a marker leaves it once its custody is resolved.
ACTIVE_DIRNAME = "active"
KEYED_ACTIVE_DIRNAME = "active-v2"
# Durable history of resolved markers, beside the active directory.
RETIRED_DIRNAME = "retired"
# One bounded current-test record per serial session or xdist worker.
PYTEST_CURRENT_TEST_FILE_MAX_BYTES = 16 * 1024


def memory_guard_state_root(
    repo_root: Path,
    environ: Mapping[str, str] | None = None,
) -> Path:
    """Return the sole control-state root for one guarded process tree.

    Resolve against the effective command environment at custody boundaries,
    never at module import: DX may project hosted-CI or queue roots after the
    guard modules have loaded. An explicit environment is complete authority;
    do not merge a reader's ambient environment into a child's custody.
    """

    source = os.environ if environ is None else environ
    state_root = source.get(STATE_ROOT_ENV, "").strip()
    if state_root:
        root = Path(state_root).expanduser()
        if not root.is_absolute():
            root = repo_root / root
        return root.resolve(strict=False)
    # Every observer (guards, disk_guard, preflights) must see the same
    # markers, so guard state is disk control state, never in the checkout.
    from molt.dx import control_state_dir

    return control_state_dir(repo_root, STATE_DIRNAME, source)


def active_guard_marker_dir(
    repo_root: Path,
    environ: Mapping[str, str] | None = None,
) -> Path:
    """Return the active-marker directory under the admitted artifact root."""

    return memory_guard_state_root(repo_root, environ) / ACTIVE_DIRNAME


def retired_guard_marker_dir(active_dir: Path) -> Path:
    """Return durable history beside one active-marker directory."""

    return active_dir.parent / RETIRED_DIRNAME


def retired_guard_marker_pid_dir(active_dir: Path, pid: str) -> Path:
    """Return the history of guards whose process id is ``pid``.

    History is keyed by pid because its only reader asks for the records of a
    captured process family: a guarded spawn lists its own pids' directories,
    never the whole history, whose size grows with every guard ever run.
    """

    if not pid.isdecimal():
        raise ValueError(f"guard pid is not decimal: {pid!r}")
    return retired_guard_marker_dir(active_dir) / pid


def active_guard_marker_dirs_of(artifact_root: Path) -> tuple[Path, ...]:
    """Return every active-marker directory of guards using ``artifact_root``.

    Reclaimers and preflights see an artifact root, not the guard's
    checkout, so they read the markers of both disk scratch roots.
    """

    return tuple(
        scratch / STATE_DIRNAME / ACTIVE_DIRNAME
        for scratch in disk_scratch_roots_of(artifact_root)
    )


def pytest_guard_summary_dir(
    repo_root: Path,
    environ: Mapping[str, str] | None = None,
) -> Path:
    """Return pytest custody beside, never inside, memory-guard state.

    Queue runs provide an external ``MOLT_MEMORY_GUARD_STATE_ROOT``.  Projecting
    pytest state from that same root prevents current-test and sentinel receipts
    from mutating the source checkout while keeping one custody authority for
    ordinary, externally rooted and proof-queue executions.
    """

    return memory_guard_state_root(repo_root, environ).parent / "pytest-memory-guard"


def harness_guard_artifact_dir(
    repo_root: Path,
    environ: Mapping[str, str] | None = None,
) -> Path:
    """Keep command profiles and harness events beside canonical guard state.

    Queue custody supplies an external state root. All default harness outputs
    must follow that root too: an incident log inside source would invalidate
    the proof whose failure it is recording.
    """

    return memory_guard_state_root(repo_root, environ).parent / "harness_memory_guard"


def pytest_custody_artifact_path(
    repo_root: Path,
    kind: str,
    suffix: str,
    *,
    environ: Mapping[str, str] | None = None,
    pid: int | None = None,
) -> Path:
    """Name one custody record under the effective pytest evidence root."""
    safe_kind = "".join(ch if ch.isalnum() else "-" for ch in kind.lower()).strip("-")
    safe_suffix = "".join(ch if ch.isalnum() else "-" for ch in suffix.lower()).strip(
        "-"
    )
    return pytest_guard_summary_dir(repo_root, environ) / (
        f"{safe_kind or 'pytest'}-{os.getpid() if pid is None else pid}_{safe_suffix}.json"
    )


def pytest_custody_path_is_canonical(
    repo_root: Path,
    path: Path,
    *,
    environ: Mapping[str, str] | None = None,
) -> bool:
    """Validate custody against the command's root, not the observer's root."""
    try:
        path.resolve(strict=False).relative_to(
            pytest_guard_summary_dir(repo_root, environ).resolve(strict=False)
        )
    except ValueError:
        return False
    return True


def canonical_pytest_current_test_file_path(
    repo_root: Path,
    raw_path: str | None,
    *,
    fallback_kind: str,
    environ: Mapping[str, str] | None = None,
    fallback_pid: int | None = None,
) -> Path:
    """Preserve admitted parent selection; otherwise allocate the caller's role."""
    if raw_path:
        path = Path(raw_path).expanduser()
        if not path.is_absolute():
            path = repo_root / path
        path = path.resolve(strict=False)
        if pytest_custody_path_is_canonical(repo_root, path, environ=environ):
            return path
    return pytest_custody_artifact_path(
        repo_root,
        fallback_kind,
        "current-test",
        environ=environ,
        pid=fallback_pid,
    )
