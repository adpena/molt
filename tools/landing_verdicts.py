"""The terminal decision shared by fast landing and queue publication.

An observation belongs to one execution cell. Only the executor can say
whether a test ran to completion. Receipt admission separately checks the
set relation before publication.
"""

from __future__ import annotations

import hashlib
import json
import platform
from collections.abc import Iterable, Sequence
from dataclasses import asdict, dataclass
from enum import StrEnum
from pathlib import Path
from typing import TYPE_CHECKING

from tools.molt_dev_policy import (
    FailureKind,
    LandingMode,
    MainFailure,
    SelectedGate,
    _red_gate_execution,
)

if TYPE_CHECKING:
    from tools.molt_dev_queue import RedVerdict


class Outcome(StrEnum):
    LANDED = "landed"
    UNCHANGED = "unchanged"
    REFUSED = "refused"
    UNDECIDED = "undecided"


@dataclass(frozen=True, slots=True)
class GateTimeout:
    """A base obligation. Even an identical timeout supplies no candidate result."""

    timed_out: tuple[str, ...]
    other_failed: tuple[str, ...]

    def __post_init__(self) -> None:
        if not self.timed_out or not all(
            isinstance(name, str) and name
            for name in (*self.timed_out, *self.other_failed)
        ):
            raise ValueError("a timeout must name the affected programs")


@dataclass(frozen=True, slots=True)
class FailureId:
    kind: FailureKind
    subject: str
    cell: str
    observation: str | GateTimeout

    def receipt_key(self) -> str:
        return json.dumps(
            [
                self.kind,
                self.subject,
                self.cell,
                asdict(self.observation)
                if isinstance(self.observation, GateTimeout)
                else self.observation,
            ],
            separators=(",", ":"),
        )


@dataclass(frozen=True, slots=True)
class Decision:
    outcome: Outcome
    detail: str = ""
    red: dict[str, object] | None = None


@dataclass(frozen=True, slots=True)
class Unit:
    gate: SelectedGate
    cell: str
    failures: frozenset[FailureId]
    passed_tests: frozenset[str]

    def covers(self, failure: FailureId) -> bool:
        if self.cell != failure.cell:
            return False
        if isinstance(failure.observation, GateTimeout):
            return (
                not self.failures
                and self.gate.differential
                and failure.subject == gate_key(self.gate)
                and self.passed_tests.issuperset(failure.observation.timed_out)
                and self.passed_tests.issuperset(failure.observation.other_failed)
            )
        if failure in self.failures:
            return True
        if failure.kind is FailureKind.TEST:
            return failure.subject in self.passed_tests
        return not self.failures and failure.subject == gate_key(self.gate)


def gate_key(gate: SelectedGate) -> str:
    return json.dumps(
        _red_gate_execution(gate).record(), sort_keys=True, separators=(",", ":")
    )


def _identity(failure: MainFailure) -> tuple[FailureKind, str]:
    return failure.kind, gate_key(failure.gate) if failure.gate else failure.name


def decide(
    *,
    base: str,
    verdict: RedVerdict | None,
    failed: Sequence[SelectedGate],
    uncovered: Sequence[MainFailure],
    observations: Iterable[Unit],
    incomplete: bool = False,
) -> Decision:
    """Apply the strict reduction transition to a completed selection.

    A historical report may require replay but cannot excuse a failure.
    A removed, deselected or skipped test supplies no passing observation.
    """
    if incomplete:
        return Decision(Outcome.UNDECIDED, "the selected run is incomplete")
    if not failed:
        if uncovered:
            return Decision(
                Outcome.UNDECIDED,
                "unproved red obligations: " + ", ".join(f.name for f in uncovered),
            )
        if verdict is not None and verdict.commit == base:
            timeouts = tuple(
                f
                for f in verdict.observations
                if isinstance(f.observation, GateTimeout)
            )
            if timeouts:
                units = tuple(observations)
                if not all(any(unit.covers(f) for unit in units) for f in timeouts):
                    return Decision(
                        Outcome.UNDECIDED,
                        "missing a same-cell pass for a timed-out gate",
                    )
        return Decision(Outcome.LANDED)
    if any(gate.static for gate in failed):
        return Decision(Outcome.REFUSED, "a static check failed")
    if verdict is None or verdict.commit != base or not verdict.observations:
        return Decision(
            Outcome.UNDECIDED, "no complete failure observations on the exact base"
        )
    before = frozenset(verdict.observations)
    expected = {_identity(f) for f in verdict.failures}
    if (
        expected != {(f.kind, f.subject) for f in before}
        or not {_identity(f) for f in uncovered} <= expected
    ):
        return Decision(
            Outcome.UNDECIDED, "base observations do not cover its failures"
        )
    units = tuple(observations)
    reported = {unit.gate for unit in units if unit.failures}
    if reported != set(failed):
        return Decision(Outcome.UNDECIDED, "failed gates lack complete observations")
    remaining = frozenset(f for unit in units for f in unit.failures)
    if any(isinstance(f.observation, GateTimeout) for f in remaining):
        return Decision(
            Outcome.UNDECIDED, "a candidate timeout cannot match a base failure"
        )
    if remaining - before:
        return Decision(
            Outcome.REFUSED, "candidate adds a failure or changes its observation"
        )
    if not all(any(unit.covers(f) for unit in units) for f in before):
        return Decision(
            Outcome.UNDECIDED, "missing a result on a red obligation's own cell"
        )
    if not remaining < before:
        return Decision(
            Outcome.UNCHANGED, "candidate leaves every base failure unresolved"
        )
    return Decision(
        Outcome.LANDED,
        red={
            "verdict_commit": base,
            "base_failures": sorted(f.receipt_key() for f in before),
            "candidate_failures": sorted(f.receipt_key() for f in remaining),
        },
    )


def _digest(parts: Iterable[str], repo: Path, output: Path) -> str:
    """Frame observations before hashing. Only run directories vary by host."""
    digest = hashlib.sha256()
    for part in parts:
        data = (
            part.replace(str(repo), "<repo>")
            .replace(str(output), "<output>")
            .encode("utf-8", "surrogateescape")
        )
        digest.update(len(data).to_bytes(8, "big"))
        digest.update(data)
    return digest.hexdigest()


def record_unit(
    gate: SelectedGate,
    ordinal: int,
    directory: Path,
    *,
    repo: Path,
    output: Path,
    commit: str,
    passed: bool,
    returncode: int,
    pytest: bool,
    mode: LandingMode,
) -> None:
    """Bind the executor to the closed attempt alongside its existing streams."""
    from molt.file_publication import atomic_write_bytes
    from molt.native_target import resolve_native_target_spec
    from molt.pytest_junit import PytestOutcome, junit_results
    from tools.molt_dev_gates import gate_logs, junit_path

    name = f"gate-{ordinal:03d}"
    cell = json.dumps(
        [
            resolve_native_target_spec(None).triple,
            platform.python_version(),
            gate.backend_profile,
        ]
    )
    failures: list[tuple[str, str | dict[str, object]]] = []
    called: list[str] = []
    if pytest:
        report = junit_path(directory, ordinal)
        try:
            results = junit_results(report, require_complete=True)
        except ValueError:
            return
        for node, result in results.items():
            if result.outcome is PytestOutcome.PASSED:
                called.append(node)
            elif result.outcome is PytestOutcome.FAILED:
                if (call := result.failure) is None:
                    return
                failures.append(
                    (
                        node,
                        _digest(("call", call.message, call.traceback), repo, output),
                    )
                )
    elif gate.differential:
        # Only a closed postsubmit attempt can create this obligation.
        # An unsuccessful candidate never supplies a comparable observation.
        if not passed and mode is not LandingMode.POSTSUBMIT:
            return
        from tools.compat import diff_results

        path = gate_logs(gate, directory / f"{name}.stdout.log")["results.jsonl"]
        try:
            outcomes = diff_results.outcomes(diff_results.load_rows(path))
        except ValueError:
            return
        if not outcomes or any(
            result.status == "errors"
            or result.reason in {"resources", "infrastructure", "no_oracle"}
            for result in outcomes.values()
        ):
            return
        failed = {
            case for case, result in outcomes.items() if result.status == "failed"
        }
        if passed:
            if failed:
                return
            called = sorted(
                case for case, result in outcomes.items() if result.status == "passed"
            )
        else:
            expired = {case for case in failed if outcomes[case].reason == "timeout"}
            if not expired:
                return
            timeout = GateTimeout(
                tuple(sorted(expired)), tuple(sorted(failed - expired))
            )
            failures.append((gate_key(gate), asdict(timeout)))
    elif not passed:
        try:
            streams = [
                (directory / f"{name}.{suffix}.log")
                .read_bytes()
                .decode("utf-8", "surrogateescape")
                for suffix in ("stdout", "stderr")
            ]
        except OSError:
            return
        if not any(streams):
            return
        failures.append((gate_key(gate), _digest(streams, repo, output)))
    if bool(failures) == passed or returncode != (0 if passed else 1):
        return
    record = {
        "commit": commit,
        "gate": gate.record(),
        "cell": cell,
        "kind": FailureKind.TEST if pytest else FailureKind.GATE,
        "failed": failures,
        "passed": called,
    }
    atomic_write_bytes(
        directory / f"{name}.failure-units.json",
        json.dumps(record, sort_keys=True).encode(),
    )


def recorded_units(output: Path, commit: str) -> Iterable[Unit]:
    """Use only this run's attempts, including its farm and local shares."""
    from tools.molt_dev_gates import gate_evidence_directories

    for directory in gate_evidence_directories(output):
        for path in directory.glob("gate-*.failure-units.json"):
            record = json.loads(path.read_bytes())
            if record["commit"] != commit:
                continue
            gate = SelectedGate.from_record(record["gate"])
            cell = record["cell"]
            kind = FailureKind(record["kind"])
            yield Unit(
                gate,
                cell,
                frozenset(
                    FailureId(
                        kind,
                        subject,
                        cell,
                        GateTimeout(
                            tuple(observation["timed_out"]),
                            tuple(observation["other_failed"]),
                        )
                        if isinstance(observation, dict)
                        else observation,
                    )
                    for subject, observation in record["failed"]
                ),
                frozenset(record["passed"]),
            )


def base_observations(
    output: Path, commit: str, failures: Sequence[MainFailure]
) -> tuple[FailureId, ...]:
    expected = {_identity(f) for f in failures}
    return tuple(
        dict.fromkeys(
            item
            for unit in recorded_units(output, commit)
            for item in unit.failures
            if (item.kind, item.subject) in expected
        )
    )
