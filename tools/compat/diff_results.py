"""The one reader of molt_diff's per-test result log.

With ``MOLT_DIFF_RESULTS_JSONL`` set, ``tests/molt_diff.py`` appends one
``record_type: "test"`` row per test as it finishes, and one
``record_type: "backend"`` row per backend, from every worker process. The log
therefore survives a killed run. Consumers parse rows here and apply their own
policy to them.
"""

from __future__ import annotations

from collections.abc import Iterable, Mapping
from pathlib import Path
from typing import Any

from molt.exact_json import ExactJsonError, loads_exact
from tools.compat.item_outcome import FirstRun, ItemOutcome, ItemStatus

RESULTS_ENV = "MOLT_DIFF_RESULTS_JSONL"
_DETAIL_CHARS = 160


def load_rows(path: Path) -> tuple[Mapping[str, Any], ...]:
    """The rows of a result log, in write order; any malformed line fails.

    A program has a second run only where the gate turned that on
    (``RERUN_ENV``). Its rows here are those of the run that decided, and the
    file keeps both. The writer says which run decided (``decides``).
    """
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except (OSError, UnicodeError) as exc:
        raise ValueError(f"differential result log is unreadable: {exc}") from exc
    rows: list[Mapping[str, Any]] = []
    undecided: set[str] = set()
    for line_number, line in enumerate(lines, 1):
        if not line.strip():
            continue
        try:
            row = loads_exact(line)
        except (ValueError, ExactJsonError) as exc:
            raise ValueError(
                f"differential result line {line_number} is invalid: {exc}"
            ) from exc
        if not isinstance(row, Mapping):
            raise ValueError(f"differential result line {line_number} is not an object")
        if row.get("record_type") == "test" and row.get("first_run") is not None:
            if row.get("decides") is True:
                rows = [old for old in rows if old.get("file") != row["file"]]
            else:
                undecided.add(row["file"])
        # A program's test row precedes its backend rows.
        if row.get("file") not in undecided:
            rows.append(row)
    return tuple(rows)


# The presubmit differential gate sets this to its own deadline in seconds.
# Only then does a mismatched program run once more, at one job.
RERUN_ENV = "MOLT_DIFF_RERUN_WITHIN_S"
# CPython and Molt both ended by themselves, and their results differ. Nothing
# else has this reason, so nothing else runs again.
MISMATCH = "mismatch"
# A memory guard inside the run stopped the program.
RESOURCES = "resources"


def decides(status: object, reason: str | None) -> bool:
    """Whether the run at one job replaces the first result: it compared the two."""
    return status == "pass" or (
        status == "fail" and reason not in {"timeout", "infrastructure", RESOURCES}
    )


def failure_reason(test: Mapping[str, Any], backends: list[Mapping[str, Any]]) -> str:
    tag = test.get("reason_tag")
    if tag == "no_oracle":
        # molt_diff gives this tag to a CPython timeout and to a CPython run
        # that finished with exit 1 where the test compares no error text. It
        # hashes the oracle's output only after the oracle finished, so the
        # hash tells the two apart: the second is the program's own failure.
        finished = test.get("cpython_returncode") == 1 and isinstance(
            test.get("cpython_stdout_sha256"), str
        )
        return "oracle_exit" if finished else "no_oracle"
    if tag == "xpass":
        return tag
    if tag == "timeout" or any(row.get("timed_out") for row in backends):
        return "timeout"
    if tag in {"infrastructure_error", "guard_interrupted"}:
        return "infrastructure"
    if test.get("resolved_status") == "oom" or any(
        row.get("resource_failure") or row.get("rss_limit_exceeded") for row in backends
    ):
        return RESOURCES
    if any(row.get("build_failed") for row in backends):
        return "build"
    if isinstance(tag, str):
        # Two backends that disagree, or a pinned outcome that did not hold.
        return tag
    if any(
        row.get("exit_signal") is not None
        and row["exit_signal"] != test.get("cpython_exit_signal")
        for row in backends
    ):
        # Load does not crash a correct program. One that crashes at some jobs
        # only has a race, and a run at one job would hide it.
        return "crash"
    return MISMATCH if test.get("resolved_status") == "fail" else "unavailable"


def outcomes(rows: Iterable[Mapping[str, Any]]) -> dict[str, ItemOutcome]:
    """Each finished test's outcome, keyed by its repo-relative path."""
    tests: dict[str, Mapping[str, Any]] = {}
    backends: dict[str, list[Mapping[str, Any]]] = {}
    for row in rows:
        path = row.get("file")
        if not isinstance(path, str):
            raise ValueError("differential result row has no file")
        if row.get("record_type") == "backend":
            backends.setdefault(path, []).append(row)
        elif row.get("record_type") == "test":
            tests[path] = row
        else:
            raise ValueError(f"differential result row has an unknown type: {path}")
    result: dict[str, ItemOutcome] = {}
    for path, test in tests.items():
        rows_for_test = backends.get(path, [])
        resolved = test.get("resolved_status")
        duration = test.get("duration_s")
        if isinstance(duration, bool) or not isinstance(duration, (int, float)):
            duration = None
        detail = next(
            (
                str(row["detail"])[:_DETAIL_CHARS]
                for row in rows_for_test
                if row.get("detail")
            ),
            "",
        )
        status: ItemStatus
        if resolved == "pass":
            status, reason = "passed", ""
        elif resolved == "skip":
            status, reason = "skipped", str(test.get("exclusion_reason") or "skip")
        elif resolved == "fail":
            status, reason = "failed", failure_reason(test, rows_for_test)
        else:
            status, reason = "errors", failure_reason(test, rows_for_test)
        first = test.get("first_run")
        result[path] = ItemOutcome(
            status,
            reason,
            detail,
            duration,
            None if first is None else FirstRun.from_row(first),
        )
    return result
