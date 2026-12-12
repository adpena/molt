from __future__ import annotations

import hashlib
import subprocess
from pathlib import Path
import tomllib

from molt.cli.command_runtime import _CLI_MEMORY_GUARD_PREFIX, _run_completed_command
from molt.compiler_distribution import installed_compiler
from molt.source_root import compiler_source_root


_CLI_PACKAGE_ROOT = Path(__file__).resolve().parent
_MOLT_PACKAGE_ROOT = _CLI_PACKAGE_ROOT.parent
_SRC_ROOT = _MOLT_PACKAGE_ROOT.parent
_GIT_CLEAN_PATHSPEC_SOURCE_STATE_SCHEMA_VERSION = 1
_GIT_CLEAN_SOURCE_STATUS_TIMEOUT_SEC = 5.0


def _compiler_root() -> Path:
    return compiler_source_root()


def _compiler_python_source_root(project_root: Path) -> Path:
    """Return the Python import root owned by this compiler source layout.

    The loaded compiler records its actual package parent: checkout src or
    installed site-packages. Other explicit project roots describe source
    checkouts, never an inferred or fabricated installation layout.
    """
    # Selecting a different compiler root does not relocate this loaded package.
    # Only its captured package-parent layout may reuse the captured source root.
    if project_root.resolve() == _SRC_ROOT.parent.resolve():
        return _SRC_ROOT
    return project_root / "src"


def _git_rev(root: Path) -> str | None:
    installed = installed_compiler(root)
    if installed is not None:
        return installed.source_sha
    try:
        result = _run_completed_command(
            ["git", "-C", str(root), "rev-parse", "HEAD"],
            capture_output=True,
            env=None,
            cwd=root,
            memory_guard_prefix=_CLI_MEMORY_GUARD_PREFIX,
        )
    except OSError:
        return None
    if result.returncode != 0:
        return None
    value = result.stdout.strip()
    return value or None


def _clean_pathspecs_for_root(
    root: Path,
    path_keys: tuple[str, ...],
) -> tuple[str, ...] | None:
    """Project canonical fingerprint inputs without repeating filesystem admission."""
    pathspecs: list[str] = []
    for path_key in sorted(set(path_keys)):
        path = Path(path_key)
        if not path.is_absolute() or ".." in path.parts:
            return None
        try:
            rel = path.relative_to(root)
        except ValueError:
            return None
        rel_text = rel.as_posix()
        pathspecs.append(rel_text or ".")
    return tuple(pathspecs)


def _git_clean_pathspec_state(
    root: Path,
    pathspecs: tuple[str, ...],
) -> dict[str, str | int] | None:
    if not pathspecs or installed_compiler(root) is not None:
        return None
    try:
        status = _run_completed_command(
            [
                "git",
                "-C",
                str(root),
                "status",
                "--porcelain=v2",
                "--untracked-files=all",
                "--",
                *pathspecs,
            ],
            capture_output=True,
            env=None,
            cwd=root,
            memory_guard_prefix=None,
            timeout=_GIT_CLEAN_SOURCE_STATUS_TIMEOUT_SEC,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if status.returncode != 0 or status.stdout.strip():
        return None
    try:
        listing = _run_completed_command(
            ["git", "-C", str(root), "ls-files", "-s", "-z", "--", *pathspecs],
            capture_output=True,
            env=None,
            cwd=root,
            memory_guard_prefix=None,
            timeout=_GIT_CLEAN_SOURCE_STATUS_TIMEOUT_SEC,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if listing.returncode != 0:
        return None
    tracked = listing.stdout
    if not tracked:
        return None
    pathspec_payload = "\0".join(pathspecs).encode("utf-8")
    tracked_payload = tracked.encode("utf-8", errors="surrogateescape")
    return {
        "schema_version": _GIT_CLEAN_PATHSPEC_SOURCE_STATE_SCHEMA_VERSION,
        "kind": "git-clean-pathspec",
        "pathspec_count": len(pathspecs),
        "pathspec_digest": hashlib.sha256(pathspec_payload).hexdigest(),
        "tracked_digest": hashlib.sha256(tracked_payload).hexdigest(),
        "tracked_entry_count": tracked.count("\0"),
    }


def _compiler_clean_pathspec_source_state(
    root: Path,
    path_keys: tuple[str, ...],
) -> dict[str, str | int] | None:
    pathspecs = _clean_pathspecs_for_root(root, path_keys)
    if pathspecs is None:
        return None
    # The caller's source-fingerprint transaction owns reuse. A process-wide
    # clean result would hide subsequent edits in a long-lived compiler.
    return _git_clean_pathspec_state(root, pathspecs)


def _compiler_metadata() -> tuple[str | None, str | None]:
    compiler_root = _compiler_root()
    try:
        data = tomllib.loads(
            (compiler_root / "pyproject.toml").read_text(encoding="utf-8")
        )
    except (OSError, tomllib.TOMLDecodeError):
        data = {}
    project = data.get("project")
    version = project.get("version") if isinstance(project, dict) else None
    git_rev = _git_rev(compiler_root)
    return version if isinstance(version, str) else None, git_rev
