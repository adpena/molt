#!/usr/bin/env python3
"""Managed lane admission, provisioning and retirement.

A lane/<slug> branch occupies a reusable worktree slot. Git owns the
registration and tip. The main checkout owns the coordination record.
See docs/ops/INTEGRATION.md for the lifecycle and recovery procedure.
"""

from __future__ import annotations

from collections.abc import Generator
from contextlib import ExitStack, contextmanager

import argparse
from collections.abc import Callable, Mapping
from concurrent.futures import ThreadPoolExecutor
from dataclasses import asdict, dataclass, fields
from datetime import UTC, datetime
import json
import os
import subprocess
import sys
from pathlib import Path
import re
import secrets
import shlex
import time
from types import ModuleType
from typing import TYPE_CHECKING, Any

from tools.coordination_records import CoordinationRecord

if TYPE_CHECKING:
    from tools import molt_dev

from molt import checkout_provisioning
from molt.checkout_state import is_checkout_state_lock_file
from molt.custody_layout import (
    LANE_BRANCH_PREFIX,
    LANE_SLOT_LIMIT,
    family_worktrees_root,
    WorktreeRegistration,
    lane_slot_index,
    lane_slot_path,
    parse_worktree_porcelain,
)
from molt.path_custody import host_path_is_within
from molt.portable_paths import portable_path_component
from molt.file_locks import FileLockTimeout, _acquire_file_lock, _release_file_lock
from molt.process_environment import ProcessEnvironment
from tools.driver_errors import EXIT_FAIL, EXIT_OK, EXIT_USAGE, DriverError  # noqa: E402
from tools.molt_dev_common import (
    _COMMANDS,
    _fail,
    _ok,
    _run_fast_captured_command,
    _say,
    _step,
    _warn,
)  # noqa: E402
from tools import dag_dispatch, drift_harvest, molt_dev_controller, molt_dev_retire
from tools.molt_dev_change_ids import GitPlumbing, landing_representation
from tools.git_identity import immutable_git_environment

TASK_PREFIX = "lane-"
# Lower-case, so two slugs never name one directory on a case-insensitive
# filesystem, and one Git ref component.
_SLUG = re.compile(r"[a-z0-9](?:[a-z0-9._-]{0,62}[a-z0-9])?")
_WORKTREE_ADD_TIMEOUT_S = 600.0
# One start chooses and claims a slot at a time; a claim takes seconds.
_SLOT_LOCK_WAIT_S = 120.0
# The landing runner retires a landed lane in its own process. A start's
# checks hold the slug's lock for tens of milliseconds and an operator's
# `lane retire` for seconds, so the runner waits up to this long for the lock
# instead of recording landed_retirement_failed at the first contention
# (HF-468 review v6).
LANDED_RETIREMENT_LOCK_WAIT_S = 60.0


def _driver() -> ModuleType:
    """The canonical driver; imported late because it imports this module."""
    from tools import molt_dev

    return molt_dev


def lane_slug(value: str) -> str:
    if value == "slots":
        raise DriverError("the slug 'slots' is reserved for the slot lock", EXIT_USAGE)
    if not _SLUG.fullmatch(value) or ".." in value or value.endswith(".lock"):
        raise DriverError(
            "a lane slug is 1 to 64 lower-case letters, digits, '.', '_' or '-', "
            f"starting and ending with a letter or digit: {value!r}",
            EXIT_USAGE,
        )
    try:
        portable_path_component(value)
    except ValueError as exc:
        raise DriverError(f"lane slug {value!r}: {exc}", EXIT_USAGE) from exc
    return value


def lane_branch(slug: str) -> str:
    return f"{LANE_BRANCH_PREFIX}{slug}"


def lane_task(slug: str) -> str:
    return f"{TASK_PREFIX}{slug}"


def lane_environment(environ: Mapping[str, str]) -> ProcessEnvironment:
    """The environment that provisions a new lane.

    An inherited UV selection belongs to the driver checkout. The lane
    publishes/selects its own immutable generation and records that choice
    through checkout_provisioning's existing per-worktree control projection.
    """
    return ProcessEnvironment(environ).without(
        ("UV_PROJECT_ENVIRONMENT", "VIRTUAL_ENV")
    )


def _worktrees(git: molt_dev.Git) -> list[WorktreeRegistration]:
    return parse_worktree_porcelain(
        git._run(["worktree", "list", "--porcelain"]).stdout
    )


def _lane_worktree(worktrees: list[WorktreeRegistration], branch: str) -> Path | None:
    for record in worktrees:
        if record.branch == branch:
            return record.path
    return None


def _lane_branches(git: molt_dev.Git) -> frozenset[str]:
    """The local lane branches, by one ref listing."""
    refs = git._run(["for-each-ref", "--format=%(refname:short)", "refs/heads/lane/"])
    return frozenset(refs.stdout.split())


def _ref_sha(git: molt_dev.Git, ref: str) -> str | None:
    proc = git._run(
        ["rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}"], check=False
    )
    if proc.returncode == 0:
        return proc.stdout.strip()
    if proc.returncode == 1:
        return None
    raise DriverError(f"git rev-parse {ref} failed: {proc.stderr.strip()}")


def _dirty_paths(git: molt_dev.Git, ignore_globs: tuple[str, ...]) -> list[str]:
    """Tracked changes and untracked files a removal would lose."""
    from tools.dirty_tree_policy import is_ignored

    return sorted(
        f"{xy} {path}"
        for xy, path in git.status_porcelain()
        if not is_ignored(path, ignore_globs)
    )


def _main_checkout(worktrees: list[WorktreeRegistration]) -> Path:
    if not worktrees:
        raise DriverError("git worktree list named no main worktree")
    return worktrees[0].path


def _lane_root(main: Path, requested: str | Path | None) -> Path:
    """A pool override may subdivide the durable family, never redirect it."""
    family = family_worktrees_root(main)
    selected = Path(requested).expanduser() if requested else family
    if selected is None:
        raise DriverError(
            f"the main checkout {main} is not <root>/molt-src, so it has no "
            "declared lane root (docs/agent/ORCHESTRATION.md, Canonical paths); "
            "pass --root",
            EXIT_USAGE,
        )
    root = selected.resolve()
    if family is not None and not root.is_relative_to(family):
        raise DriverError(f"lane root {root} is outside {family}", EXIT_USAGE)
    return root


def _record_path(main: Path, slug: str) -> Path:
    from tools.coordination_records import task_dir

    return task_dir(main, lane_task(slug)) / "coordination.json"


def _coordination_record(main: Path, slug: str) -> dict[str, Any] | None:
    path = _record_path(main, slug)
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return None
    except (OSError, ValueError) as exc:
        raise DriverError(f"coordination record {path} is unreadable: {exc}") from exc
    if not isinstance(payload, dict):
        raise DriverError(f"coordination record {path} is invalid")
    return payload


def _holds_starting_tip(record: Mapping[str, Any], tip: str) -> bool:
    """A live claim owns its starting commit until the lane publishes work.

    An old commit can be the start of a brand new lease. Its presence on
    main proves nothing about the lane. Missing base evidence cannot prove
    the lane advanced either.
    """
    from tools.coordination_records import ACTIVE_STATUSES

    lane = record.get("lane")
    return (
        record.get("status") in ACTIVE_STATUSES
        and isinstance(lane, dict)
        and (not lane.get("base_commit") or lane["base_commit"] == tip)
    )


def _managed_record(main: Path, slug: str) -> dict[str, Any]:
    path = _record_path(main, slug)
    record = _coordination_record(main, slug)
    if record is None:
        raise DriverError(
            f"managed lane custody unavailable at {path}. "
            f"For committed work use lane dispatch {slug} --adopt OWNER with the dispatch rows."
        )
    if record.get("task") != lane_task(slug) or not isinstance(
        record.get("lane"), dict
    ):
        raise DriverError(f"managed lane custody is invalid at {path}")
    return record


def _hand_removal(git: molt_dev.Git, branch: str) -> str:
    """The Git commands that remove ``branch`` by hand, naming the worktree
    that holds it, for a branch no active lane record manages."""
    holder = _lane_worktree(_worktrees(git), branch)
    return (
        "inspect it, then "
        + (f"`git worktree remove {holder}` and " if holder is not None else "")
        + f"`git branch -D {branch}`"
    )


# The Cache Directory Tagging Specification (https://bford.info/cachedir/):
# a directory whose CACHEDIR.TAG begins with this line holds only data its
# writer regenerates. Cargo, Ruff, pytest and mypy tag their caches.
_CACHEDIR_SIGNATURE = b"Signature: 8a477f597d28d172789f06886806bc55"
# setuptools' `egg_info.writers` entry points, its SOURCES.txt manifest and
# bdist_egg's zip-safety flags: everything `egg_info` writes for a project.
_EGG_INFO_FILES = frozenset(
    {
        "PKG-INFO",
        "SOURCES.txt",
        "dependency_links.txt",
        "eager_resources.txt",
        "entry_points.txt",
        "namespace_packages.txt",
        "not-zip-safe",
        "requires.txt",
        "top_level.txt",
        "zip-safe",
    }
)


# PEP 3147: CPython names a cache file `<module>.<tag>[.opt-N].pyc`, pytest's
# assertion rewriter `<module>.<tag>-pytest-<version>.pyc`, and importlib
# publishes each through a temporary `<file>.<id>`.
_BYTECODE_NAME = re.compile(r".+\.pyc(?:\.[0-9]+)?")


def _bytecode_file(name: str) -> bool:
    return _BYTECODE_NAME.fullmatch(name) is not None


def _only_files(directory: Path, keep: Callable[[str], bool]) -> bool:
    try:
        entries = list(os.scandir(directory))
    except OSError:
        return False
    return all(
        entry.is_file(follow_symlinks=False) and keep(entry.name) for entry in entries
    )


def _output_verdict(path: Path) -> bool | list[Path]:
    """One path's verdict, or a plain directory's entries to judge instead."""
    if path.is_symlink() or path.is_junction():
        return False
    if path.is_file():
        from molt.artifact_publication import is_publication_lock_file

        # Stable, empty lock metadata leaves only with its whole checkout
        # under retirement custody; a lock is never unlinked to clean a lane.
        return (
            (path.parent.name == "__pycache__" and _bytecode_file(path.name))
            or is_checkout_state_lock_file(path)
            or is_publication_lock_file(path)
        )
    if not path.is_dir():
        return False
    if path.name == "__pycache__":
        return _only_files(path, _bytecode_file)
    if path.suffix == ".egg-info":
        return _only_files(path, _EGG_INFO_FILES.__contains__)
    try:
        with (path / "CACHEDIR.TAG").open("rb") as tag:
            if tag.read(len(_CACHEDIR_SIGNATURE)) == _CACHEDIR_SIGNATURE:
                return True
    except OSError:
        pass
    try:
        return [Path(entry.path) for entry in os.scandir(path)]
    except OSError:
        return False


def _regenerable_output(path: Path) -> bool:
    """An ignored path that holds no signal, judged through its whole tree.

    - bytecode in a PEP 3147 ``__pycache__``, or the whole directory when it
      holds only bytecode files. The import system reads a cache file only
      beside its source, so the directory is cache, as PEP 3147 says; this
      releases the one trace of a module that was never committed and then
      deleted. A ``.pyc`` outside ``__pycache__`` imports without its source
      and stays signal;
    - a directory tagged by the Cache Directory Tagging Specification;
    - a setuptools ``*.egg-info`` that holds only the files ``egg_info``
      writes; the editable build ``uv sync`` runs writes one into the checkout;
    - an empty checkout-state or publication lock, which leaves only with
      its checkout;
    - a plain directory whose every entry is one of these, or that is empty.
      Git names an untracked directory beside each ignored path inside it,
      so such a directory is judged by what it holds, never by its name.

    An explicit stack walks the tree, so no depth raises `RecursionError`.
    """
    pending = [path]
    while pending:
        verdict = _output_verdict(pending.pop())
        if verdict is False:
            return False
        if isinstance(verdict, list):
            pending.extend(verdict)
    return True


def _lane_trees(
    repo: Path,
) -> list[
    tuple[checkout_provisioning.CheckoutInputName, checkout_provisioning.LockedTree]
]:
    """The declared inputs a lane owns in its own tree, as the lane's commands
    select them (`lane_environment`): the trees a handoff judges and `land`
    makes current. Repository-scope inputs such as the Git hooks are not."""
    trees = []
    for name in checkout_provisioning.CHECKOUT_INPUT_NAMES:
        spec = checkout_provisioning.checkout_input(
            name,
            repo,
            lane_environment(os.environ),
            guard_source_root=_COMMANDS.repo_root,
        )
        if (
            isinstance(spec, checkout_provisioning.LockedTree)
            and spec.scope == "checkout"
            and not spec.tree.is_symlink()
            and host_path_is_within(spec.tree.resolve(), repo.resolve())
            and spec.tree.resolve() != repo.resolve()
            and checkout_provisioning.declares(spec)
        ):
            trees.append((name, spec))
    return trees


def _unharvested_ignored_paths(git: molt_dev.Git) -> tuple[list[str], list[str]]:
    """Ignored content that no lock or writer regenerates is signal.

    Returns the stale declared inputs and the unharvested paths. Git ignores
    are not a source/evidence disposal policy. A declared checkout input
    belongs to the provisioning authority alone: it is reproducible only while
    current, which the authority verifies by lock stamp and sentinel without
    launching tools or reading the tree's payloads, and a stale one is held
    whatever its writer tagged. Outside the declared trees, only
    `_regenerable_output` paths are disposable; it lists their entries and
    reads one 43-byte tag per directory, never a payload.
    """
    declared = [
        (
            name,
            spec.tree.resolve(),
            checkout_provisioning.input_state(spec) == "current",
        )
        for name, spec in _lane_trees(git.repo)
    ]
    paths = [
        path
        for path in git._run(
            [
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "-z",
            ]
        ).stdout.split("\0")
        if path
    ]
    stale: list[str] = []
    unknown: list[str] = []
    from tools.proof_plan import regenerable_pinned_asset_paths

    regenerable = set(
        regenerable_pinned_asset_paths(git.repo, lane_environment(os.environ))
    )

    def signal_paths(named: Path):
        if named in regenerable:
            return
        if any(named in link.parents for link in regenerable):
            # Git collapses ignored parents. Unknown siblings remain signal.
            for child in named.iterdir():
                yield from signal_paths(child)
        else:
            yield named.relative_to(git.repo).as_posix()

    paths = list(
        dict.fromkeys(
            signal
            for path in paths
            for signal in signal_paths(git.repo / path.rstrip("/"))
        )
    )
    for path in paths:
        named = git.repo / path
        trees = [
            (name, current)
            for name, tree, current in declared
            if host_path_is_within(named.resolve(), tree)
        ]
        if trees:
            stale.extend(name for name, current in trees if not current)
            continue
        if _regenerable_output(named):
            continue
        from tools.molt_dev_storage import indexed_payload

        if indexed_payload(named):
            continue
        unknown.append(path)
    return sorted(set(stale)), unknown


def provision_lane(worktree: Path) -> tuple[checkout_provisioning.Ensured, ...]:
    """Publish/select the lane's declared inputs through their existing owners."""
    return checkout_provisioning.ensure_all(
        worktree,
        lane_environment(os.environ),
        guard_source_root=_COMMANDS.repo_root,
    )


def validate_lane_handoff(
    git: molt_dev.Git,
    branch: str,
    worktree: Path,
    tip: str,
    *,
    ignore_globs: tuple[str, ...] = (),
    provision: bool = False,
) -> tuple[checkout_provisioning.Ensured, ...]:
    """Bind cooperative queue custody to the existing managed lane record.

    With ``provision``, once the lane's custody checks pass, make the trees it
    owns current before judging its content (`land`: a merged dependency
    refresh leaves the lane's environment stale). Returns what it provisioned.
    """
    slug = lane_slug(branch.removeprefix(LANE_BRANCH_PREFIX))
    worktrees = _worktrees(git)
    main = _main_checkout(worktrees)
    record = _managed_record(main, slug)
    lane = record["lane"]
    if (
        lane.get("branch") != branch
        or lane.get("worktree") != str(worktree.resolve())
        or record.get("repo_root") != str(worktree.resolve())
        or record.get("branch") != branch
        or worktree.resolve() == main.resolve()
    ):
        raise DriverError(f"managed lane record does not bind {branch} to {worktree}")
    if _ref_sha(git, f"refs/heads/{branch}") != tip:
        raise DriverError(
            f"{branch} advanced or disappeared after enrollment; reconcile its tip"
        )
    registrations = [row for row in worktrees if row.branch == branch]
    if len(registrations) != 1:
        raise DriverError(
            f"{branch} has {len(registrations)} registrations; shared custody must be reconciled"
        )
    listed = registrations[0]
    if listed.path.resolve() != worktree.resolve():
        raise DriverError(
            f"{branch} no longer occupies its enrolled worktree {worktree}"
        )
    if listed.locked:
        raise DriverError(f"{worktree} is locked; its owner must release custody first")
    done: tuple[checkout_provisioning.Ensured, ...] = ()
    if provision:
        try:
            inputs = {name for name, _spec in _lane_trees(worktree)}
            environment = lane_environment(os.environ)
            python_input = checkout_provisioning.checkout_input(
                "uv-environment",
                worktree,
                environment,
                guard_source_root=_COMMANDS.repo_root,
            )
            if checkout_provisioning.declares(python_input):
                inputs.add("uv-environment")
            done = checkout_provisioning.ensure_all(
                worktree,
                environment,
                [
                    name
                    for name in checkout_provisioning.CHECKOUT_INPUT_NAMES
                    if name in inputs
                ],
                guard_source_root=_COMMANDS.repo_root,
            )
        except checkout_provisioning.ProvisioningError as exc:
            raise DriverError(
                f"{worktree} inputs could not be provisioned: {exc}"
            ) from exc
    source = _driver().Git(worktree)
    dirty = _dirty_paths(source, ignore_globs)
    if dirty:
        raise DriverError(
            f"{worktree} is dirty; harvest or commit first: " + ", ".join(dirty)
        )
    try:
        stale, unknown = _unharvested_ignored_paths(source)
    except (checkout_provisioning.ProvisioningError, ValueError) as exc:
        raise DriverError(
            f"{worktree} generated metadata custody is invalid: {exc}"
        ) from exc
    if stale:
        raise DriverError(
            f"{worktree} holds stale checkout inputs ({', '.join(stale)}); make "
            f"them current with: uv run python -m molt.checkout_provisioning "
            f"ensure --checkout {worktree} {' '.join(stale)}"
        )
    if unknown:
        from tools.molt_dev_storage import harvest_lane_payload

        harvested = harvest_lane_payload(
            worktree, lane_task(slug), unknown, lane_environment(os.environ)
        )
        for item in harvested:
            _ok(f"preserved lane payload {item['source']} at {item['index']}")
    return done


# --------------------------------------------------------------------------
# lane start
# --------------------------------------------------------------------------


#: A lane untouched this long is named when the work-in-progress limit refuses
#: a new one (design 56 section 2.9, item 5).
IDLE_LANE_HOURS = 48.0


def work_in_progress_refusal(repo: Path, *, now: float) -> str | None:
    """Why a new lane may not start, or None.

    A new lane may not take the live worktree count past ``drift_harvest``'s
    limit. The refusal names the idle worktrees that land or retire first;
    only a refusal pays for that classification.
    """
    live = drift_harvest.live_worktree_count(repo)
    limit = drift_harvest.MAX_LIVE_WORKTREES
    if live < limit:
        return None
    idle = [
        row
        for row in drift_harvest.classify(IDLE_LANE_HOURS, now, root=repo)
        if row.state
        in (
            drift_harvest.WorktreeState.IDLE,
            drift_harvest.WorktreeState.SIGNAL,
            drift_harvest.WorktreeState.SUPERSEDED,
        )
    ]
    lines = [
        f"{live} live worktrees: a new lane would pass the limit of {limit}. "
        "Land or retire one first."
    ]
    lines += ["  " + drift_harvest.idle_description(row, now) for row in idle]
    return "\n".join(lines)


#: A worker holds at most this many open lanes; the integrator is exempt
#: (docs/design/landing_queue.md section 4a, "Limits and creation gate").
OPEN_CHANGE_CAP = 2
INTEGRATOR_OWNER = "integrator"


def _lane_claims(main: Path, intent: Path | None = None) -> list[CoordinationRecord]:
    """Include unfinished starts in planning. Only locked admission reconciles them."""
    from tools import coordination_records

    # Read intents before records so a concurrent handoff cannot fall
    # between the two snapshots. Resolve linked and separate Git dirs.
    if intent is None:
        common = _driver()._git_common_directory(main)
        if common is None:
            raise DriverError(f"cannot resolve common Git directory at {main}")
        directory = common / "molt/lane-start"
    else:
        directory = intent.parent
    pending: list[CoordinationRecord] = []
    for path in sorted(directory.glob("*.creating")):
        slug = lane_slug(path.stem)
        task = lane_task(slug)
        try:
            header, body = path.read_text(encoding="utf-8").split("\n", 1)
            payload = json.loads(body)
            lane = payload["lane"]
            owner = payload["agent"]
            dispatch = dag_dispatch.Dispatch(**payload[dag_dispatch.RECORD_KEY])
            reason = dag_dispatch.DispatchReason(dispatch.reason)
            if not (
                (
                    reason == dag_dispatch.DispatchReason.INTEGRATOR_LEDGER
                    and dispatch.family is None
                    and dispatch.rows == []
                    or reason != dag_dispatch.DispatchReason.INTEGRATOR_LEDGER
                    and isinstance(dispatch.family, str)
                    and dispatch.family
                    and isinstance(dispatch.rows, list)
                    and dispatch.rows
                    and all(isinstance(row, str) and row for row in dispatch.rows)
                )
                and isinstance(owner, str)
                and owner.strip()
                and isinstance(lane["worktree"], str)
                and Path(lane["worktree"]).is_absolute()
                and lane["branch"] == lane_branch(slug)
                and lane["creation_id"]
                and header.split()
                == [
                    lane["creation_id"],
                    lane["base_commit"],
                    f"refs/heads/{lane['branch']}",
                ]
                and isinstance(lane["base_commit"], str)
                and payload["status"] == "blocked"
            ):
                raise ValueError("inconsistent claim")
        except FileNotFoundError:
            # A read-only plan can race completion of an observed start.
            if intent is not None:
                raise
            continue
        except (KeyError, OSError, TypeError, ValueError) as exc:
            raise DriverError(
                f"cannot read interrupted lane start {path}: {exc}"
            ) from exc
        pending.append(CoordinationRecord(task, path, payload))
    records = coordination_records.load_records(main)
    for claim in pending:
        lane = claim.payload["lane"]
        # Death between publication of the durable record and unlink is safe.
        if any(
            r.task == claim.task
            and r.payload.get("agent") == claim.payload["agent"]
            and all((r.payload.get("lane") or {}).get(k) == v for k, v in lane.items())
            for r in records
        ):
            if intent is not None:
                claim.path.unlink()
        elif claim.path == intent:
            raise DriverError(
                f"interrupted start of {lane['branch']}: reconcile {claim.path} first"
            )
        else:
            records.append(claim)
    return records


def _owned_open_lanes(records: list[CoordinationRecord], owner: str) -> list[str]:
    """Charge outstanding claims even when a branch lost its worktree or ref."""
    return [
        lane["branch"]
        for record in records
        if record.active
        and record.payload.get("agent") == owner
        and isinstance((lane := record.payload.get("lane")), dict)
        and isinstance(lane.get("branch"), str)
        and not lane.get("inherited_tip")
        and (record.payload.get(dag_dispatch.RECORD_KEY) or {}).get("reason")
        != dag_dispatch.DispatchReason.LANDING_REPAIR
    ]


def open_change_refusal(held: list[str], owner: str, *, separate: bool) -> str | None:
    """Why ``owner`` may not open another lane, or None.

    Small fixes land together in one batch (AGENTS.md), so a second lane
    needs ``--separate``; repairs are admitted separately.
    """
    if not held:
        return None
    if owner != INTEGRATOR_OWNER and len(held) >= OPEN_CHANGE_CAP:
        return (
            f"{owner} holds {len(held)} open lanes ({', '.join(held)}), the cap of "
            f"{OPEN_CHANGE_CAP}: land or retire one first"
        )
    if not separate:
        return (
            f"{owner} holds {', '.join(held)}: small fixes land together in one "
            "batch, so commit this fix there. Pass --separate only for a change "
            "that must land alone"
        )
    return None


@contextmanager
def _lane_slug_lock(repo: Path, slug: str, *, wait_s: float = 0.0) -> Generator[Path]:
    """Serialize a slug's start, dispatch and retirement.

    `lane start` holds it from its checks through provisioning and `lane
    dispatch` across re-admission and `lane retire` for its whole run, so none
    meets another command's half-made or half-removed lane (HF-468 reviews
    v4 and v5). A command refuses at once;
    the landing runner's retirement waits up to ``wait_s``.
    """
    common = _driver()._git_common_directory(repo)
    if common is None:
        raise DriverError(f"cannot resolve the Git common directory of {repo}")
    path = common / "molt" / "lane-start" / f"{slug}.lock"
    path.parent.mkdir(parents=True, exist_ok=True)
    refusal = (
        f"another `lane start {slug}`, `lane dispatch {slug}` or `lane retire {slug}` is running in "
        "this repository"
        + (f" (waited {wait_s:g} s)" if wait_s > 0 else "")
        + "; wait for it, or choose another slug"
    )
    try:
        handle = _acquire_file_lock(path, timeout_s=wait_s, timeout_message=refusal)
    except FileLockTimeout as exc:
        raise DriverError(str(exc)) from exc
    try:
        yield path.with_suffix(".creating")
    finally:
        _release_file_lock(handle)


@contextmanager
def _lane_slots_lock(repo: Path) -> Generator[None]:
    """Serialize slot allocation and dispatch claim admission together."""
    common = _driver()._git_common_directory(repo)
    if common is None:
        raise DriverError(f"cannot resolve the Git common directory of {repo}")
    path = common / "molt" / "lane-start" / "slots.lock"
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        handle = _acquire_file_lock(
            path,
            timeout_s=_SLOT_LOCK_WAIT_S,
            timeout_message="another `lane start` or `lane dispatch` held the slot/claim table for "
            f"{_SLOT_LOCK_WAIT_S:g} s",
        )
    except FileLockTimeout as exc:
        raise DriverError(str(exc)) from exc
    try:
        yield
    finally:
        _release_file_lock(handle)


def _choose_slot(
    worktrees: list[WorktreeRegistration],
    root: Path,
    ignore_globs: tuple[str, ...],
    *,
    preferred_repo: Path,
    records: list[CoordinationRecord],
    lane_branches: frozenset[str],
) -> tuple[Path, bool]:
    """Prefer the resolved caller's admissible registered slot, then path order.

    Reuse requires a clean, detached, unlocked and non-prunable registration.
    Every registered slot keeps its number reserved even when unavailable;
    an unregistered path with a slot's name is also left untouched. Otherwise
    add the first unused slot name.

    A published record claims its slot only while its lane branch exists. A
    start publishes the record after the branch, so a published record without
    its branch is a lane that ended outside `lane retire` (HF-1104). It holds
    no work and no slot. An unfinished start keeps its slot without a branch.
    """
    from tools.linux_vm import LocalHost, _lsof_processes, _under

    claimed = {
        Path(location).resolve()
        for record in records
        if record.active
        and (
            record.path.suffix == ".creating"
            or (record.payload.get("lane") or {}).get("branch") in lane_branches
        )
        for location in (
            record.payload.get("repo_root"),
            (record.payload.get("lane") or {}).get("worktree"),
        )
        if location
    }
    cwds: list[str] | None = None
    taken: set[int] = set()
    skipped: list[str] = []
    for row in sorted(
        worktrees,
        key=lambda row: (
            row.path.resolve() != preferred_repo,
            str(row.path),
        ),
    ):
        path = row.path
        index = lane_slot_index(path, root)
        if index is None:
            continue
        taken.add(index)
        if row.locked or row.prunable:
            reason = "locked" if row.locked else "prunable"
            skipped.append(f"{path} ({reason} registration)")
            continue
        if not row.detached:
            continue
        if path.resolve() in claimed:
            skipped.append(f"{path} (active coordination record)")
            continue
        if cwds is None:
            try:
                snapshot = LocalHost(os.environ).run(
                    ["lsof", "-nP", "-d", "cwd", "-Fpfn"], timeout=5
                )
                cwds = (
                    [
                        file.name
                        for process in _lsof_processes(snapshot.stdout)
                        for file in process.files
                        if file.name
                    ]
                    if snapshot.returncode == 0
                    else []
                )
            except (OSError, RuntimeError, ValueError, subprocess.SubprocessError):
                cwds = []
        roots = [str(path.resolve())]
        if not cwds or any(_under(cwd, roots) for cwd in cwds):
            skipped.append(f"{path} (busy or unverified cwd)")
            continue
        dirty = _dirty_paths(_driver().Git(path), ignore_globs)
        if dirty:
            skipped.append(f"{path} ({', '.join(dirty[:3])})")
            continue
        return path, True
    for index in range(1, LANE_SLOT_LIMIT + 1):
        path = lane_slot_path(root, index)
        if (
            index not in taken
            and path.resolve() not in claimed
            and not (path.exists() or path.is_symlink())
        ):
            return path, False
    raise DriverError(
        f"all {LANE_SLOT_LIMIT} lane slots under {root} hold lanes"
        + (f"; unavailable slots: {'; '.join(skipped)}" if skipped else "")
        + ". Retire a landed lane first."
    )


def _undo_lane_start(
    git: molt_dev.Git,
    repo: Path,
    worktree: Path,
    branch: str,
    base: str,
    env: Mapping[str, str],
    *,
    reused: bool = False,
) -> str:
    """Undo what a lane start that stopped before its record created.

    A lane without its record is one `lane retire` refuses. Nothing here
    forces: the worktree goes only while Git finds it clean, and the branch
    only once no worktree holds it and only while it still points at
    ``base``. It stops at the first refusal and says what it kept and how to
    finish by hand.
    """

    def git_in_repo(*argv: str):
        return _run_fast_captured_command(
            ["git", "-C", str(repo), *argv],
            env=ProcessEnvironment(env),
            timeout=_WORKTREE_ADD_TIMEOUT_S,
        )

    resolved = worktree.resolve()
    registered = any(record.path.resolve() == resolved for record in _worktrees(git))
    removed: list[str] = []
    kept: list[str] = []
    if reused:
        # A reused slot stays: it detaches at the base again (its tree is clean
        # unless this start failed mid-switch), and the branch goes below.
        proc = _run_fast_captured_command(
            ["git", "-C", str(worktree), "switch", "--quiet", "--detach", base],
            env=ProcessEnvironment(env),
            timeout=_WORKTREE_ADD_TIMEOUT_S,
        )
        if proc.returncode != 0:
            return (
                f"kept {worktree} on {branch}: git switch --detach refused "
                f"({proc.stderr.strip()}); inspect the slot, then "
                f"`git -C {worktree} switch --detach {base[:12]}` and "
                f"`git branch -D {branch}`"
            )
    elif registered:
        proc = git_in_repo("worktree", "remove", str(worktree))
        if proc.returncode != 0:
            return (
                f"kept {worktree} and {branch}: git worktree remove refused "
                f"({proc.stderr.strip()}); inspect the worktree, then "
                f"`git worktree remove --force {worktree}` and "
                f"`git branch -D {branch}`"
            )
        removed.append(str(worktree))
    elif worktree.exists():
        # Not registered, so `git worktree add` did not make it; this start's
        # checks refused an existing path, so another process made it.
        kept.append(
            f"{worktree}: it is no registered worktree, so this start did not make it"
        )
    holder = _lane_worktree(_worktrees(git), branch)
    if holder is not None:
        kept.append(f"{branch}: {holder} holds it")
    elif _ref_sha(git, f"refs/heads/{branch}") is not None:
        proc = git_in_repo("update-ref", "-d", f"refs/heads/{branch}", base)
        if proc.returncode != 0:
            kept.append(
                f"{branch}: it no longer points at {base[:12]} "
                f"({proc.stderr.strip()}); keep what it holds "
                f"(`git log {base[:12]}..{branch}`), then `git branch -D {branch}`"
            )
        else:
            removed.append(branch)
    done = f"removed {' and '.join(removed)}" if removed else "removed nothing"
    return done + "".join(f"; kept {item}" for item in kept)


def _add_dispatch_arguments(parser: argparse.ArgumentParser) -> None:
    parser.add_argument(
        "--rows",
        help="comma-separated open finding rows this lane fixes (one family)",
    )
    parser.add_argument(
        "--dispatch-reason",
        default=dag_dispatch.DispatchReason.DAG_READY.value,
        choices=[reason.value for reason in dag_dispatch.DispatchReason],
        help="why the lane runs; any value but dag_ready needs --reason",
    )
    parser.add_argument("--reason", help="text for a non-default dispatch reason")


def _admit_dispatch(
    git: molt_dev.Git,
    records: list[CoordinationRecord],
    base: str,
    args: argparse.Namespace,
    *,
    task: str = "",
) -> dag_dispatch.Dispatch:
    """Place the lane in the ledger's work order at ``base``, or refuse.

    ``task`` names the lane's own record when it already exists, so its earlier
    claim does not count against itself.
    """
    from tools import finding_status

    ledger = git._run(["show", f"{base}:{finding_status.LEDGER_PATH}"]).stdout
    rows = tuple(
        dict.fromkeys(
            row.strip() for row in (args.rows or "").split(",") if row.strip()
        )
    )
    records = [record for record in records if record.task != task]
    requested = set(rows)
    for record in records:
        if (
            requested
            and record.active
            and (
                overlap := requested.intersection(
                    (record.payload.get(dag_dispatch.RECORD_KEY) or {}).get("rows")
                    or ()
                )
            )
        ):
            _warn(
                f"{', '.join(sorted(overlap))} also claimed by {record.task} ({record.payload.get('agent')}); reuse its work or coordinate disjoint changes"
            )
    try:
        dispatch = dag_dispatch.plan_dispatch(
            finding_status.project(ledger),
            records,
            rows,
            reason=dag_dispatch.DispatchReason(args.dispatch_reason),
            text=args.reason or "",
        )
    except dag_dispatch.DispatchRefused as exc:
        raise DriverError(f"lane start refused by the work order: {exc}") from exc
    where = (
        f"family {dispatch.family}, waits {dispatch.waits}"
        if dispatch.family is not None
        else "the ledger itself"
    )
    _step(f"dispatch: {where}; reason {dispatch.reason.value}")
    return dispatch


def _dispatch_argv(dispatch: dag_dispatch.Dispatch) -> str:
    """The `lane start` arguments that reproduce ``dispatch``."""
    words = []
    if dispatch.rows:
        words.append(f"--rows {','.join(dispatch.rows)}")
    if dispatch.reason is not dag_dispatch.DispatchReason.DAG_READY:
        words.append(f"--dispatch-reason {dispatch.reason.value}")
        words.append(f"--reason {shlex.quote(dispatch.text)}")
    return " ".join(words)


def _record_lane(
    main: Path,
    worktree: Path,
    slug: str,
    owner: str,
    base_ref: str,
    base: str,
    controller: str,
    dispatch: dag_dispatch.Dispatch,
    *,
    inherited_tip: str | None = None,
    creation_id: str | None = None,
) -> dict[str, Any]:
    from tools import agent_coordination

    branch = lane_branch(slug)
    lane = {
        "kind": "lane",
        "slug": slug,
        "branch": branch,
        "base_ref": base_ref,
        "base_commit": base,
        "worktree": str(worktree),
        "slot": lane_slot_index(worktree, worktree.parent) is not None,
        "controller": controller,
    }
    if creation_id is not None:
        lane["creation_id"] = creation_id
    if inherited_tip is not None:
        lane["inherited_tip"] = inherited_tip
    return agent_coordination.create_task(
        registry_root=main,
        source_root=worktree,
        task=lane_task(slug),
        lane=branch,
        agent=owner,
        extra={"lane": lane, dag_dispatch.RECORD_KEY: dispatch.record()},
    )


def _adoption_holder(
    git: molt_dev.Git, main: Path, branch: str
) -> WorktreeRegistration:
    holders = [row for row in _worktrees(git) if row.branch == branch]
    if len(holders) != 1 or holders[0].locked or holders[0].prunable:
        raise DriverError(f"{branch} needs one unlocked registered worktree")
    _lane_root(main, holders[0].path.resolve().parent)
    return holders[0]


def _adopt_lane(
    git: molt_dev.Git,
    main: Path,
    slug: str,
    owner: str,
    upstream: str,
    dispatch: dag_dispatch.Dispatch,
    holder: WorktreeRegistration,
) -> None:
    """Claim existing commits under the same slug and slot locks as start."""
    branch = lane_branch(slug)
    worktree = holder.path.resolve()
    if not owner.strip() or worktree == main or not worktree.is_dir():
        raise DriverError("adoption needs an owner and a separate live checkout")
    checkout = _driver().Git(worktree)
    tip = checkout.rev_parse("HEAD")
    if _dirty_paths(checkout, tuple(_driver().DEFAULT_IGNORE_GLOBS)):
        raise DriverError(f"commit the edits in {worktree} before adoption")
    if git.is_ancestor(tip, upstream):
        raise DriverError(f"{branch} has no commits outside {upstream}")
    base = git._run(["merge-base", upstream, tip]).stdout.strip()
    if _record_path(main, slug).exists():
        record = _managed_record(main, slug)
        if record["lane"].get("branch") != branch or record.get("branch") != branch:
            raise DriverError(f"conflicting custody for {branch}")
        if record["lane"].get("worktree") == str(worktree):
            raise DriverError(f"{branch} already has custody at {worktree}")
        if not git.is_ancestor(record["commit"], tip):
            raise DriverError(f"{branch} does not contain its recorded checkout commit")
    if holder.head != tip or holder != _adoption_holder(git, main, branch):
        raise DriverError(f"{branch} moved during adoption")
    _record_lane(
        main,
        worktree,
        slug,
        owner,
        upstream,
        base,
        "candidate",
        dispatch,
        inherited_tip=tip,
    )
    _ok(f"adopted {branch} at {tip} in {worktree}")


def cmd_lane_dispatch(args: argparse.Namespace) -> int:
    """Record an existing lane's place in the work order (re-admission)."""
    from tools import agent_coordination, coordination_records

    driver = _driver()
    repo = Path(args.repo).resolve()
    git = driver.Git(repo)
    main = _main_checkout(_worktrees(git))
    if args.plan:
        from tools import finding_status

        ledger = finding_status.read_ledger(repo)
        try:
            plan = dag_dispatch.row_plan(ledger, _lane_claims(main))
        except dag_dispatch.DispatchRefused as exc:
            raise DriverError(str(exc)) from exc
        if args.json:
            print(json.dumps({"rows": [asdict(row) for row in plan]}, indent=2))
        else:
            print(dag_dispatch.render_plan(plan))
        return EXIT_OK
    if args.slug is None:
        raise DriverError("lane dispatch needs a slug or --plan")
    slug = lane_slug(args.slug)
    # Start and re-admission share one claim boundary: two readers cannot both
    # observe spare capacity and then publish conflicting family claims.
    with _lane_slug_lock(repo, slug) as intent, _lane_slots_lock(repo):
        status = (_coordination_record(main, slug) or {}).get("status")
        adopt = getattr(args, "adopt", None)
        holder = (
            _adoption_holder(git, main, lane_branch(slug))
            if adopt is not None
            else None
        )
        if (
            adopt is not None
            and args.dispatch_reason != dag_dispatch.DispatchReason.LANDING_REPAIR
        ):
            refusal = work_in_progress_refusal(repo, now=time.time())
            if refusal is not None:
                raise DriverError(refusal)
        if status not in coordination_records.ACTIVE_STATUSES and (
            adopt is None or _record_path(main, slug).exists()
        ):
            raise DriverError(
                f"{_record_path(main, slug)} is not an active lane record"
            )
        upstream = f"{args.remote}/{args.branch}"
        if not args.no_fetch:
            git.fetch(args.remote, args.branch)
        dispatch = _admit_dispatch(
            git, _lane_claims(main, intent), upstream, args, task=lane_task(slug)
        )
        if adopt is not None and holder is not None:
            _adopt_lane(git, main, slug, adopt, upstream, dispatch, holder)
            return EXIT_OK
        assert status is not None
        agent_coordination.update_task(
            main,
            lane_task(slug),
            status=status,
            fields={dag_dispatch.RECORD_KEY: dispatch.record()},
            note=f"dispatch {dispatch.reason.value} family={dispatch.family}",
        )
    _ok(f"recorded the dispatch of {lane_task(slug)}")
    return EXIT_OK


def _last_green_status(git: molt_dev.Git, upstream: str) -> str:
    """How far the upstream head is past the postsubmit's last green commit."""
    from tools.molt_dev_queue import LAST_GREEN_REF, last_green

    green = last_green(git)
    if green is None:
        return f"{LAST_GREEN_REF} is absent: no postsubmit has qualified main"
    ahead = int(git._run(["rev-list", "--count", f"{green}..{upstream}"]).stdout)
    if ahead == 0:
        return f"{LAST_GREEN_REF} is {upstream}"
    return f"{upstream} is {ahead} commit(s) past {LAST_GREEN_REF} ({green})"


def cmd_lane_start(args: argparse.Namespace) -> int:
    from tools import agent_coordination, coordination_records

    driver = _driver()
    # A pinned claim must name the controller this process runs from; the
    # record keeps which driver started the lane.
    controller = molt_dev_controller.integration_controller(args)
    owner = (args.owner or os.environ.get("MOLT_AGENT_ID", "")).strip()
    refusals: list[str] = []
    if not owner:
        refusals.append(
            "lane start needs --owner (or MOLT_AGENT_ID): every lane has an owner "
            f"and a worker normally holds at most {OPEN_CHANGE_CAP}"
        )
    slug = lane_slug(args.slug)
    branch = lane_branch(slug)
    repo = Path(args.repo).resolve()
    # The daily checkout-state GC and cache retention enforce the capacity
    # floor (HF-942); a lane start only reports a volume below it (one statfs).
    from molt.disk_capacity import below_free_space_floor
    from molt.storage_settings import HOST_STORAGE
    from molt.dx import artifact_root

    artifact = artifact_root(repo, os.environ)
    if below_free_space_floor(artifact):
        print(
            f"lane start: {artifact} holds less than {HOST_STORAGE.standing_free_fraction:.0%} free; "
            "the daily retention reclaims idle entries, or run "
            "`molt_dev.py storage trim --apply`",
            file=sys.stderr,
        )
    git = driver.Git(repo)
    main = _main_checkout(_worktrees(git))
    root = _lane_root(main, args.root)
    ignore_globs = tuple(driver.DEFAULT_IGNORE_GLOBS)
    # The slug's lock, from the checks through provisioning: a second start or
    # a retirement of the slug refuses, so no start's undo meets another
    # start's worktree or branch, and no retirement removes a lane that is
    # still provisioning (reviews v4 and v5).
    with _lane_slug_lock(repo, slug) as intent, _lane_slots_lock(repo):
        previous = _coordination_record(main, slug)
        status = (previous or {}).get("status")
        if _ref_sha(git, f"refs/heads/{branch}") is not None:
            if status in coordination_records.ACTIVE_STATUSES:
                refusals.append(
                    f"{branch} already exists; retire it (lane retire {slug}) or "
                    "choose another slug"
                )
            else:
                found = (
                    "no lane record (a start that stopped, or a branch made by "
                    "hand), so `lane retire` cannot take it"
                    if status is None
                    else f"a closed lane record ({_record_path(main, slug)}: "
                    f"{status or 'no status'})"
                )
                refusals.append(
                    f"{branch} exists with {found}; {_hand_removal(git, branch)}, or "
                    "choose another slug"
                )
        elif status in coordination_records.ACTIVE_STATUSES:
            refusals.append(
                f"{_record_path(main, slug)} is an active record without its branch; "
                "close it before reusing the slug"
            )
        if owner and args.dispatch_reason != dag_dispatch.DispatchReason.LANDING_REPAIR:
            refusal = work_in_progress_refusal(repo, now=time.time())
            if refusal is not None:
                # Landed work may hold the slots; retire it before refusing.
                for line in reconcile_lanes(
                    repo, remote=args.remote, branch=args.branch, now=time.time()
                ):
                    _warn(f"reconcile: {line}")
                refusal = work_in_progress_refusal(repo, now=time.time())
            if refusal is not None:
                refusals.append(refusal)

        _step(f"fetch {args.remote}/{args.branch}")
        git.fetch(args.remote, args.branch)
        # A lane branches from the trunk head, as Rust, LLVM, Go and Chromium
        # developer branches do. Last green is the postsubmit's delta base, not
        # a branch point: fast-path landings never advance it, so basing on it
        # started lanes days behind main (HF-767). It is reported, not used.
        upstream = f"{args.remote}/{args.branch}"
        base_ref = args.base if args.base is not None else upstream
        base = git.rev_parse(f"{base_ref}^{{commit}}")
        _step(f"lane base: {base_ref} ({base}); {_last_green_status(git, upstream)}")
        records = _lane_claims(main, intent)
        try:
            if (
                owner
                and args.dispatch_reason != dag_dispatch.DispatchReason.LANDING_REPAIR
            ):
                refusal = open_change_refusal(
                    _owned_open_lanes(records, owner), owner, separate=args.separate
                )
                if refusal:
                    refusals.append(refusal)
            dispatch = _admit_dispatch(git, records, base, args)
        except DriverError as exc:
            refusals.append(str(exc))
        try:
            worktree, reused = _choose_slot(
                _worktrees(git),
                root,
                ignore_globs,
                preferred_repo=repo,
                records=records,
                lane_branches=_lane_branches(git),
            )
        except DriverError as exc:
            refusals.append(str(exc))
        if refusals:
            raise DriverError("\n".join(refusals))
        _step(
            f"create {branch} at {git.short(base)} in "
            f"{'reused ' if reused else 'new '}slot {worktree}"
        )
        root.mkdir(parents=True, exist_ok=True)
        env = immutable_git_environment(os.environ)
        env["GIT_TERMINAL_PROMPT"] = "0"
        # Write ahead of Git. Only this child gets the matching one-use token.
        # A hard stop leaves the owner, base, slot and dispatch for recovery.
        from molt.file_publication import atomic_write_bytes

        token = secrets.token_hex(16)
        payload = {
            "agent": owner,
            "lane": {
                "creation_id": token,
                "branch": branch,
                "base_commit": base,
                "worktree": str(worktree),
            },
            "status": "blocked",
            dag_dispatch.RECORD_KEY: dispatch.record(),
        }
        try:
            atomic_write_bytes(
                intent,
                f"{token} {base} refs/heads/{branch}\n{json.dumps(payload)}".encode(),
                exclusive=True,
            )
        except FileExistsError as exc:
            raise DriverError(
                f"interrupted start of {branch}: reconcile {intent} first"
            ) from exc
        try:
            argv = (
                ["git", "-C", str(worktree), "switch", "--quiet", "--no-track"]
                + ["-c", branch, base]
                if reused
                else ["git", "-C", str(repo), "worktree", "add", "--no-track"]
                + ["-b", branch, str(worktree), base]
            )
            proc = _run_fast_captured_command(
                argv,
                env=ProcessEnvironment({**env, "MOLT_LANE_CREATION": token}),
                timeout=_WORKTREE_ADD_TIMEOUT_S,
            )
            if proc.returncode != 0:
                raise DriverError(
                    f"git {'switch' if reused else 'worktree add'} failed "
                    f"(exit {proc.returncode}): {proc.stderr.strip()}"
                )
            _ok(f"{'switched' if reused else 'created'} {worktree}")
            record = _record_lane(
                main,
                worktree,
                slug,
                owner,
                base_ref,
                base,
                controller,
                dispatch,
                creation_id=token,
            )
        except BaseException as exc:
            # Publishing coordination.json commits the claim, even when a
            # later progress write fails. An unreadable or divergent record
            # is ambiguous: keep its checkout and intent for reconciliation.
            current = _coordination_record(main, slug)
            if current != previous:
                if current and (current.get("lane") or {}).get("creation_id") == token:
                    intent.unlink()
                if not isinstance(exc, Exception):
                    raise
                raise DriverError(
                    f"{branch} kept at {worktree}: coordination changed during start: {exc}. "
                    f"Inspect {_record_path(main, slug)} before recovery"
                ) from exc
            undone = _undo_lane_start(
                git, repo, worktree, branch, base, env, reused=reused
            )
            if _ref_sha(git, f"refs/heads/{branch}") is None:
                intent.unlink()
            if isinstance(exc, Exception):
                raise DriverError(f"cannot start {branch}: {exc}; {undone}") from exc
            _fail(f"interrupted; {undone}")
            raise
        intent.unlink()
        _ok(f"recorded {_record_path(main, slug)} ({record['status']})")

        _step(f"provision {worktree}")
        try:
            done = provision_lane(worktree)
        except checkout_provisioning.ProvisioningError as exc:
            _fail(str(exc))
            # A later start reuses the slot and republishes the env files; it
            # repeats this start's dispatch so the work order admits it again.
            _say(
                "    the lane exists; finish provisioning with: "
                f"molt_dev.py lane retire {slug} && "
                f"molt_dev.py lane start {slug} {_dispatch_argv(dispatch)}"
            )
            return EXIT_FAIL
        for item in done:
            action = "provisioned" if item.provisioned else "current"
            _ok(f"{item.name}: {action} ({item.seconds:.2f} s)")
        agent_coordination.refresh_task_environment(
            registry_root=main, source_root=worktree, task=lane_task(slug)
        )
        print(worktree, flush=True)
        return EXIT_OK


# --------------------------------------------------------------------------
# lane retire
# --------------------------------------------------------------------------


def _remote_lane_tip(git: molt_dev.Git, remote: str, ref: str) -> str | None:
    proc = git._run(["ls-remote", "--heads", remote, ref], check=False)
    if proc.returncode != 0:
        raise DriverError(
            f"git ls-remote {remote} {ref} failed (exit {proc.returncode}): "
            f"{proc.stderr.strip()}"
        )
    for line in proc.stdout.splitlines():
        sha, _, name = line.partition("\t")
        if name.strip() == ref:
            return sha.strip()
    return None


def content_superseded(git: GitPlumbing, tip: str, upstream: str) -> bool:
    """Upstream holds the lane's content: merging ``tip`` into ``upstream``
    yields upstream's own tree, with no conflict (``git merge-tree``)."""
    merged = git._run(["merge-tree", "--write-tree", upstream, tip], check=False)
    return merged.returncode == 0 and merged.stdout.split()[:1] == [
        git._run(["rev-parse", f"{upstream}^{{tree}}"]).stdout.strip()
    ]


def _slot_left_lane(
    worktrees: list[WorktreeRegistration], path: Path, branch: str
) -> bool:
    """Git registers the path, and not for this lane. Never remove it.

    Another lane holds it, or it is a detached slot that `lane start` reuses.
    """
    return any(row.path.resolve() == path and row.branch != branch for row in worktrees)


def _verify_retirement_absence(
    git: molt_dev.Git, branch: str, worktree: Path, remote: str
) -> None:
    """A retired lane leaves neither refs nor a registered checkout."""
    ref = f"refs/heads/{branch}"
    worktrees = _worktrees(git)
    if (
        any(row.branch == branch for row in worktrees)
        or (
            not _slot_left_lane(worktrees, worktree, branch)
            and (
                worktree.exists()
                or worktree.is_symlink()
                or any(row.path.resolve() == worktree for row in worktrees)
            )
        )
        or _ref_sha(git, ref) is not None
        or _remote_lane_tip(git, remote, ref) is not None
    ):
        raise DriverError(f"{branch} retirement still has resources; reconcile custody")


def _complete_retirement(main: Path, slug: str, receipt: dict[str, Any]) -> None:
    from tools import agent_coordination

    agent_coordination.update_task(
        main,
        lane_task(slug),
        status=receipt["disposition"],
        fields={
            "lane_retired": {
                **receipt,
                "at_utc": datetime.now(UTC).isoformat(timespec="seconds"),
            }
        },
        note=f"tip={receipt['tip']}",
    )
    _ok(f"closed {_record_path(main, slug)} ({receipt['disposition']})")


def retire_landed_lane(
    repo: Path, *, slug: str, remote: str, branch: str, tip: str, worktree: Path
) -> str | None:
    """Retire the lane a landing just published; None, or why it was kept.

    The landing is the lane's terminal event on every route: the queue runner
    and `land --fast` both call this. Binding the landed tip and the enrolled
    worktree retains any work committed after the landing.
    """
    argv = ["lane", "retire", slug, "--repo", str(repo)]
    argv += ["--remote", remote, "--branch", branch]
    args = _driver().build_parser().parse_args(argv)
    try:
        rc = cmd_lane_retire(
            args,
            expected_tip=tip,
            expected_worktree=worktree,
            lock_wait_s=LANDED_RETIREMENT_LOCK_WAIT_S,
        )
    except (DriverError, OSError) as exc:
        return str(exc)
    return None if rc == EXIT_OK else f"lane retire exited {rc}; inspect its evidence"


def retirement_successor(branch: str) -> str | None:
    """A local custody witness, independent of the remote controller branch."""
    if branch.startswith(LANE_BRANCH_PREFIX):
        return lane_slug(branch.removeprefix(LANE_BRANCH_PREFIX))
    return None


def cmd_lane_retire(
    args: argparse.Namespace,
    *,
    expected_tip: str | None = None,
    expected_worktree: Path | None = None,
    lock_wait_s: float = 0.0,
) -> int:
    # A pinned claim must name the controller this process runs from.
    molt_dev_controller.integration_controller(args)
    slugs = {lane_slug(args.slug)}
    successor = retirement_successor(args.branch)
    if successor is not None:
        if successor in slugs:
            raise DriverError("a lane cannot supersede itself")
        slugs.add(successor)
    # Keep a local witness alive until the retired ref is gone. Acquire
    # both locks in the same order even for opposing retirement requests.
    with ExitStack() as locks:
        for slug in sorted(slugs):
            locks.enter_context(
                _lane_slug_lock(Path(args.repo).resolve(), slug, wait_s=lock_wait_s)
            )
        with ExitStack() as checkout:
            return _retire_lane(
                args,
                checkout,
                expected_tip=expected_tip,
                expected_worktree=expected_worktree,
                successor=successor,
            )


def _retire_lane(
    args: argparse.Namespace,
    checkout: ExitStack,
    *,
    expected_tip: str | None,
    expected_worktree: Path | None,
    successor: str | None,
) -> int:
    """``checkout`` takes the lane checkout's landing lease before anything
    records the retirement. The removal ends it."""
    from tools import agent_coordination, coordination_records

    driver = _driver()
    slug = lane_slug(args.slug)
    branch = lane_branch(slug)
    ref = f"refs/heads/{branch}"
    repo = Path(args.repo).resolve()
    git = driver.Git(repo)
    worktrees = _worktrees(git)
    main = _main_checkout(worktrees)
    upstream = f"{args.remote}/{args.branch}"
    ignore_globs = tuple(driver.DEFAULT_IGNORE_GLOBS) + tuple(args.ignore or ())

    tip = _ref_sha(git, ref)
    if tip is not None and not _record_path(main, slug).exists():
        raise DriverError(
            f"{branch} has no lane record (a start that stopped, or a branch made "
            "by hand), and `lane retire` removes only a lane it manages; "
            + _hand_removal(git, branch)
        )
    record = _managed_record(main, slug)
    recorded_worktree = Path(record["lane"].get("worktree", "")).resolve()
    if (
        record["lane"].get("branch") != branch
        or record.get("branch") != branch
        or record.get("repo_root") != str(recorded_worktree)
        or recorded_worktree == main.resolve()
    ):
        raise DriverError(f"managed lane custody is invalid for {branch}")
    if (
        expected_worktree is not None
        and recorded_worktree != expected_worktree.resolve()
    ):
        raise DriverError(f"{branch} custody changed after enrollment")
    if tip is None:
        receipt = record.get("lane_retired") or record.get("lane_retirement")
        if (
            not isinstance(receipt, dict)
            or not isinstance(receipt.get("tip"), str)
            or receipt.get("worktree") != str(recorded_worktree)
            or receipt.get("disposition") not in {"landed", "superseded"}
            or (expected_tip is not None and receipt["tip"] != expected_tip)
        ):
            raise DriverError(
                f"no lane branch {branch}; reconcile its retirement receipt"
            )
        _verify_retirement_absence(git, branch, recorded_worktree, args.remote)
        _complete_retirement(main, slug, receipt)
        return EXIT_OK
    if expected_tip is not None:
        if tip != expected_tip:
            raise DriverError(f"{branch} advanced after enrollment; reconcile its tip")
        # Recheck under the slug lock. A new lease can reuse the same ref.
        if _holds_starting_tip(record, tip):
            raise DriverError(f"{branch} still holds its starting commit")
    worktree = _lane_worktree(worktrees, branch)
    if worktree is not None:
        if worktree.resolve() != recorded_worktree:
            raise DriverError(f"{branch} moved outside its recorded checkout")
        checkout.enter_context(driver.landing_checkout_lease(worktree))
        validate_lane_handoff(git, branch, worktree, tip, ignore_globs=ignore_globs)
    elif recorded_worktree.exists():
        if not _slot_left_lane(worktrees, recorded_worktree, branch):
            raise DriverError(
                f"{recorded_worktree} exists outside its managed Git registration"
            )
        # A detached slot can still hold what this lane left uncommitted.
        if any(
            row.path.resolve() == recorded_worktree and row.detached
            for row in worktrees
        ):
            dirty = _dirty_paths(driver.Git(recorded_worktree), ignore_globs)
            if dirty:
                raise DriverError(
                    f"{recorded_worktree} is detached and dirty; commit or remove "
                    "these first: " + ", ".join(dirty)
                )
    if worktree is not None:
        for label, path in (
            # This module and the driver run from one checkout.
            ("this driver", Path(__file__)),
            ("the current directory", Path.cwd()),
        ):
            if host_path_is_within(path.resolve(), worktree.resolve()):
                raise DriverError(
                    f"{label} is inside {worktree}; run lane retire from another "
                    "checkout, for example the main checkout"
                )
        dirty = _dirty_paths(driver.Git(worktree), ignore_globs)
        if dirty:
            raise DriverError(
                f"{worktree} is dirty; commit or remove these first: "
                + ", ".join(dirty)
            )

    if successor is not None:
        witness = _managed_record(main, successor)
        receiving_tip = _ref_sha(git, f"refs/heads/{args.branch}")
        if (
            not receiving_tip
            or witness.get("status") not in coordination_records.ACTIVE_STATUSES
            or witness.get("branch") != args.branch
            or witness["lane"].get("branch") != args.branch
            or witness.get("lane_retirement")
            or not git.is_ancestor(tip, receiving_tip)
        ):
            raise DriverError(
                f"{branch} needs a live local {args.branch} containing {tip}"
            )
        upstream = receiving_tip
        landed = False
    else:
        _step(f"fetch {upstream}")
        git.fetch(args.remote, args.branch)
        landing = landing_representation(git, tip, upstream)
        if not landing.landed and not content_superseded(git, tip, upstream):
            raise DriverError(
                f"{branch} is not landed: {len(landing.unrepresented)} commit(s) are "
                f"not on {upstream} by Change-Id or patch-id, and {upstream} does not "
                "hold their content: "
                + ", ".join(git.short(sha) for sha in landing.unrepresented)
                + ". Land it; only the owner drops unlanded work."
            )
        landed = landing.landed

    remote_tip = _remote_lane_tip(git, args.remote, ref)
    if remote_tip is not None and remote_tip != tip:
        git._run(["fetch", "--quiet", args.remote, ref])
        if not (
            git.is_ancestor(remote_tip, tip)
            or (
                git.is_ancestor(remote_tip, upstream)
                if successor is not None
                else landing_representation(git, remote_tip, upstream).landed
            )
        ):
            raise DriverError(
                f"{args.remote}/{branch} holds {git.short(remote_tip)}, which is "
                f"neither in the local {branch} nor landed; reconcile it first"
            )

    retirement = {
        "at_utc": datetime.now(UTC).isoformat(timespec="seconds"),
        "tip": tip,
        "worktree": str(recorded_worktree),
        "disposition": "landed" if landed else "superseded",
    }
    if successor is not None:
        retirement.update(superseded_by=args.branch, successor_tip=upstream)
    # Durable intent precedes deletion. It is not a terminal task status: a
    # failed final record write can resume from these exact identities.
    agent_coordination.update_task(
        main,
        lane_task(slug),
        status="running",
        fields={"lane_retirement": retirement},
        note=f"retiring tip={tip}",
    )
    if worktree is not None:
        _step(f"remove worktree {worktree}")
        rc = molt_dev_retire.cleanup_worktree(
            driver.Git(worktree),
            worktree,
            upstream,
            ignore_globs,
            force_sha=None if landed else tip,
            lease=checkout,
        )
        if rc != EXIT_OK:
            return rc

    if remote_tip is not None:
        _step(f"delete {args.remote}/{branch}")
        git._run(
            [
                "push",
                "--quiet",
                f"--force-with-lease={ref}:{remote_tip}",
                args.remote,
                f":{ref}",
            ]
        )
        # A push exit code is not proof (hazard 2): ask the remote again.
        if _remote_lane_tip(git, args.remote, ref) is not None:
            raise DriverError(f"{args.remote} still has {ref} after the delete push")
        _ok(f"deleted {args.remote}/{branch}")

    _step(f"delete {branch}")
    git._run(["update-ref", "-d", ref, tip])
    _ok(f"deleted {branch} ({git.short(tip)})")

    _verify_retirement_absence(git, branch, recorded_worktree, args.remote)
    _complete_retirement(main, slug, retirement)
    return EXIT_OK


# --------------------------------------------------------------------------
# reconcile
# --------------------------------------------------------------------------

#: A worktree with a commit or a change this recent is live work; the
#: reconcile leaves it however landed it looks.
RECONCILE_FRESH_HOURS = 24.0


def reconcile_lanes(repo: Path, *, remote: str, branch: str, now: float) -> list[str]:
    """Retire everything that landed by any route; return what needs an owner.

    Every landing retires the lane it lands (`retire_landed_lane`). Work also
    reaches main by other routes (a lane its landing had to keep, a combined branch,
    another lane's merge) and leaves a running record, a held slot or a stray
    worktree behind. This sweep runs after every landing and before a refused
    `lane start`:

    - a managed lane whose commits are all on main retires through `lane
      retire` (clean worktree required; the record closes as landed);
    - an interrupted retirement finishes from its recorded intent;
    - an unmanaged worktree that is SUPERSEDED and idle past
      ``RECONCILE_FRESH_HOURS`` retires through `drift_harvest.prune`;
    - a managed lane unlanded and idle past ``IDLE_LANE_HOURS`` is named, and
      so is any other active registration idle that long (it counts against
      lane capacity).

    Nothing unlanded, dirty or fresh is touched. Each refusal and each aged
    unlanded worktree comes back as one line for the integrator.
    """
    from tools.coordination_records import load_records

    driver = _driver()
    git = driver.Git(repo)
    git.fetch(remote, branch)
    upstream = f"{remote}/{branch}"
    main = _main_checkout(_worktrees(git))
    needs_owner: list[str] = []
    for record in load_records(main):
        lane = record.payload.get("lane")
        if not record.active:
            continue
        if not isinstance(lane, dict):
            # An unmanaged registration counts against lane capacity; one
            # nobody has touched past the idle window names its owner here.
            idle_hours = (now - record.path.stat().st_mtime) / 3600
            if idle_hours > IDLE_LANE_HOURS:
                needs_owner.append(
                    f"{record.path}: {record.status} registration idle "
                    f"{idle_hours:.0f} h; close it or name its live owner"
                )
            continue
        lane_ref = str(lane.get("branch") or "")
        if not lane_ref.startswith(LANE_BRANCH_PREFIX):
            continue
        slug = lane_ref.removeprefix(LANE_BRANCH_PREFIX)
        tip = _ref_sha(git, f"refs/heads/{lane_ref}")
        if tip is None:
            intent = record.payload.get("lane_retirement")
            if not isinstance(intent, dict) or not isinstance(intent.get("tip"), str):
                needs_owner.append(
                    f"{record.path}: running record with no {lane_ref} branch"
                )
                continue
            tip = intent["tip"]
        else:
            if _holds_starting_tip(record.payload, tip):
                idle_hours = (now - record.path.stat().st_mtime) / 3600
                if idle_hours > IDLE_LANE_HOURS:
                    needs_owner.append(
                        f"{lane_ref} at its starting commit, registration idle "
                        f"{idle_hours:.0f} h; close it or name its live owner"
                    )
                continue
            committed = int(git._run(["log", "-1", "--format=%ct", tip]).stdout)
            if committed >= now - RECONCILE_FRESH_HOURS * 3600:
                continue
            if not landing_representation(git, tip, upstream).landed:
                idle_hours = (now - committed) / 3600
                if idle_hours > IDLE_LANE_HOURS:
                    needs_owner.append(
                        f"{lane_ref} unlanded, idle {idle_hours:.0f} h: land it, "
                        "or carry it into a change that lands"
                    )
                continue
        worktree = lane.get("worktree")
        if not isinstance(worktree, str) or not worktree:
            needs_owner.append(f"{lane_ref} has no recorded checkout")
            continue
        reason = retire_landed_lane(
            repo,
            slug=slug,
            remote=remote,
            branch=branch,
            tip=tip,
            worktree=Path(worktree),
        )
        if reason is not None:
            needs_owner.append(f"{lane_ref} landed but kept: {reason}")
    rows = drift_harvest.classify(RECONCILE_FRESH_HOURS, now, root=repo)
    if any(row.state is drift_harvest.WorktreeState.SUPERSEDED for row in rows):
        drift_harvest.prune(repo, rows)
        rows = drift_harvest.classify(RECONCILE_FRESH_HOURS, now, root=repo)
    needs_owner += drift_harvest.gate(
        rows,
        now,
        max_worktrees=drift_harvest.MAX_LIVE_WORKTREES,
        max_signal_age_hours=IDLE_LANE_HOURS,
    )
    return needs_owner


# --------------------------------------------------------------------------
# lane list
# --------------------------------------------------------------------------


@dataclass(frozen=True)
class LaneState:
    slug: str
    branch: str
    tip: str
    base: str | None
    ahead: int
    behind: int
    landed: bool
    worktree: str | None
    dirty: list[str] | None
    inputs: dict[str, str] | None
    record_status: str | None

    @property
    def provisioned(self) -> bool | None:
        if self.inputs is None:
            return None
        return all(state == "current" for state in self.inputs.values())


def _checkout_input_states(worktree: Path) -> dict[str, str]:
    environment = lane_environment(os.environ)
    states: dict[str, str] = {}
    for name in checkout_provisioning.DEFAULT_CHECKOUT_INPUT_NAMES:
        spec = checkout_provisioning.checkout_input(
            name, worktree, environment, guard_source_root=_COMMANDS.repo_root
        )
        if spec.scope != "checkout":
            continue
        try:
            states[name] = checkout_provisioning.input_state(spec)
        except checkout_provisioning.ProvisioningError as exc:
            states[name] = f"error: {exc}"
    return states


def lane_state(
    driver: ModuleType,
    git: molt_dev.Git,
    *,
    slug: str,
    tip: str,
    upstream: str,
    worktree: Path | None,
    main: Path,
    ignore_globs: tuple[str, ...],
) -> LaneState:
    counts = git._run(["rev-list", "--left-right", "--count", f"{upstream}...{tip}"])
    behind, ahead = (int(part) for part in counts.stdout.split())
    base = git._run(["merge-base", upstream, tip], check=False)
    record = _coordination_record(main, slug)
    landed = (
        not (record and _holds_starting_tip(record, tip))
        and landing_representation(git, tip, upstream).landed
    )
    dirty = inputs = None
    if worktree is not None and worktree.is_dir():
        dirty = _dirty_paths(driver.Git(worktree), ignore_globs)
        inputs = _checkout_input_states(worktree)
    return LaneState(
        slug=slug,
        branch=lane_branch(slug),
        tip=tip,
        base=base.stdout.strip() if base.returncode == 0 else None,
        ahead=ahead,
        behind=behind,
        landed=landed,
        worktree=None if worktree is None else str(worktree),
        dirty=dirty,
        inputs=inputs,
        record_status=record.get("status") if record else None,
    )


def _repository_input_states(checkout: Path) -> dict[str, str]:
    states: dict[str, str] = {}
    for name in checkout_provisioning.DEFAULT_CHECKOUT_INPUT_NAMES:
        spec = checkout_provisioning.checkout_input(
            name, checkout, guard_source_root=_COMMANDS.repo_root
        )
        if spec.scope != "repository":
            continue
        try:
            states[name] = checkout_provisioning.input_state(spec)
        except checkout_provisioning.ProvisioningError as exc:
            states[name] = f"error: {exc}"
    return states


def cmd_lane_list(args: argparse.Namespace) -> int:
    driver = _driver()
    repo = Path(args.repo).resolve()
    git = driver.Git(repo)
    upstream = f"{args.remote}/{args.branch}"
    if not args.no_fetch:
        git.fetch(args.remote, args.branch)
    worktrees = _worktrees(git)
    main = _main_checkout(worktrees)
    ignore_globs = tuple(driver.DEFAULT_IGNORE_GLOBS)
    refs = git._run(
        ["for-each-ref", "--format=%(refname)%00%(objectname)", "refs/heads/lane/"]
    ).stdout
    lanes = []
    for line in refs.splitlines():
        name, _, tip = line.partition("\0")
        slug = name.removeprefix(f"refs/heads/{LANE_BRANCH_PREFIX}")
        lanes.append((slug, tip, _lane_worktree(worktrees, lane_branch(slug))))
    with ThreadPoolExecutor(max_workers=max(1, min(8, len(lanes)))) as executor:
        states = list(
            executor.map(
                lambda lane: lane_state(
                    driver,
                    git,
                    slug=lane[0],
                    tip=lane[1],
                    upstream=upstream,
                    worktree=lane[2],
                    main=main,
                    ignore_globs=ignore_globs,
                ),
                lanes,
            )
        )
    common = driver._git_common_directory(repo)
    pending = (
        sorted(str(path) for path in (common / "molt/lane-start").glob("*.creating"))
        if common
        else []
    )
    repository = _repository_input_states(repo)
    order = _work_order(git, main, upstream)
    if args.json:
        payload = {
            "upstream": upstream,
            "pending_creations": pending,
            "repository_inputs": repository,
            "lanes": [
                {**asdict(state), "provisioned": state.provisioned} for state in states
            ],
            "work_order": order,
        }
        print(json.dumps(payload, indent=2, sort_keys=True))
        return EXIT_OK
    for name, state in repository.items():
        print(f"{name}: {state} (installer of {repo})")
    for path in pending:
        print(f"creation pending (in progress or interrupted): {path}")
    if not states and not pending:
        print("no lanes")
    for state in states:
        if state.worktree is None:
            where = "no worktree"
        else:
            dirty = "clean" if not state.dirty else f"dirty({len(state.dirty)})"
            stale = sorted(
                name
                for name, value in (state.inputs or {}).items()
                if value != "current"
            )
            provisioned = (
                "provisioned" if not stale else "unprovisioned(" + ",".join(stale) + ")"
            )
            where = f"{dirty} {provisioned} {state.worktree}"
        print(
            f"{state.branch} {state.tip[:9]} base={(state.base or '?')[:9]} "
            f"+{state.ahead}/-{state.behind} "
            f"{'landed' if state.landed else 'unlanded'} {where}"
            + (f" record={state.record_status}" if state.record_status else "")
        )
    print(f"work order at {upstream}:")
    print(
        dag_dispatch.render_plan(
            tuple(dag_dispatch.PlannedRow(**row) for row in order["rows"])
        )
    )
    for task, dispatch in sorted(order["lanes"].items()):
        if dispatch is None:
            print(f"  {task}: no dispatch facts (started before HF-674)")
        elif dispatch.get("requires_readmission"):
            print(
                f"  {task}: needs re-admission with lane dispatch; row waits are unknown"
            )
        elif dispatch.get("family") is None:
            print(f"  {task}: {dispatch.get('reason')} ({dispatch.get('text')})")
        else:
            print(
                f"  {task}: family {dispatch['family']} waits={dispatch['waits']} "
                f"{dispatch['reason']}"
                + (f" ({dispatch['text']})" if dispatch.get("text") else "")
            )
    return EXIT_OK


def _work_order(git: molt_dev.Git, main: Path, upstream: str) -> dict[str, Any]:
    """The row plan at ``upstream`` and each active lane's dispatch facts."""
    from tools import finding_status

    records = _lane_claims(main)
    status = finding_status.project(
        git._run(["show", f"{upstream}:{finding_status.LEDGER_PATH}"]).stdout
    )
    try:
        rows = dag_dispatch.row_plan(status, records)
    except dag_dispatch.DispatchRefused as exc:
        raise DriverError(f"work order at {upstream}: {exc}") from exc

    def dispatch_facts(record: CoordinationRecord) -> dict[str, Any] | None:
        payload = record.payload.get(dag_dispatch.RECORD_KEY)
        if not isinstance(payload, Mapping):
            return None
        # Project the current record authority, never an obsolete work order.
        facts = {
            field.name: payload[field.name]
            for field in fields(dag_dispatch.Dispatch)
            if field.name in payload
        }
        if "waits" not in facts:
            facts["requires_readmission"] = True
        return facts

    return {
        "rows": [asdict(row) for row in rows],
        "lanes": {
            record.task: dispatch_facts(record)
            for record in records
            if record.active and record.task.startswith("lane-")
        },
    }


def _add_controller_arguments(parser: argparse.ArgumentParser) -> None:
    """Lane start and retire run main's driver (molt_dev_controller)."""
    parser.add_argument(
        "--candidate-controller",
        action="store_true",
        help="run this checkout's own driver instead of main's pinned controller",
    )
    molt_dev_controller.add_pinned_controller_arguments(parser)


def add_lane_arguments(
    lane: argparse.ArgumentParser,
    *,
    add_repo_arg: Any,
    add_remote_branch: Any,
) -> None:
    """The ``lane start|retire|list`` subcommands under ``lane``."""
    commands = lane.add_subparsers(dest="lane_command", required=True)

    start = commands.add_parser(
        "start",
        help="create lane/<slug> in a free slot worktree, record and provision it",
    )
    start.add_argument("slug")
    start.add_argument(
        "--base", help="base ref (default: the fetched <remote>/<branch>)"
    )
    start.add_argument(
        "--owner",
        help=f"who owns the lane (default: MOLT_AGENT_ID); '{INTEGRATOR_OWNER}' "
        f"is exempt from the cap of {OPEN_CHANGE_CAP} open lanes",
    )
    start.add_argument(
        "--separate",
        action="store_true",
        help="open a second lane for a change that must land alone; by default "
        "an owner's next fix joins the lane it already holds",
    )
    _add_dispatch_arguments(start)
    start.add_argument(
        "--root",
        help="directory of the slot worktrees (default: <root>/worktrees beside "
        "<root>/molt-src)",
    )
    add_repo_arg(start)
    add_remote_branch(start)
    _add_controller_arguments(start)
    start.set_defaults(func=cmd_lane_start)

    retire = commands.add_parser(
        "retire",
        help="remove a landed or superseded lane and its worktree",
    )
    retire.add_argument("slug")
    retire.add_argument("--ignore", action="append", help="extra ignore glob")
    add_repo_arg(retire)
    add_remote_branch(retire)
    _add_controller_arguments(retire)
    retire.set_defaults(func=cmd_lane_retire)

    listing = commands.add_parser("list", help="each lane's state")
    listing.add_argument("--json", action="store_true")
    listing.add_argument(
        "--no-fetch", action="store_true", help="judge against the current upstream ref"
    )
    add_repo_arg(listing)
    add_remote_branch(listing)
    listing.set_defaults(func=cmd_lane_list)

    dispatching = commands.add_parser(
        "dispatch",
        help="admit an existing lane's rows against the work order and record them",
    )
    dispatching.add_argument("slug", nargs="?")
    dispatching.add_argument(
        "--plan",
        action="store_true",
        help="read the selected checkout's ready and waiting v1 rows without recording a dispatch",
    )
    dispatching.add_argument("--json", action="store_true")
    dispatching.add_argument(
        "--adopt",
        metavar="OWNER",
        help="take custody of a committed lane whose record is missing or names a former slot",
    )
    _add_dispatch_arguments(dispatching)
    dispatching.add_argument(
        "--no-fetch", action="store_true", help="judge against the current upstream ref"
    )
    add_repo_arg(dispatching)
    add_remote_branch(dispatching)
    dispatching.set_defaults(func=cmd_lane_dispatch)
