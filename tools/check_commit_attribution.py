#!/usr/bin/env python3
"""Reject Claude attribution in commit messages.

Repository policy: no commit or pull request is attributed to Claude or
Anthropic (no `Co-Authored-By: Claude ...` trailer, no "Generated with Claude
Code" footer, no `noreply@anthropic.com` address). This checker is the one
authority for that rule; the `commit-msg` hook and the `repository_policy`
proof-plan family both run it.

Modes (exactly one):
  --message-file PATH   check one message file (exit 65 on a policy violation)
  --range BASE..HEAD    check every commit in a revision range
  --introduced          check the commits this change introduces: the current
                        GitHub Actions event's commits in CI, otherwise the
                        commits on HEAD that no remote-tracking branch has
  --all                 audit every commit reachable from any branch or tag

`--introduced` and `--all` need complete history and fail closed in a shallow
clone. Standard library only, so it runs before the project environment exists.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path


ATTRIBUTION_PATTERNS: tuple[re.Pattern[str], ...] = tuple(
    re.compile(pattern, re.IGNORECASE)
    for pattern in (
        r"^\s*co-authored-by:.*\b(claude|anthropic)\b",
        r"noreply@anthropic\.com",
        r"generated with \[?claude code",
        r"claude\.com/claude-code",
    )
)
ZERO_SHA = re.compile(r"^0+$")


@dataclass(frozen=True)
class Violation:
    commit: str | None
    line: str


def attribution_lines(message: str) -> list[str]:
    """Return the message lines that attribute the commit to Claude."""
    return [
        line.strip()
        for line in message.splitlines()
        if not line.startswith("#")
        and any(pattern.search(line) for pattern in ATTRIBUTION_PATTERNS)
    ]


def _git(args: Sequence[str], *, cwd: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *args],
        cwd=cwd,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )


def _git_output(args: Sequence[str], *, cwd: Path) -> str:
    result = _git(args, cwd=cwd)
    if result.returncode != 0:
        raise SystemExit(
            f"check_commit_attribution: git {' '.join(args)} failed "
            f"(exit {result.returncode}): {result.stderr.strip()}"
        )
    return result.stdout


def _is_commit(revision: str, *, cwd: Path) -> bool:
    return _git(["cat-file", "-e", f"{revision}^{{commit}}"], cwd=cwd).returncode == 0


def check_revisions(revisions: Sequence[str], *, cwd: Path) -> list[Violation]:
    """Check every commit `git log <revisions>` selects, in one git process."""
    violations: list[Violation] = []
    output = _git_output(["log", "--format=%H%n%B%x00", *revisions], cwd=cwd)
    for record in output.split("\x00"):
        commit, _, message = record.strip("\n").partition("\n")
        if commit:
            violations.extend(
                Violation(commit, line) for line in attribution_lines(message)
            )
    return violations


def github_event_revisions(
    event_name: str, event: dict[str, object], *, cwd: Path
) -> list[str]:
    """Return the `git rev-list` arguments for one GitHub Actions event."""

    def sha(mapping: object, key: str) -> str:
        value = mapping.get(key) if isinstance(mapping, dict) else None
        if not isinstance(value, str) or not value:
            raise SystemExit(f"check_commit_attribution: event has no {key!r}")
        return value

    if event_name == "pull_request":
        pull = event.get("pull_request")
        base = sha(pull.get("base") if isinstance(pull, dict) else None, "sha")
        head = sha(pull.get("head") if isinstance(pull, dict) else None, "sha")
        return [f"{base}..{head}"]
    if event_name == "merge_group":
        group = event.get("merge_group")
        return [f"{sha(group, 'base_sha')}..{sha(group, 'head_sha')}"]
    if event_name == "push":
        after = sha(event, "after")
        before = event.get("before")
        if (
            isinstance(before, str)
            and before
            and not ZERO_SHA.match(before)
            and _is_commit(before, cwd=cwd)
        ):
            return [f"{before}..{after}"]
        # A new ref, or a forced push whose old tip this clone no longer has:
        # every commit not already on ANOTHER remote-tracking branch. The CI
        # checkout fetches the pushed branch itself, and a clone's
        # `<remote>/HEAD` may point at it, so both are excluded; otherwise
        # `--not --remotes` would hide every pushed commit.
        exclusions = ["--exclude=*/HEAD"]
        ref = event.get("ref")
        if isinstance(ref, str) and ref.startswith("refs/heads/"):
            exclusions.append(f"--exclude=*/{ref.removeprefix('refs/heads/')}")
        return [after, "--not", *exclusions, "--remotes"]
    head = _git_output(["rev-parse", "HEAD"], cwd=cwd).strip()
    return [f"{head}^!"]


def introduced_revisions(environ: Mapping[str, str], *, cwd: Path) -> list[str]:
    """Return the `git log` arguments for the commits this change introduces."""
    event_name = environ.get("GITHUB_EVENT_NAME", "")
    event_path = environ.get("GITHUB_EVENT_PATH", "")
    if event_name or event_path:
        if not (event_name and event_path):
            raise SystemExit(
                "check_commit_attribution: GITHUB_EVENT_NAME and GITHUB_EVENT_PATH "
                "must both be set to check a GitHub Actions event"
            )
        event = json.loads(Path(event_path).read_text(encoding="utf-8"))
        return github_event_revisions(event_name, event, cwd=cwd)
    return ["HEAD", "--not", "--remotes"]


def require_complete_history(*, cwd: Path) -> None:
    """Fail closed when a shallow clone would silently truncate the range."""
    shallow = _git_output(["rev-parse", "--is-shallow-repository"], cwd=cwd)
    if shallow.strip() == "true":
        raise SystemExit(
            "check_commit_attribution: this clone is shallow, so the commit range "
            "is incomplete. Check out full history (actions/checkout "
            "`fetch-depth: 0`, or `git fetch --unshallow`) and retry."
        )


def _report(violations: Sequence[Violation]) -> int:
    if not violations:
        return 0
    print(
        "Commit messages must not attribute work to Claude or Anthropic "
        "(policy: no Co-Authored-By: Claude trailer, no 'Generated with Claude "
        "Code' footer, no noreply@anthropic.com).",
        file=sys.stderr,
    )
    for violation in violations:
        where = violation.commit[:12] if violation.commit else "commit message"
        print(f"  {where}: {violation.line}", file=sys.stderr)
    print(
        "Remove those lines (git commit --amend for the last commit) and retry.",
        file=sys.stderr,
    )
    return 1


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--message-file", type=Path)
    mode.add_argument("--range", dest="revision_range")
    mode.add_argument("--introduced", action="store_true")
    mode.add_argument("--all", action="store_true")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    args = parser.parse_args(argv)

    if args.message_file is not None:
        message = args.message_file.read_text(encoding="utf-8", errors="replace")
        # EX_DATAERR distinguishes a rejected message from a launcher error
        # or unhandled Python exception (exit 1), including on Windows.
        violations = [Violation(None, line) for line in attribution_lines(message)]
        return 65 if _report(violations) else 0
    if args.revision_range is not None:
        revisions = [args.revision_range]
    else:
        require_complete_history(cwd=args.repo)
        revisions = (
            ["--branches", "--tags"]
            if args.all
            else introduced_revisions(os.environ, cwd=args.repo)
        )
    return _report(check_revisions(revisions, cwd=args.repo))


if __name__ == "__main__":
    raise SystemExit(main())
