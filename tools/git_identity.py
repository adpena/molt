"""Canonical Git identities and source inventories with caller-owned execution."""

from __future__ import annotations

from collections.abc import Callable, Iterator, Mapping, MutableMapping, Sequence
import hashlib
import os
import re
from typing import BinaryIO, TypeGuard

from molt.process_environment import ProcessEnvironmentBuilder


_HEX = frozenset("0123456789abcdef")
GIT_OBJECT_ID_LENGTHS = frozenset({40, 64})


def immutable_git_environment(
    environment: Mapping[str, str],
) -> ProcessEnvironmentBuilder:
    """Run Git as a guarded tool.

    Git reads original objects and ancestry, without replacement refs or
    grafts, and starts no maintenance child (``without_auto_maintenance``).
    """
    env = ProcessEnvironmentBuilder(environment)
    env["GIT_NO_REPLACE_OBJECTS"] = "1"
    env["GIT_GRAFT_FILE"] = os.devnull
    add_git_config(env, "advice.graftFileDeprecated", "false")
    without_auto_maintenance(env)
    return env


def without_auto_maintenance(environment: MutableMapping[str, str]) -> None:
    """Stop Git from starting ``git maintenance run --auto --detach``.

    Git follows a commit, merge or fetch with that child, which daemonizes
    (setsid) even in a one-file repository (Git 2.50.1, trace2 region
    ``detach``). It leaves the caller's process group, so the process guard
    cannot close the command's descendants, and in a large repository it runs
    gc outside every custody. A guarded tool starts no unguarded daemon; the
    repository's owner keeps its maintenance. Idempotent: the last setting
    wins in Git, so it appends only when that setting is not already false.
    """
    count = int(environment.get("GIT_CONFIG_COUNT", "0") or "0")
    values = [
        environment.get(f"GIT_CONFIG_VALUE_{index}")
        for index in range(count)
        if environment.get(f"GIT_CONFIG_KEY_{index}") == "maintenance.auto"
    ]
    if values[-1:] != ["false"]:
        add_git_config(environment, "maintenance.auto", "false")


def add_git_config(environment: MutableMapping[str, str], key: str, value: str) -> None:
    """Append one per-process Git setting, retaining inherited settings."""
    raw_count = environment.get("GIT_CONFIG_COUNT", "0") or "0"
    if re.fullmatch(r"[ \t\r\n\v\f]*[+-]?[0-9]+", raw_count) is None:
        raise ValueError("invalid GIT_CONFIG_COUNT")
    count = int(raw_count)
    if count < 0:
        raise ValueError("GIT_CONFIG_COUNT must be nonnegative")
    environment[f"GIT_CONFIG_KEY_{count}"] = key
    environment[f"GIT_CONFIG_VALUE_{count}"] = value
    environment["GIT_CONFIG_COUNT"] = str(count + 1)


def clean_checkout_status_arguments(
    *,
    porcelain_version: str = "v1",
    null_terminated: bool = False,
    untracked_files: str = "all",
) -> tuple[str, ...]:
    """Return config-independent arguments for an exact dirty-tree decision."""

    if porcelain_version not in {"v1", "v2"}:
        raise ValueError(f"unsupported Git porcelain version: {porcelain_version}")
    if untracked_files not in {"all", "no"}:
        raise ValueError(f"unsupported Git untracked-file policy: {untracked_files}")
    return (
        "--no-optional-locks",
        "status",
        f"--porcelain={porcelain_version}",
        *(("-z",) if null_terminated else ()),
        f"--untracked-files={untracked_files}",
        "--ignore-submodules=none",
    )


def is_git_object_id(value: object) -> TypeGuard[str]:
    """Return whether *value* is one canonical lowercase Git object ID."""

    return (
        isinstance(value, str)
        and len(value) in GIT_OBJECT_ID_LENGTHS
        and all(character in _HEX for character in value)
    )


def require_git_object_id(value: object, *, label: str = "Git object ID") -> str:
    if not is_git_object_id(value):
        raise ValueError(f"{label} must be lowercase 40- or 64-hex")
    return value


def merge_base(head: str, upstream: str, *, run_git: Callable[[list[str]], str]) -> str:
    """The best common ancestor of *head* and *upstream*, as a full object ID.

    The caller supplies its repository-bound Git reader, which raises when Git
    fails (for example on unrelated histories).
    """
    return require_git_object_id(
        run_git(["merge-base", head, upstream]).strip(), label="landing merge base"
    )


def changed_paths(
    base: str,
    head: str,
    *,
    run_git: Callable[[list[str]], str],
    three_dot: bool = False,
) -> list[str]:
    """Return every changed path, including both sides of renames and copies.

    The caller supplies its repository-bound Git reader and source identities.
    NUL framing preserves names that Git would otherwise quote or escape.
    """
    if not base or not head or set(base) == {"0"} or set(head) == {"0"}:
        raise RuntimeError("event does not provide two non-null commit identities")
    separator = "..." if three_dot else ".."
    output = run_git(
        [
            "diff",
            "--name-status",
            "-z",
            "--diff-filter=ACDMRTUXB",
            f"{base}{separator}{head}",
        ]
    )
    tokens = output.split("\0")
    paths: list[str] = []
    seen: set[str] = set()
    index = 0
    while index < len(tokens):
        status = tokens[index]
        index += 1
        if not status:
            continue
        path_count = 2 if status[0] in {"R", "C"} else 1
        if index + path_count > len(tokens):
            raise RuntimeError(f"malformed git diff record for status {status!r}")
        for path in tokens[index : index + path_count]:
            if path and path not in seen:
                seen.add(path)
                paths.append(path)
        index += path_count
    return paths


def branch_changed_paths(
    base_ref: str, *, run_git: Callable[[list[str]], str]
) -> list[str]:
    """Return every path the checked-out branch changes against *base_ref*.

    That is the committed changes since the merge base with *base_ref*, plus
    staged, unstaged and untracked paths. A tree *base_ref* has no merge
    base: every path that differs from it counts. *base_ref* is the integration
    target, never the branch's upstream: a pushed branch's upstream is its
    own tip, so a diff against it is empty.
    """
    paths: set[str]
    if run_git(["cat-file", "-t", base_ref]).strip() == "tree":
        # A tree is a snapshot with no history (`molt_dev.py fix` passes the
        # empty tree): every path that differs from it counts.
        index_base = "HEAD"
        paths = {
            path
            for path in run_git(
                ["diff", "--no-renames", "--name-only", "-z", base_ref, "HEAD"]
            ).split("\0")
            if path
        }
    else:
        merge_base = run_git(["merge-base", base_ref, "HEAD"]).strip()
        head, target, *merging = run_git(
            ["rev-parse", "--revs-only", "HEAD", f"{base_ref}^{{commit}}", "MERGE_HEAD"]
        ).splitlines()
        # A resolved merge has already incorporated its integration target.
        # Only the resolution and the lane's own changes differ from that parent.
        if merging == [target] and not run_git(["ls-files", "--unmerged", "-z"]):
            index_base = target
            paths = set()
        else:
            index_base = head
            paths = set(changed_paths(merge_base, head, run_git=run_git))
    # The index can introduce a path subsequently removed in the worktree.
    # Both snapshots matter to a gate serving precommit and commit callers.
    for arguments in (
        ["diff", "--cached", "--no-renames", "--name-only", "-z", index_base],
        ["diff", "--no-renames", "--name-only", "-z"],
        ["ls-files", "--others", "--exclude-standard", "-z"],
    ):
        paths.update(path for path in run_git(arguments).split("\0") if path)
    return sorted(paths)


def read_git_blob_batch(
    output: BinaryIO, objects: Sequence[tuple[str, int]]
) -> Iterator[tuple[bytes, str]]:
    """Yield verified blob bytes and SHA256 from Git's default --batch framing.

    The caller owns execution and must exhaust this iterator to validate EOF.
    Only one blob is retained by the reader; release consumers may stream it
    directly to their unpublished destination. Protocol: git-scm.com/docs/git-cat-file.
    """
    for blob_oid, declared_size in objects:
        require_git_object_id(blob_oid)
        if type(declared_size) is not int or declared_size < 0:
            raise ValueError("Git source snapshot blob size is invalid")
        expected_header = f"{blob_oid} blob {declared_size}\n".encode("ascii")
        if output.readline(len(expected_header) + 1) != expected_header:
            raise ValueError(f"Git source snapshot blob header is invalid: {blob_oid}")
        data = output.read(declared_size)
        if len(data) != declared_size or output.read(1) != b"\n":
            raise ValueError(f"Git source snapshot blob framing is invalid: {blob_oid}")
        object_hash = hashlib.new({40: "sha1", 64: "sha256"}[len(blob_oid)])
        object_hash.update(f"blob {declared_size}\0".encode("ascii"))
        object_hash.update(data)
        if object_hash.hexdigest() != blob_oid:
            raise ValueError(
                f"Git source snapshot blob content does not match its object ID: {blob_oid}"
            )
        yield data, hashlib.sha256(data).hexdigest()
    if output.read(1):
        raise ValueError("Git source snapshot has trailing blob data")
