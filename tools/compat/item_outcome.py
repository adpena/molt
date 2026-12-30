"""The outcome of one Nightly item, as every per-test result reader returns it.

Differential (`tools/compat/diff_results.py`) and regrtest
(`tools/compat/regrtest_results.py`) children append one row per test as each
finishes, so a killed shard keeps what it finished. Each reader turns its own
row schema into these outcomes; the shard runner applies one policy to both.
"""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import asdict, dataclass
from typing import Literal, get_args

ItemStatus = Literal["passed", "failed", "errors", "skipped", "not_run"]
ITEM_STATUSES: tuple[ItemStatus, ...] = get_args(ItemStatus)


@dataclass(frozen=True, slots=True)
class FirstRun:
    """What a differential program did at ``jobs`` jobs, before it ran again
    at one job (``tests/molt_diff.py``)."""

    status: str
    reason: str
    jobs: int

    @classmethod
    def from_row(cls, row: Mapping[str, object]) -> FirstRun:
        status, reason, jobs = (row.get(name) for name in ("status", "reason", "jobs"))
        if (
            not isinstance(status, str)
            or not isinstance(reason, str)
            or type(jobs) is not int
        ):
            raise ValueError(f"invalid first run: {row}")
        return cls(status, reason, jobs)

    def row(self) -> dict[str, object]:
        return asdict(self)

    def passed_at_one_job(self) -> str:
        return f"failed at {self.jobs} jobs ({self.reason}), passed at one job"


@dataclass(frozen=True, slots=True)
class ItemOutcome:
    """One test: its shard status, why it did not pass, and how long it took."""

    status: ItemStatus
    reason: str  # "" for a pass; otherwise the failure, skip or admission class
    detail: str
    duration_s: float | None  # None exactly when the test did not run
    # The result that this outcome, of a run at one job, replaced.
    first_run: FirstRun | None = None
