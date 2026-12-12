#!/usr/bin/env python3
"""Worktree retirement for the canonical Molt dev driver (hazard 3).

A landed worktree leaves only when every source merge is ancestral to upstream,
every ordinary commit is represented by ancestry, Change-Id or patch-id, and
no tracked change remains. Retirement stops the checkout's own
daemons, binds the reclaim of its checkout state while the checkout still
exists, steps out of it, removes it through ``git worktree remove`` from the
surviving main checkout, and then reclaims its state (HF-313). Just before
the removal, each running Linux VM that still mounts host paths and holds
files under the checkout or its state roots releases them, so the removal
frees them at once (HF-463). ``integrate --cleanup-worktree``, ``cleanup``,
``lane retire`` and ``drift_harvest --prune`` share this one path.
"""

from __future__ import annotations

import argparse
import os
import subprocess
from collections.abc import Callable, Mapping, Generator
from contextlib import contextmanager, ExitStack
from pathlib import Path
from types import ModuleType
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from tools.molt_dev import Git

from tools.dirty_tree_policy import (
    DEFAULT_DIRTY_TREE_IGNORE_GLOBS as DEFAULT_IGNORE_GLOBS,
)
from tools.molt_dev_change_ids import landing_representation
from tools.driver_errors import EXIT_FAIL, EXIT_OK  # noqa: E402
from tools.molt_dev_common import (  # noqa: E402
    COMMAND_TIMEOUT_EXIT,
    _fail,
    _ok,
    _run_fast_captured_command,
    _step,
    _warn,
)


def _driver() -> ModuleType:
    """The canonical driver; imported late because it imports this module."""
    from tools import molt_dev

    return molt_dev


# The name a retiring checkout moves to: hidden, beside the original.
_RETIRED_MARKER = ".retired-"


def _retired_copy(repo: Path) -> Path:
    return repo.with_name(f".{repo.name}{_RETIRED_MARKER}{os.getpid()}")


def _is_retired_copy(repo: Path) -> bool:
    return repo.name.startswith(".") and _RETIRED_MARKER in repo.name


# Ignored output that tools regenerate from source: removing it loses nothing.
# Each name is a directory a build or tool cache writes inside a checkout; the
# storage authority's regenerable checkout classes (custody_layout) add their
# own roots. Anything else ignored, and every untracked file, is a survivor.
REBUILDABLE_IGNORED_DIRS = frozenset(
    {
        "target",
        "__pycache__",
        ".bytecode",
        ".pytest_cache",
        ".ruff_cache",
        ".mypy_cache",
        ".hypothesis",
        ".lake",
        "node_modules",
        ".molt_cache",
        ".venv",
        ".molt-venv",
    }
)
_SURVIVOR_REPORT_LIMIT = 40


def _regenerable_checkout_roots() -> tuple[str, ...]:
    import typing

    from molt.custody_layout import Regenerable, StorageClass, storage_rule

    roots = []
    for kind in typing.get_args(StorageClass):
        rule = storage_rule(kind)
        if rule.volume == "checkout" and isinstance(rule.retention, Regenerable):
            if rule.relative:
                roots.append("/".join(rule.relative) + "/")
    return tuple(roots)


def untracked_survivors(git: Git) -> list[str]:
    """Untracked and ignored paths a removal would destroy that no tool rebuilds.

    One `git status` reads both; Git collapses an ignored or untracked
    directory to one entry, so the read stays bounded by the tree's top-level
    shape, not by its file count.
    """
    out = git._run(
        [
            "status",
            "--porcelain=v1",
            "-z",
            "--ignored=traditional",
            "--untracked-files=normal",
        ]
    ).stdout
    roots = _regenerable_checkout_roots()
    survivors = []
    for entry in filter(None, out.split("\0")):
        code, path = entry[:2], entry[3:]
        if code not in ("!!", "??"):
            continue
        if code == "!!" and (
            path.startswith(roots)
            or any(
                part in REBUILDABLE_IGNORED_DIRS
                or part.startswith((".molt_cache", ".uv-cache"))
                for part in path.split("/")
            )
        ):
            continue
        survivors.append(f"{code} {path}")
    return survivors


def cleanup_worktree(
    git,
    repo: Path,
    upstream_ref: str,
    ignore_globs: tuple[str, ...],
    *,
    force_sha: str | None,
) -> int:
    """Remove the worktree at `repo` ONLY when safe (hazard 3).

    REFUSES when:
      * a commit of upstream_ref..HEAD is not represented on upstream
        (`landing_representation`): merges require actual ancestry; ordinary
        commits also admit Change-Id or patch-id, OR
      * tracked staged/unstaged (non-ignored) changes exist, OR
      * an untracked file, or an ignored path that is not a rebuildable
        output (`untracked_survivors`), exists; the survivors are printed.
    --force (force_sha set) overrides all three, but only when force_sha names the
    exact HEAD being abandoned (so an abandon is deliberate + auditable).
    """
    drv = _driver()
    head = git.head_sha()
    unpushed = list(landing_representation(git, head, upstream_ref).unrepresented)
    dirty = drv._tracked_dirty(git, ignore_globs)
    survivors = untracked_survivors(git)

    if survivors:
        shown = survivors[:_SURVIVOR_REPORT_LIMIT]
        more = len(survivors) - len(shown)
        _warn(
            f"{len(survivors)} untracked or ignored path(s) no tool rebuilds:\n  "
            + "\n  ".join(shown)
            + (f"\n  ... and {more} more" if more else "")
        )
    if unpushed or dirty or survivors:
        reasons: list[str] = []
        if unpushed:
            reasons.append(
                f"{len(unpushed)} commit(s) not on {upstream_ref}: "
                + ", ".join(git.short(s) for s in unpushed)
            )
        if dirty:
            reasons.append(
                f"{len(dirty)} tracked change(s): "
                + ", ".join(f"{xy} {p}" for xy, p in dirty)
            )
        if survivors:
            reasons.append(
                f"{len(survivors)} untracked or ignored path(s) listed above"
            )
        if force_sha is None:
            _fail(
                "REFUSING worktree cleanup (hazard 3): "
                + "; ".join(reasons)
                + f". HEAD={git.short(head)}. To abandon anyway, pass "
                f"--force {git.short(head)} (naming the sha makes the abandon "
                "deliberate)."
            )
            return EXIT_FAIL
        if git.rev_parse(force_sha) != head:
            _fail(
                f"--force {force_sha} does not match HEAD {git.short(head)}; "
                "refusing (the force target must name the exact abandoned sha)."
            )
            return EXIT_FAIL
        _warn(
            f"--force: abandoning worktree at HEAD {git.short(head)} despite: "
            + "; ".join(reasons)
        )

    # Safe (or force-confirmed): remove the worktree via git (so the admin
    # bookkeeping in the main repo's .git/worktrees is updated too).
    main_repo = drv._main_worktree(git)
    if main_repo is None:
        _fail(
            "could not determine the main worktree to run `git worktree remove` "
            "from; refusing to delete files directly."
        )
        return EXIT_FAIL
    if main_repo.resolve() == repo.resolve():
        _fail("refusing to remove the MAIN worktree; this targets disposable worktrees")
        return EXIT_FAIL
    retire_checkout_daemons(repo)
    checkout = repo.resolve()
    # A landing runs `integrate --repo .` from the checkout it removes. Step
    # out first: after the removal, anything that resolves against this
    # process's working directory (`Path.cwd()`) would find it deleted.
    if Path(os.getcwd()).resolve().is_relative_to(checkout):
        os.chdir(main_repo)
    with prepare_checkout_retirement(checkout) as finish_retirement:
        remove_args = ["worktree", "remove"]
        # `git worktree remove` refuses (without --force) on ANY modified,
        # untracked or ignored file. Our policy is the authority: without the
        # operator's --force we reach here only when every remaining path is a
        # rebuildable ignored output (`untracked_survivors` found none else),
        # so this --force waves through only output a tool rebuilds.
        has_residual_churn = bool(git.status_porcelain())
        if force_sha is not None or has_residual_churn:
            remove_args.append("--force")
        # Move the checkout aside first: one rename that git's bookkeeping
        # follows. Removing a tree with large ignored build output takes longer
        # than the command bound below; the guard then killed `git worktree
        # remove` partway and left the checkout half-deleted, which this tool
        # refuses afterwards as dirty (2026-11-18). After the move only the
        # retired copy can be partial, and the next cleanup finishes it.
        # A copy an earlier cleanup already retired is removed where it is.
        already_retired = _is_retired_copy(repo)
        retired = repo if already_retired else _retired_copy(repo)
        if not already_retired:
            move = _run_fast_captured_command(
                [
                    "git",
                    "-C",
                    str(main_repo),
                    "worktree",
                    "move",
                    str(repo),
                    str(retired),
                ],
                cwd=main_repo,
                timeout=120.0,
            )
            if move.returncode != 0:
                _fail(
                    f"git worktree move failed (exit {move.returncode}): "
                    f"{move.stderr.strip()}"
                )
                return EXIT_FAIL
        remove_args.append(str(retired))
        proc = _run_fast_captured_command(
            ["git", "-C", str(main_repo), *remove_args],
            # Git for Windows may retain the launch cwd in its executable shim.
            # Both that cwd and Git's -C must outlive the worktree being removed.
            cwd=main_repo,
            timeout=120.0,
        )
        if proc.returncode == COMMAND_TIMEOUT_EXIT:
            # Git may have deleted part of the copy: never move it back.
            _fail(
                f"git worktree remove of {retired} timed out; the checkout is "
                f"retired from {repo}. Finish it with `molt_dev.py cleanup --repo "
                f"{retired} --force {git.short(head)}`."
            )
            return EXIT_FAIL
        if proc.returncode != 0:
            if not already_retired:
                # Git refuses before it deletes anything: the checkout goes
                # back where its owner left it.
                _run_fast_captured_command(
                    [
                        "git",
                        "-C",
                        str(main_repo),
                        "worktree",
                        "move",
                        str(retired),
                        str(repo),
                    ],
                    cwd=main_repo,
                    timeout=120.0,
                )
            _fail(
                f"git worktree remove failed (exit {proc.returncode}): "
                f"{proc.stderr.strip()}"
            )
            return EXIT_FAIL
        _ok(f"removed worktree {repo}")
        finish_retirement()
        return EXIT_OK


def _checked_out_branches(git: Git) -> dict[str, Path]:
    """Each branch ref a registered worktree has checked out, and its path."""
    out = git._run(["worktree", "list", "--porcelain", "-z"]).stdout
    held: dict[str, Path] = {}
    path: Path | None = None
    for field in out.split("\0"):
        if field.startswith("worktree "):
            path = Path(field.removeprefix("worktree "))
        elif field.startswith("branch ") and path is not None:
            held[field.removeprefix("branch ")] = path
    return held


def retire_landed_branches(
    git: Git,
    upstream_ref: str,
    ignore_globs: tuple[str, ...],
    *,
    source: str | None,
    keep: tuple[str, ...] = (),
    sweep: bool = True,
) -> list[str]:
    """Delete what a confirmed landing left behind; return what stayed and why.

    The source branch goes when its every commit is represented on upstream,
    together with the worktree that has it checked out (through
    `cleanup_worktree`, which refuses dirty or unrepresented work). Then every
    other local branch whose tip is an ancestor of upstream goes. Managed
    `lane/` branches retire through `lane retire`, which also closes their
    record; `keep` names refs that must stay (the local upstream branch).
    A branch another worktree still has checked out stays and is reported.
    Nothing is deleted silently and no failure is swallowed. The returned
    list names only why the source stayed; sweep leftovers are warnings.
    """
    kept: list[str] = []
    held = _checked_out_branches(git)
    main = _driver()._main_worktree(git)
    # Ref edits run from the surviving main checkout: the source's own
    # worktree may be the one this step removes.
    ref_git = git if main is None else _driver().Git(main)
    if source and not source.startswith("lane/"):
        ref = f"refs/heads/{source}"
        found = git._run(["rev-parse", "--verify", "--quiet", ref], check=False)
        tip = found.stdout.strip() if found.returncode == 0 else None
        if tip and not landing_representation(git, tip, upstream_ref).landed:
            kept.append(f"{source}: commits not on {upstream_ref}")
        elif tip:
            worktree = held.get(ref)
            if worktree is not None and main is not None and worktree != main:
                rc = cleanup_worktree(
                    _driver().Git(worktree),
                    worktree,
                    upstream_ref,
                    ignore_globs,
                    force_sha=None,
                )
                if rc == EXIT_OK:
                    held.pop(ref)
            if ref in held:
                kept.append(f"{source}: checked out in {held[ref]}")
            else:
                ref_git._run(["update-ref", "-d", ref, tip])
                _ok(f"deleted landed branch {source} ({ref_git.short(tip)})")
    for reason in kept:
        _warn(f"kept after landing: {reason}")
    if not sweep:
        return kept
    merged = ref_git._run(
        [
            "for-each-ref",
            f"--merged={upstream_ref}",
            "--format=%(refname) %(objectname)",
            "refs/heads",
        ]
    ).stdout.split("\n")
    deleted = 0
    for line in filter(None, merged):
        ref, tip = line.split(" ")
        name = ref.removeprefix("refs/heads/")
        if ref in keep or name.startswith("lane/"):
            continue
        if ref in held:
            _warn(f"kept {name}: on {upstream_ref} but checked out in {held[ref]}")
            continue
        ref_git._run(["update-ref", "-d", ref, tip])
        deleted += 1
    if deleted:
        _ok(f"deleted {deleted} local branch(es) already on {upstream_ref}")
    return kept


def release_slot(git, repo: Path, upstream_ref: str) -> int:
    """Detach a lane's slot worktree at `upstream_ref` and keep it (HF-491).

    The next lane reuses the slot with its checkout state warm: its Cargo
    target and environment are keyed by its path. Retirement has
    proved the lane landed or bundled and the slot clean, and `git switch`
    refuses to overwrite any change it would lose.
    """
    commit = git.rev_parse(f"{upstream_ref}^{{commit}}")
    proc = _run_fast_captured_command(
        ["git", "-C", str(repo), "switch", "--quiet", "--detach", commit],
        timeout=120.0,
    )
    if proc.returncode != 0:
        _fail(
            f"git switch --detach failed in slot {repo} (exit {proc.returncode}): "
            f"{proc.stderr.strip()}"
        )
        return EXIT_FAIL
    _ok(f"released slot {repo} at {upstream_ref} ({git.short(commit)})")
    return EXIT_OK


@contextmanager
def prepare_checkout_retirement(
    checkout: Path,
) -> Generator[Callable[[], None], None, None]:
    """Fence readers and preserve ignored/WIP signal through source removal."""
    from molt.checkout_state import checkout_state_retirement
    from molt.custody_layout import (
        PackageEnvironmentKind,
        git_directories,
        storage_rule,
    )
    from tools.coordination_records import load_records, LOG_ROOT
    from molt.dx import storage_path, artifact_root
    from molt.exact_json import write_exact
    from molt.checkout_state import compact_evidence
    from tools.driver_errors import DriverError
    from tools.disk_guard import _guard_protection
    from typing import get_args

    directories = git_directories(checkout)
    if directories is None or directories[0] == directories[1]:
        raise DriverError(f"retirement needs a linked worktree: {checkout}")
    common = directories[1]
    environment = os.environ
    artifact = artifact_root(common.parent, environment)
    with ExitStack() as custody:
        package_roots = tuple(
            checkout.joinpath(*storage_rule(kind).relative)
            for kind in get_args(PackageEnvironmentKind)
        )
        if not custody.enter_context(
            checkout_state_retirement(checkout / LOG_ROOT, *package_roots)
        ):
            raise DriverError(f"retirement kept live state: {checkout}")
        if any(
            record.active or record.status == "invalid"
            for record in load_records(checkout)
        ):
            raise DriverError(
                f"retirement kept active/unknown coordination: {checkout}"
            )
        guards = _guard_protection((checkout, artifact))
        if guards.protects(checkout, artifact, recorded_owner=checkout):
            raise DriverError(f"retirement kept guarded source: {checkout}")
        git = _driver().Git(checkout)
        head = git.head_sha()
        # Git identifies all non-source payload, including ignored material
        # outside today's known evidence paths. Unknown state is archived,
        # never adopted as disposable because its name looks like a cache.
        has_payload = any(
            git._run(arguments).stdout
            for arguments in (
                ["ls-files", "--others", "--exclude-standard", "-z"],
                ["ls-files", "--others", "--ignored", "--exclude-standard", "-z"],
                ["diff", "--name-only", "HEAD", "-z"],
            )
        )
        if has_payload:
            archive = compact_evidence(
                checkout,
                storage_path(common.parent, "diagnostics", environment)
                / "retired-checkouts",
                kind="diagnostics",
                remove_source=False,
            )
            # This index outlives removal of both the source and its Git
            # worktree admin directory. Every raw byte is still in place if
            # Git removal or this durable publication fails.
            write_exact(
                common / "molt" / "retired-evidence" / (archive.name + ".json"),
                {
                    "schema": "molt.checkout-evidence.v1",
                    "checkout": str(checkout),
                    "commit": head,
                    "archive_index": str(archive.with_suffix(".index.json")),
                },
            )
        if git.head_sha() != head:
            raise DriverError(
                "retirement source HEAD changed; preserved source and archive"
            )
        yield _prepare_checkout_state_retirement(checkout)


def _prepare_checkout_state_retirement(checkout: Path) -> Callable[[], None]:
    """Prepare a checkout's removal while it exists; return what runs after.

    Integration runs from the checkout it removes, so everything the returned
    callable needs is imported here: after `git worktree remove` this process
    can import nothing from it, and it can launch no guarded command, whose
    guard runs from the checkout's sources. So the Linux VM release runs now:
    each running VM that mounts host paths and holds files under the checkout
    or its state roots releases them (``tools/linux_vm.py``), and the removal
    frees those files at once. The returned callable reclaims the state roots;
    roots it cannot resolve stay for `tools/disk_guard.py --gc`. A failure
    never fails the cleanup.
    """
    import molt.build_state_layout  # noqa: F401 - the owner-key rule loads lazily
    from molt.checkout_state import (
        CheckoutOwner,
        checkout_state_roots,
        checkout_state_use,
    )
    from molt.process_environment import ProcessEnvironment
    from molt.dx import DxConfigError, artifact_root, reclaimable_artifact_root
    from tools import disk_guard

    environment = ProcessEnvironment(os.environ)
    removed = [checkout]
    state_root: Path | None = None
    try:
        state_root = reclaimable_artifact_root(
            environment, relative_to=checkout
        ) or artifact_root(checkout, environment)
        # Retirement owns this checkout's complete known inventory. A normal
        # command stamps only its selected target; the caller may legitimately
        # be running from a different checkout or using a different session.
        roots = checkout_state_roots(checkout, environment, artifact=state_root)
        with checkout_state_use(
            (root.path, CheckoutOwner(root.owner, root.kind)) for root in roots
        ):
            pass
    except (OSError, ValueError, DxConfigError) as exc:
        _warn(f"state roots of {checkout} were not stamped ({exc}); they stay")
        state_root = None
    else:
        removed.extend(root.path for root in roots)
    _release_guest_caches(checkout, removed, environment)

    def finish() -> None:
        # A root the guard defers (a held lock or a protected path) stays for
        # a later `tools/disk_guard.py --gc`.
        if state_root is None:
            return
        try:
            result = disk_guard.reclaim_checkout_state(
                checkout, root=state_root, env=environment
            )
        except (OSError, ValueError) as exc:
            _warn(f"state roots of {checkout} were not reclaimed ({exc}); they stay")
            return
        for item in result.reclaimed:
            _ok(f"reclaimed {item['kind']} {item['path']}")
        for item in result.skipped:
            _warn(f"kept {item['path']} ({item['reason']}); disk_guard --gc retries it")
        for error in result.errors:
            _warn(f"state root not reclaimed: {error}")

    return finish


def _release_guest_caches(
    checkout: Path, paths: list[Path], environment: Mapping[str, str]
) -> None:
    """Release the host files running Linux VMs pin under ``paths``.

    Advisory: whatever the import, the definitions, Lima, lsof or a guest
    raises is reported, and the cleanup goes on.
    """
    try:
        from tools import linux_vm

        releases = linux_vm.release_for_paths(
            paths, environment=environment, host=linux_vm.LocalHost(environment)
        )
    except (
        ImportError,
        OSError,
        ValueError,
        TypeError,
        KeyError,
        RuntimeError,
        subprocess.SubprocessError,
    ) as exc:
        _warn(
            f"Linux VMs may keep files of {checkout} allocated after its removal "
            f"({type(exc).__name__}: {exc}); run tools/linux_vm.py release"
        )
        return
    for item in releases:
        for problem in item.mount_errors:
            _warn(f"{item.name}: {problem}")
        if item.error is not None or item.before is None or item.after is None:
            _warn(f"{item.name} keeps its pins of {checkout}: {item.error}")
            continue
        _ok(
            f"{item.name} released its pins of {checkout}: "
            f"{item.before.open_under_paths - item.after.open_under_paths} host "
            f"files released, {item.after.open_under_paths} open in the guest; "
            f"{item.before.deleted_files - item.after.deleted_files} deleted "
            f"files freed ({item.before.deleted_bytes - item.after.deleted_bytes} "
            "bytes)"
        )


def retire_checkout_daemons(repo: Path) -> None:
    """Retire the backend daemons of a checkout about to be removed.

    They would otherwise hold their memory until their idle timeout. A failure
    leaves them to that timeout and does not block the cleanup.
    """
    from molt.cli.backend_execution import retire_project_backend_daemons

    try:
        pids = retire_project_backend_daemons(repo, os.environ)
    except (OSError, ValueError) as exc:
        _warn(
            f"backend daemons of {repo} were not retired ({exc}); they retire when idle"
        )
        return
    if pids:
        _ok(f"retired {len(pids)} backend daemon(s) of {repo}: pids {list(pids)}")


def cmd_cleanup(args: argparse.Namespace) -> int:
    drv = _driver()
    repo = Path(args.repo).resolve()
    git = drv.Git(repo)
    upstream_ref = f"{args.remote}/{args.branch}"
    ignore_globs = tuple(DEFAULT_IGNORE_GLOBS) + tuple(args.ignore or ())
    _step(f"cleanup worktree {repo} (upstream {upstream_ref})")
    # Refresh upstream so the unpushed check is honest.
    git.fetch(args.remote, args.branch)
    return cleanup_worktree(git, repo, upstream_ref, ignore_globs, force_sha=args.force)
