#!/usr/bin/env python3
"""Landing receipts: the one record that admits a tree to main (HF-701).

`molt_dev.py land --fast` and `molt_dev.py integrate` write a receipt after
every selected gate passed on a tree, for the main it was tested on. On a red
main, `land --fast` also writes a passed-on-red receipt: each failure of the
tree is one the base's red verdict already names (docs/design/landing_queue.md,
"Landing on a red main"). The
landing commit's verification and deferral text is projected from it
(`commit_message`), and the managed pre-push hook refuses a main update
without one (`check-push`). A receipt is an unsigned local file: it guards
against mistakes, not against an adversary. See docs/design/landing_queue.md,
section 9.

The module needs only the stdlib and its own checkout: the pre-push hook runs
it before any project environment is selected.

Run:
    python tools/landing_receipt.py check-push <remote-name> <remote-url> < refs
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import textwrap
import time
import tomllib
from collections.abc import Generator, Iterable, Mapping, Sequence
from contextlib import contextmanager
from typing import Any, TypeGuard
from dataclasses import asdict, dataclass
from datetime import UTC, date, datetime
from enum import StrEnum
from pathlib import Path

# The pre-push hook launches this file by path, so tools/ and not the
# repository is on sys.path until this binding.
_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

SCHEMA = "molt.landing-receipt.v1"
STORE = Path("molt") / "landing-receipts"
# The landing queue keeps its results this long (molt_dev_queue.RESULT_DAYS).
RETENTION_DAYS = 30
MAIN_REF = "refs/heads/main"
GIT_TIMEOUT_SECONDS = 60
MESSAGE_WIDTH = 72
_OBJECT_ID = re.compile(r"^(?:[0-9a-f]{40}|[0-9a-f]{64})$")
_LIBTEST = re.compile(
    r"test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; "
)
_PYTEST = re.compile(
    r"^=*\s*((?:\d+ (?:passed|failed|skipped|xfailed|xpassed|errors?|warnings?"
    r"|deselected|rerun)(?:, )?)+) in \d"
)
_PYTEST_PART = re.compile(r"(\d+) (\w+)")


class LandingBackendCargoProfile(StrEnum):
    RELEASE_FAST = "release-fast"
    RELEASE = "release"


class ReceiptStatus(StrEnum):
    PASSED = "passed"
    # Every failure of the tree is one the base's red verdict names.
    PASSED_ON_RED = "passed-on-red"
    FORCED = "forced"
    INTERRUPTED = "interrupted"
    FAILED = "failed"


# The statuses that admit a tree to main.
ADMITTING: frozenset[ReceiptStatus] = frozenset(
    {ReceiptStatus.PASSED, ReceiptStatus.PASSED_ON_RED, ReceiptStatus.FORCED}
)


class FailureChange(StrEnum):
    REDUCED = "reduced"
    UNCHANGED = "unchanged"

    @classmethod
    def compare(cls, before: set[str], after: set[str]) -> FailureChange:
        """Only identities decide. A changed diagnostic is a note in the receipt."""
        if added := after - before:
            raise ValueError(
                "candidate adds a failure or changes its observation: "
                + ", ".join(sorted(added)[:3])
            )
        return cls.UNCHANGED if after == before else cls.REDUCED


def _red_refusal(red: object, expected_base: object) -> str | None:
    """Why a passed-on-red record does not admit, or None.

    The record names the red verdict's commit, the base's failures and the
    tree's failures, each identified by subject and cell, plus the observation for non-test failures.
    The tree may retain any subset of the failures, including all. A full
    repair records an empty remaining set."""
    if not isinstance(red, Mapping):
        return "a passed-on-red receipt must name its red verdict"
    verdict = red.get("verdict_commit")
    base = red.get("base_failures")
    candidate = red.get("candidate_failures")
    if not isinstance(verdict, str) or not _OBJECT_ID.fullmatch(verdict):
        return "a passed-on-red receipt must name the red verdict's commit"
    if verdict != expected_base:
        return "the red verdict must describe this exact base"
    if not _text_list(base) or not _text_list(candidate):
        return "a passed-on-red receipt lists its failures as text"
    if not base:
        return "a passed-on-red receipt needs a red base"
    diagnostics = red.get("diagnostic_changes", [])
    if not _text_list(diagnostics):
        return "diagnostic changes must be a list of messages"
    retired = red.get("retired", {})
    if not isinstance(retired, Mapping) or not set(retired) <= set(base) - set(
        candidate
    ):
        return "retirements must identify resolved base failures"
    for proof in retired.values():
        if (
            not isinstance(proof, Mapping)
            or any(
                not isinstance(proof.get(key), str) or not proof[key]
                for key in ("finding", "source", "commit")
            )
            or not _OBJECT_ID.fullmatch(proof["commit"])
        ):
            return "a retirement must cite the ruling, source and deleting commit"
    before, after = set(base), set(candidate)
    if len(before) != len(base) or len(after) != len(candidate):
        return "failure identities must be unique"
    try:
        expected = FailureChange.compare(before, after)
    except ValueError as error:
        return str(error)
    if red.get("change") != expected:
        return "failure change disagrees with the recorded identities"
    return None


class ApprovalReason(StrEnum):
    BUDGET = "budget"


@dataclass(frozen=True, slots=True)
class OwnerApproval:
    reason: ApprovalReason
    finding: str
    source: str
    date: str
    quote: str
    change: str
    defect: str
    tests: tuple[str, ...]

    @classmethod
    def read(cls, cwd: Path, base: str, head: str, finding: str) -> OwnerApproval:
        from tools.finding_status import LEDGER_PATH, STATE_OPEN, project

        if not re.fullmatch(r"HF-[1-9][0-9]*", finding):
            raise ValueError("owner approval needs one numbered finding")

        def git(*args: str) -> str:
            result = _git(args, cwd=cwd)
            if result.returncode:
                raise ValueError(
                    f"cannot establish forced landing authority for {finding}"
                )
            return result.stdout.strip()

        def row(commit: str) -> str:
            text = git("show", f"{commit}:{LEDGER_PATH}")
            ledger = project(text)
            matches = [r for r in ledger.rows if r.key == finding]
            if ledger.problems or len(matches) != 1 or matches[0].state != STATE_OPEN:
                raise ValueError(f"expected one owner ruling in {finding} on {commit}")
            return text.splitlines()[matches[0].line - 1]

        line = row(base)
        if row(head) != line:
            raise ValueError("owner ruling changed in the candidate")
        marker = "Owner forced landing (fundamental compiler fix) `"
        if line.count(marker) != 1:
            raise ValueError("missing owner approval for a fundamental compiler fix")
        encoded, end, _ = line.partition(marker)[2].partition("`")
        facts = json.loads(encoded)
        if not end or not isinstance(facts, dict) or not _text_list(facts.get("tests")):
            raise ValueError("missing declared comparison")
        tests = tuple(facts.pop("tests"))
        reason = ApprovalReason(facts.pop("reason", None))
        required = {"date", "quote", "change", "source", "defect"}
        if set(facts) != required or not all(
            isinstance(v, str) and v.strip() for v in facts.values()
        ):
            raise ValueError("incomplete owner ruling")
        grant = cls(finding=finding, reason=reason, tests=tests, **facts)
        date.fromisoformat(grant.date)
        if (
            not _OBJECT_ID.fullmatch(grant.source)
            or grant.defect not in tests
            or len(set(tests)) != len(tests)
            or any(not re.fullmatch(r"tests/[\w/]+\.py::[^\s]+", t) for t in tests)
        ):
            raise ValueError("invalid source, prior run or comparison in approval")
        # The row cannot contain the ID of the commit that contains it. Pin
        # its pre-approval source and accept only its exact clean merge.
        if (
            _git(
                ["merge-base", "--is-ancestor", grant.source, base], cwd=cwd
            ).returncode
            != 1
        ):
            raise ValueError("approval source already landed or missing")
        tree = git("merge-tree", "--write-tree", grant.source, base)
        if git("rev-parse", f"{head}^{{tree}}", f"{head}^@").splitlines() != [
            tree,
            grant.source,
            base,
        ]:
            raise ValueError(
                "candidate is not the approved source merged with this base"
            )
        if not git("diff", "--name-only", base, head, "--", "runtime", "src/molt"):
            raise ValueError("forced landing requires a compiler change")
        return grant

    def record(self) -> dict[str, object]:
        return {**asdict(self), "tests": list(self.tests)}


def _qualifies(
    receipt: Mapping[str, object], *, tree: object, base: object, reason: ApprovalReason
) -> bool:
    return bool(
        receipt.get("tree") == tree
        and receipt.get("base") == base
        and receipt.get("mode") == "fast"
        and receipt.get("deferred") == []
        and str(receipt.get("controller", "")).startswith("pinned:")
        and receipt.get("comparison_refusal") == reason
        and receipt.get("failures")
    )


def refusal_proof(
    common_dir: Path, *, tree: str, base: str, reason: ApprovalReason
) -> str:
    """Only a normal comparison on this exact merge can qualify."""
    path = receipt_path(common_dir, tree=tree, base=base).with_suffix(".refusal.json")
    prior = _read_receipt(path, frozenset({ReceiptStatus.FAILED}))
    if not prior or not _qualifies(prior, tree=tree, base=base, reason=reason):
        raise ValueError(f"missing {reason} refusal on this tree and base")
    return hashlib.sha256(json.dumps(prior, sort_keys=True).encode()).hexdigest()


def _forced_refusal(receipt: Mapping[str, Any]) -> str | None:
    evidence = receipt.get("forced")
    if receipt.get("status") != ReceiptStatus.FORCED:
        return "unexpected forced evidence" if "forced" in receipt else None
    if (
        not isinstance(evidence, dict)
        or receipt.get("mode") != "fast"
        or receipt.get("deferred")
    ):
        return "missing forced landing evidence"
    tests = evidence.get("tests")
    prior = evidence.get("base_failed")
    remaining = evidence.get("candidate_failed")
    if (
        evidence.get("reason") not in tuple(ApprovalReason)
        or not re.fullmatch("[0-9a-f]{64}", str(evidence.get("prior_receipt_sha256")))
        or not _text_list(tests)
        or not _text_list(prior)
        or not _text_list(remaining)
        or not set(remaining) < set(prior) <= set(tests)
        or evidence.get("defect") not in set(prior) - set(remaining)
        or any(
            evidence.get(f"{side}_passed") != sorted(set(tests) - set(failed))
            or not re.fullmatch(
                r"\d{8}T\d{6}Z-[0-9a-f]{32}", str(evidence.get(f"{side}_run"))
            )
            for side, failed in (("base", prior), ("candidate", remaining))
        )
        or evidence["base_run"] == evidence["candidate_run"]
        or not evidence.get("farm_host")
        or not str(receipt.get("controller", "")).startswith("pinned:")
        or not isinstance(receipt.get("gates"), list)
        or not all(isinstance(g, dict) for g in receipt["gates"])
        or not evidence.get("cell")
        or not evidence.get("finding")
        or not any(g.get("phase") == "static" for g in receipt["gates"])
        or evidence.get("not_compared") != receipt["deferred_to_postsubmit"]
    ):
        return "incomplete or regressing forced comparison"
    return None


def _text_list(value: object) -> TypeGuard[list[str]]:
    return isinstance(value, list) and all(
        isinstance(item, str) and item for item in value
    )


def store_dir(common_dir: Path) -> Path:
    return common_dir / STORE


def receipt_path(common_dir: Path, *, tree: str, base: str) -> Path:
    for label, value in (("tree", tree), ("base", base)):
        if not _OBJECT_ID.fullmatch(value):
            raise ValueError(f"receipt {label} must be a full object id: {value!r}")
    return store_dir(common_dir) / f"{tree}.{base}.json"


def counts_from_output(text: str) -> dict[str, int] | None:
    """Test counts a gate printed: libtest summaries summed, or pytest's
    terminal summary; None when it printed neither (a static gate)."""
    totals = {"passed": 0, "failed": 0, "skipped": 0}
    found = False
    for match in _LIBTEST.finditer(text):
        found = True
        totals["passed"] += int(match[1])
        totals["failed"] += int(match[2])
        totals["skipped"] += int(match[3])
    summary = None
    for line in text.splitlines():
        if matched := _PYTEST.match(line.strip()):
            summary = matched[1]
    if summary is not None:
        found = True
        for number, word in _PYTEST_PART.findall(summary):
            if word == "passed":
                totals["passed"] += int(number)
            elif word in {"failed", "error", "errors"}:
                totals["failed"] += int(number)
            elif word in {"skipped", "xfailed", "deselected"}:
                totals["skipped"] += int(number)
    return totals if found else None


def gate_record(
    *,
    phase: str,
    command: str,
    seconds: float | None,
    log: Path | None,
    backend_profile: LandingBackendCargoProfile | None = None,
    passed_at_one_job: Mapping[str, str] | None = None,
) -> dict[str, object]:
    """One passed gate: what ran, how long, and the counts its log shows.

    ``passed_at_one_job`` names each program that first failed at
    more jobs."""
    text = ""
    if log is not None and log.is_file():
        text = log.read_text(encoding="utf-8", errors="replace")
    return {
        "phase": phase,
        "command": command,
        "seconds": None if seconds is None else round(seconds, 1),
        "counts": counts_from_output(text) if text else None,
        "log": None if log is None else str(log),
        **(
            {"backend_profile": backend_profile.value}
            if backend_profile is not None
            else {}
        ),
        **({"passed_at_one_job": dict(passed_at_one_job)} if passed_at_one_job else {}),
    }


def _selection_digest(
    gates: Sequence[Mapping[str, object]],
    deferred_to_postsubmit: Sequence[str],
    postsubmit_only: Sequence[str],
) -> str:
    selection = json.dumps(
        {
            "gates": [(gate["command"], gate.get("backend_profile")) for gate in gates],
            "deferred_to_postsubmit": list(deferred_to_postsubmit),
            "postsubmit_only": list(postsubmit_only),
        },
        sort_keys=True,
    )
    return hashlib.sha256(selection.encode()).hexdigest()


def build_receipt(
    *,
    mode: str,
    base: str,
    tree: str,
    tested_commit: str,
    controller: str | None,
    started_at: str,
    gates: Sequence[Mapping[str, object]],
    deferred_to_postsubmit: Sequence[str] = (),
    postsubmit_only: Sequence[str] = (),
    status: ReceiptStatus = ReceiptStatus.PASSED,
    failures: Sequence[str] = (),
    deferred: Sequence[str] = (),
    red: Mapping[str, object] | None = None,
    forced: Mapping[str, object] | None = None,
    admission: Mapping[str, object] | None = None,
    attempt: Mapping[str, object] | None = None,
) -> dict[str, object]:
    """``deferred_to_postsubmit`` lists selected commands outside fast precheck.
    Postsubmit selects independently. Its own result establishes coverage.
    ``postsubmit_only`` names the data readers presubmit did not run; they
    passed nothing here, and postsubmit runs them. ``deferred`` names each
    selected gate this host cannot prove as ``deferred: <cell>: <command>``;
    a deferral is not a failure. ``red`` is the passed-on-red record.
    ``admission`` is the try's wait and run (``TryRunClock.record``).
    ``attempt`` is the landing's attempt and the races it lost before."""
    if mode not in {"fast", "queue"}:
        raise ValueError(f"unknown landing mode {mode!r}")
    if status is ReceiptStatus.INTERRUPTED and mode != "queue":
        raise ValueError("only a queue landing can retain an interrupted receipt")
    receipt = {
        "schema": SCHEMA,
        "status": status.value,
        "mode": mode,
        "base": base,
        "tree": tree,
        "tested_commit": tested_commit,
        "commits": [tested_commit],
        "controller": controller,
        "started_at": started_at,
        "finished_at": datetime.now(UTC).isoformat(timespec="seconds"),
        "selection_sha256": _selection_digest(
            gates, deferred_to_postsubmit, postsubmit_only
        ),
        "gates": [dict(gate) for gate in gates],
        "deferred_to_postsubmit": list(deferred_to_postsubmit),
        "postsubmit_only": list(postsubmit_only),
        "deferred": list(deferred),
    }
    if admission is not None:
        receipt["admission"] = dict(admission)
    if attempt is not None:
        receipt["attempt"] = dict(attempt)
    if status is ReceiptStatus.FAILED:
        receipt["failures"] = list(failures)
    if (status is ReceiptStatus.PASSED_ON_RED) != (red is not None):
        raise ValueError("a passed-on-red receipt, and only it, names a red base")
    if red is not None:
        refusal = _red_refusal(red, base)
        if refusal is not None:
            raise ValueError(refusal)
        receipt["red"] = {key: red[key] for key in sorted(red)}
    if forced is not None:
        receipt["forced"] = dict(forced)
    if reason := _forced_refusal(receipt):
        raise ValueError(reason)
    return receipt


def _atomic_write(path: Path, payload: Mapping[str, object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    data = (json.dumps(payload, indent=2, sort_keys=True) + "\n").encode()
    handle, temporary = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}.")
    try:
        with os.fdopen(handle, "wb") as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def retire_old(common_dir: Path, *, now: float | None = None) -> None:
    """Receipts older than RETENTION_DAYS leave; a pruned receipt only makes
    the hook refuse, and the landing re-tests. One that a landing writes or
    publishes now is not old: its lock is held."""
    from molt.custody_layout import landing_receipt_lock
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    directory = store_dir(common_dir)
    if not directory.is_dir():
        return
    cutoff = (time.time() if now is None else now) - RETENTION_DAYS * 86400

    def old(path: Path) -> bool:
        try:
            return path.stat().st_mtime < cutoff
        except FileNotFoundError:
            return False

    for path in filter(old, directory.glob("*.json")):
        tree, base, *_ = path.name.split(".")
        handle = _try_acquire_file_lock(
            landing_receipt_lock(common_dir, tree=tree, base=base)
        )
        if handle is None:
            continue
        try:
            if old(path):
                path.unlink()
        finally:
            _release_file_lock(handle)


@contextmanager
def _receipt_lease(common_dir: Path, *, tree: str, base: str) -> Generator[None]:
    """One writer at a time of the receipts that equal trees on one base share.
    A push that hangs stops no landing of another tree."""
    from molt.custody_layout import landing_receipt_lock
    from molt.file_locks import _acquire_file_lock, _release_file_lock

    handle = _acquire_file_lock(
        landing_receipt_lock(common_dir, tree=tree, base=base),
        timeout_s=None,
        timeout_message="",
    )
    try:
        yield
    finally:
        _release_file_lock(handle)


def write_receipt(common_dir: Path, receipt: Mapping[str, object]) -> Path:
    retire_old(common_dir)
    tree, base = str(receipt.get("tree")), str(receipt.get("base"))
    with _receipt_lease(common_dir, tree=tree, base=base):
        return _write_receipt(common_dir, receipt)


def _write_receipt(common_dir: Path, receipt: Mapping[str, object]) -> Path:
    if reason := _forced_refusal(receipt):
        raise ValueError(reason)
    status = receipt.get("status")
    if receipt.get("schema") != SCHEMA or status not in tuple(ReceiptStatus):
        raise ValueError("invalid landing receipt")
    if status == ReceiptStatus.INTERRUPTED and receipt.get("mode") != "queue":
        raise ValueError("only a queue landing can retain an interrupted receipt")
    if status == ReceiptStatus.FAILED:
        failures = receipt.get("failures")
        if (
            not isinstance(failures, list)
            or not failures
            or not all(isinstance(failure, str) and failure for failure in failures)
        ):
            raise ValueError("a failed landing receipt must name its failures")
    if status != ReceiptStatus.PASSED_ON_RED and "red" in receipt:
        raise ValueError("only a passed-on-red receipt may name a red base")
    if status == ReceiptStatus.PASSED_ON_RED:
        refusal = _red_refusal(receipt.get("red"), receipt.get("base"))
        if refusal is not None:
            raise ValueError(refusal)
    path = receipt_path(
        common_dir, tree=str(receipt["tree"]), base=str(receipt["base"])
    )
    interrupted = path.with_suffix(".interrupted.json")
    if status in ADMITTING:
        _atomic_write(path, receipt)
        interrupted.unlink(missing_ok=True)
    elif status == ReceiptStatus.FAILED:
        # A refusal that an owner's approval can cite has its own file, written
        # once. Its approval, used or withdrawn, moves main and so the base:
        # nothing reads the file again, and retire_old ends it.
        refusal = path.with_suffix(".refusal.json")
        citable = any(
            _qualifies(receipt, tree=receipt["tree"], base=receipt["base"], reason=r)
            for r in ApprovalReason
        )
        path = (
            refusal
            if citable
            and _read_receipt(refusal, frozenset({ReceiptStatus.FAILED})) is None
            else path.with_suffix(".failed.json")
        )
        _atomic_write(path, receipt)
    elif not path.exists():
        _atomic_write(interrupted, receipt)
        if not path.exists():
            return interrupted
        interrupted.unlink(missing_ok=True)
    return path


def read_receipt(
    common_dir: Path, *, tree: str, base: str, allow_interrupted: bool = False
) -> dict | None:
    path = receipt_path(common_dir, tree=tree, base=base)
    payload = _read_receipt(path, ADMITTING)
    if payload is None and allow_interrupted:
        payload = _read_receipt(
            path.with_suffix(".interrupted.json"),
            frozenset({ReceiptStatus.INTERRUPTED}),
        )
    # Replaying gates requires the current profile-bound selection. The
    # candidate hook only needs the pinned writer's exact push authorization.
    if payload is None:
        return None
    try:
        digest = _selection_digest(
            payload["gates"],
            payload["deferred_to_postsubmit"],
            payload["postsubmit_only"],
        )
    except (KeyError, TypeError, AttributeError):
        return None
    return payload if digest == payload.get("selection_sha256") else None


def _read_receipt(path: Path, statuses: frozenset[ReceiptStatus]) -> dict | None:
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except (FileNotFoundError, json.JSONDecodeError):
        return None
    if (
        not isinstance(payload, dict)
        or payload.get("schema") != SCHEMA
        or payload.get("status") not in statuses
    ):
        return None
    if _forced_refusal(payload):
        return None
    if (payload["status"] == ReceiptStatus.PASSED_ON_RED) != ("red" in payload):
        return None
    if payload["status"] == ReceiptStatus.PASSED_ON_RED and _red_refusal(
        payload.get("red"), payload.get("base")
    ):
        return None
    return payload


def withdraw(common_dir: Path, *, tree: str, base: str) -> None:
    """End this tree's admission on this base before its gates run again."""
    with _receipt_lease(common_dir, tree=tree, base=base):
        receipt_path(common_dir, tree=tree, base=base).unlink(missing_ok=True)


@contextmanager
def publication(
    common_dir: Path, receipt: Mapping[str, Any], *, commit: str
) -> Generator[None]:
    """Admit ``commit``, whose tree is the tested tree, while its push runs.

    Two landings of equal trees on one base share a receipt path. The
    publisher writes the receipt it holds, and the lease keeps any other
    landing's write out until the pre-push hook has read it.
    """
    if receipt.get("status") not in ADMITTING:
        raise ValueError("only an admitting receipt can publish")
    tree, base = str(receipt["tree"]), str(receipt["base"])
    path = receipt_path(common_dir, tree=tree, base=base)
    commits = [*receipt["commits"]]
    if commit not in commits:
        commits.append(commit)
    with _receipt_lease(common_dir, tree=tree, base=base):
        _atomic_write(path, {**receipt, "commits": commits})
        yield


def _wrap(text: str) -> list[str]:
    return textwrap.wrap(
        text,
        width=MESSAGE_WIDTH,
        break_long_words=False,
        break_on_hyphens=False,
        subsequent_indent="  ",
    )


def _counts_text(counts: Mapping[str, int]) -> str:
    text = f"{counts['passed']} passed"
    if counts.get("failed"):
        text += f", {counts['failed']} failed"
    if counts.get("skipped"):
        text += f", {counts['skipped']} skipped"
    return text


def commit_message(subject: str, receipt: Mapping[str, Any]) -> str:
    """The landing commit's message: the subject, then text projected from the
    receipt alone. The commit-msg hook appends Change-Id after it."""
    subject = subject.strip()
    if not subject or "\n" in subject:
        raise ValueError("a landing subject is one non-empty line")
    gates = list(receipt["gates"])
    static = [gate for gate in gates if gate["phase"] == "static"]
    tried = [gate for gate in gates if gate["phase"] != "static"]
    action = (
        "compared" if receipt["status"] == ReceiptStatus.PASSED_ON_RED else "passed"
    )
    lines = [
        f"Landed by molt_dev.py land --fast: tree {str(receipt['tree'])[:12]} "
        f"{action} on base {str(receipt['base'])[:12]} (tested commit "
        f"{str(receipt['tested_commit'])[:12]}).",
        f"Static gates: {len(static)} passed.",
    ]
    if receipt["status"] == ReceiptStatus.FORCED:
        evidence = receipt["forced"]
        lines[0] = (
            f"Owner-authorized forced landing under {evidence['finding']} on {receipt['base']}. "
            f"Tested {receipt['tested_commit']} with tree {receipt['tree']}. "
            f"Normal refusal {evidence['reason']} ({evidence['prior_receipt_sha256']}). Revert attributed regressions through normal landing within one hour."
        )
        lines.append(
            f"Farm {evidence['farm_host']}, cell {evidence['cell']}. "
            f"Base failures {evidence['base_failed']}. Candidate failures {evidence['candidate_failed']}."
        )
    red = receipt.get("red")
    if receipt.get("status") == ReceiptStatus.PASSED_ON_RED and isinstance(
        red, Mapping
    ):
        candidate = list(red["candidate_failures"])
        lines.append(
            f"Landed on a red main with failures {red['change']}. "
            f"Verdict {str(red['verdict_commit'])[:12]} names "
            f"{len(red['base_failures'])} failure(s). This tree fails "
            f"{len(candidate)} of them and no other"
            + (f": {'; '.join(candidate)}." if candidate else ".")
        )
        lines.extend(red.get("diagnostic_changes", []))
        for citation in sorted(
            {
                f"{proof['finding']} ({proof['source']}, {proof['commit'][:12]})"
                for proof in red.get("retired", {}).values()
            }
        ):
            lines.append(f"Retired by owner under {citation}.")
    for gate in tried:
        counts = gate.get("counts")
        carried = gate.get("carried_from_base")
        lines.append(
            (f"Carried from base {str(carried)[:12]} " if carried else "Ran ")
            + str(gate["command"])
            + (f": {_counts_text(counts)}." if counts else ": exit 0.")
        )
        lines.extend(
            f"Flaky: {program} {result}."
            for program, result in (gate.get("passed_at_one_job") or {}).items()
        )
    # A fast landing pushes directly: no queue batch runs what it deferred, so
    # postsubmit on main is the only run left (HF-937).
    deferred_to_postsubmit = list(receipt["deferred_to_postsubmit"])
    lines.append(
        "Deferred to postsubmit: "
        + ("; ".join(deferred_to_postsubmit) if deferred_to_postsubmit else "none")
        + "."
    )
    lines += [
        f"{entry[:1].upper()}{entry[1:]}." for entry in receipt.get("deferred", ())
    ]
    left = len(list(receipt.get("postsubmit_only", ())))
    if left:
        lines.append(
            f"Left to postsubmit: {left} data-reader test file(s); "
            "presubmit ran the importers."
        )
    body = [wrapped for line in lines for wrapped in _wrap(line)]
    # A path is one token; it stays whole on its own line.
    body.append(f"Receipt: landing-receipts/{receipt['tree']}.{receipt['base']}.json")
    return subject + "\n\n" + "\n".join(body) + "\n"


# --------------------------------------------------------------------------
# The pre-push check
# --------------------------------------------------------------------------


def _git(
    arguments: Sequence[str], *, cwd: Path, stdin: str | None = None
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *arguments],
        cwd=cwd,
        input=stdin,
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=GIT_TIMEOUT_SECONDS,
        check=False,
    )


def _common_dir(cwd: Path) -> Path:
    result = _git(["rev-parse", "--git-common-dir"], cwd=cwd)
    if result.returncode:
        raise ValueError(
            f"cannot resolve the Git common directory: {result.stderr.strip()}"
        )
    common = Path(result.stdout.strip())
    return common if common.is_absolute() else (cwd / common).resolve()


def script_record_path(common_dir: Path, *, tree: str, base: str) -> Path:
    """The record `tools/land.sh` writes. ``retire_old`` ends it with the receipts."""
    return receipt_path(common_dir, tree=tree, base=base).with_suffix(".land.json")


def _script_landed(common_dir: Path, *, tree: str, base: str, commit: str) -> bool:
    """Whether `tools/land.sh` passed both its runs on this exact push."""
    path = script_record_path(common_dir, tree=tree, base=base)
    try:
        record = json.loads(path.read_text(encoding="utf-8"))
        return (record["tree"], record["base"], record["commit"]) == (
            tree,
            base,
            commit,
        ) and [run["exit"] for run in record["runs"]] == [0, 0]
    except (OSError, ValueError, KeyError, TypeError):
        return False


def push_refusals(lines: Iterable[str], *, cwd: Path) -> list[str]:
    """Why each main update in a pre-push stdin is refused; empty admits."""
    refusals: list[str] = []
    common_dir: Path | None = None
    for line in lines:
        fields = line.split()
        if not fields:
            continue
        if len(fields) != 4:
            refusals.append(f"malformed pre-push line: {line.strip()!r}")
            continue
        _local_ref, local, remote_ref, remote = fields
        if remote_ref != MAIN_REF:
            continue
        if set(local) == {"0"}:
            refusals.append("refused deleting main")
            continue
        if set(remote) == {"0"}:
            refusals.append(
                f"refused creating main at {local}: main must already exist"
            )
            continue
        tree = _git(["rev-parse", "--verify", "--quiet", f"{local}^{{tree}}"], cwd=cwd)
        if tree.returncode:
            refusals.append(f"refused main update to {local}: unknown commit")
            continue
        tree_id = tree.stdout.strip()
        # Every main update passes here, whichever tool wrote its receipt.
        try:
            refuse_donor_growth(remote, local, cwd=cwd)
        except ValueError as exc:
            refusals.append(f"refused main update to {local}: {exc}")
        if common_dir is None:
            common_dir = _common_dir(cwd)
        if _script_landed(common_dir, tree=tree_id, base=remote, commit=local):
            continue
        receipt = _read_receipt(
            receipt_path(common_dir, tree=tree_id, base=remote), ADMITTING
        )
        if (
            receipt is None
            or receipt.get("tree") != tree_id
            or receipt.get("base") != remote
        ):
            refusals.append(
                f"refused main update to {local}: no landing receipt for tree "
                f"{tree_id} on base {remote}"
            )
        elif local not in receipt.get("commits", ()):
            refusals.append(
                f"refused main update to {local}: the receipt for tree {tree_id} "
                f"on base {remote} does not list this commit"
            )
        elif receipt["status"] == ReceiptStatus.FORCED:
            try:
                evidence = receipt["forced"]
                tested = receipt["tested_commit"]
                grant = OwnerApproval.read(cwd, remote, tested, evidence["finding"])
                if any(evidence.get(k) != v for k, v in grant.record().items()):
                    raise ValueError("forced receipt does not match owner ruling")
                if evidence["prior_receipt_sha256"] != refusal_proof(
                    common_dir, tree=tree_id, base=remote, reason=grant.reason
                ):
                    raise ValueError("normal refusal changed")
                shape = _git(["rev-parse", f"{local}^@", f"{tested}^{{tree}}"], cwd=cwd)
                if shape.returncode or shape.stdout.splitlines() != [tested, tree_id]:
                    raise ValueError(
                        "forced push requires the tested candidate's landing commit"
                    )
            except (OSError, ValueError, TypeError, KeyError) as exc:
                refusals.append(f"refused forced landing: {exc}")
    return refusals


REVIEW_STORE = Path("molt") / "landing-reviews"
REVIEW_VERDICTS = ("LAND", "LAND WITH NAMED OPEN DEFECTS")
COMPILER_PATHS = ("runtime", "src/molt", ":(exclude)*generated*")


def compiler_patch_id(base: str, head: str, *, cwd: Path) -> str | None:
    """Identify a landing's compiler change by content, across rebases.

    None means the landing changes no compiler source.
    """
    diff = _git(["diff", base, head, "--", *COMPILER_PATHS], cwd=cwd)
    if diff.returncode != 0:
        raise ValueError(f"cannot read the compiler change: {diff.stderr.strip()}")
    if not diff.stdout:
        return None
    ident = _git(["patch-id", "--stable"], cwd=cwd, stdin=diff.stdout)
    fields = ident.stdout.split()
    if ident.returncode != 0 or not fields or not _OBJECT_ID.fullmatch(fields[0]):
        raise ValueError("cannot identify the compiler change")
    return fields[0]


DONOR_PATHS = ("src/molt/frontend", "src/molt/compiler_analysis")
GENERATOR_MANIFEST = "tools/generator_manifest.toml"


class DonorGrowth(ValueError):
    """The change adds a line to the frozen Python front end."""


def _manifest_outputs(commit: str, *, cwd: Path, trusted: bool) -> set[str]:
    """Checked generator outputs under the donor paths in one commit's manifest.

    The base is main and is trusted: a manifest that cannot be read there
    stops the check. The head is the candidate: one that cannot be read
    excepts nothing. A commit with no manifest has no generated file.
    """
    # generator_io costs 1 ms to import. tools.generators costs 329 ms.
    from tools.generator_io import row_compared_by_check

    donor = tuple(f"{path}/" for path in DONOR_PATHS)
    try:
        listed = _git(["ls-tree", commit, "--", GENERATOR_MANIFEST], cwd=cwd)
        if listed.returncode != 0:
            raise ValueError(listed.stderr.strip())
        if not listed.stdout.strip():
            return set()
        shown = _git(["show", f"{commit}:{GENERATOR_MANIFEST}"], cwd=cwd)
        if shown.returncode != 0:
            raise ValueError(shown.stderr.strip())
        return {
            output
            for row in tomllib.loads(shown.stdout).get("generator", ())
            if row_compared_by_check(row)
            for output in row.get("outputs", ())
            if output.startswith(donor)
        }
    except (AttributeError, TypeError, ValueError) as exc:
        if trusted:
            raise ValueError(f"cannot read the generator manifest: {exc}") from exc
        return set()


def _generated_donor_paths(base: str, head: str, *, cwd: Path) -> list[str]:
    """The generated files under the donor paths that both manifests list.

    The base is main, so a change cannot widen its own exception. The head
    must still list the file in a row that the generator check compares, so
    a hand edit cannot hide in one.
    """
    return sorted(
        _manifest_outputs(base, cwd=cwd, trusted=True)
        & _manifest_outputs(head, cwd=cwd, trusted=False)
    )


def refuse_donor_growth(base: str, head: str, *, cwd: Path) -> None:
    """Refuse a landing that adds a line to the frozen Python front end.

    The Rust path is the only compile path being built. The Python front end
    is donor text until the switch deletes it: lines may leave it, none enter.
    """
    generated = [
        f":(exclude,literal){path}"
        for path in _generated_donor_paths(base, head, cwd=cwd)
    ]
    stat = _git(
        ["diff", "--numstat", base, head, "--", *DONOR_PATHS, *generated], cwd=cwd
    )
    if stat.returncode != 0:
        raise ValueError(f"cannot read the donor change: {stat.stderr.strip()}")
    grown = [
        f"{path} (+{added})"
        for added, _removed, path in (
            line.split("\t", 2) for line in stat.stdout.splitlines()
        )
        if added != "0"
    ]
    if grown:
        raise DonorGrowth(
            "the Python front end is frozen donor text and takes no new line: "
            + ", ".join(grown)
            + "; change the Rust producer instead"
        )


def review_path(common_dir: Path, patch: str) -> Path:
    if not _OBJECT_ID.fullmatch(patch):
        raise ValueError(f"review patch must be a full object id: {patch!r}")
    return common_dir / REVIEW_STORE / f"{patch}.json"


def record_review(
    common_dir: Path, *, patch: str, verdict: str, reviewer: str, report: str
) -> Path:
    """Store an independent reviewer's verdict on one compiler change."""
    if verdict not in REVIEW_VERDICTS:
        raise ValueError(f"only {REVIEW_VERDICTS} admit a landing, not {verdict!r}")
    if not reviewer.strip() or not report.strip():
        raise ValueError("a review names its reviewer and carries its report")
    path = review_path(common_dir, patch)
    path.parent.mkdir(parents=True, exist_ok=True)
    body = {
        "patch": patch,
        "verdict": verdict,
        "reviewer": reviewer.strip(),
        "report_sha256": hashlib.sha256(report.encode("utf-8")).hexdigest(),
        "report": report,
    }
    with tempfile.NamedTemporaryFile(
        "w", dir=path.parent, delete=False, encoding="utf-8"
    ) as handle:
        json.dump(body, handle, indent=2, sort_keys=True)
        handle.write("\n")
    os.replace(handle.name, path)
    return path


def require_review(common_dir: Path, base: str, head: str, *, cwd: Path) -> str | None:
    """Refuse a compiler change that no independent reviewer admitted."""
    patch = compiler_patch_id(base, head, cwd=cwd)
    if patch is None:
        return None
    path = review_path(common_dir, patch)
    try:
        body = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        raise ValueError(
            f"compiler change {patch[:12]} has no independent review; record one "
            "with `python -B tools/landing_receipt.py review`"
        ) from None
    if body.get("patch") != patch or body.get("verdict") not in REVIEW_VERDICTS:
        raise ValueError(
            f"review {path.name} does not admit compiler change {patch[:12]}"
        )
    return patch


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    sub = parser.add_subparsers(dest="command", required=True)
    check = sub.add_parser(
        "check-push", help="pre-push: refuse a main update without a landing receipt"
    )
    check.add_argument("remote_name", nargs="?")
    check.add_argument("remote_url", nargs="?")
    review = sub.add_parser(
        "review", help="record an independent review of a lane's compiler change"
    )
    review.add_argument("--repo", type=Path, default=Path.cwd())
    review.add_argument("--base", required=True)
    review.add_argument("--head", required=True)
    review.add_argument("--verdict", required=True, choices=REVIEW_VERDICTS)
    review.add_argument("--reviewer", required=True)
    review.add_argument("--report", type=Path, required=True)
    args = parser.parse_args(argv)
    if args.command == "review":
        cwd = args.repo.resolve()
        common = _git(["rev-parse", "--git-common-dir"], cwd=cwd).stdout.strip()
        patch = compiler_patch_id(args.base, args.head, cwd=cwd)
        if patch is None:
            print("review: this change touches no compiler source", file=sys.stderr)
            return 1
        path = record_review(
            (cwd / common).resolve(),
            patch=patch,
            verdict=args.verdict,
            reviewer=args.reviewer,
            report=args.report.read_text(encoding="utf-8"),
        )
        print(path)
        return 0
    if args.command == "check-push":
        try:
            refusals = push_refusals(sys.stdin, cwd=Path.cwd())
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            refusals = [f"refused: the landing receipt check failed: {exc}"]
        for refusal in refusals:
            print(f"pre-push: {refusal}", file=sys.stderr)
        if refusals:
            print(
                "pre-push: land through `python -B tools/molt_dev.py land --fast "
                "--repo <lane checkout> --subject <text>` (docs/design/"
                "landing_queue.md, section 9)",
                file=sys.stderr,
            )
            return 1
        return 0
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
