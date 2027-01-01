"""The terminal decision shared by fast landing and queue publication.

An observation belongs to one execution cell. Only the executor can say
whether a test ran to completion. Receipt admission separately checks the
set relation before publication.
"""

from __future__ import annotations

import ast
import hashlib
import json
import os
import platform
import re
import subprocess
from contextlib import contextmanager
from collections.abc import (
    Callable,
    Collection,
    Generator,
    Iterable,
    Iterator,
    Mapping,
    Sequence,
)
from dataclasses import asdict, dataclass, replace
from enum import StrEnum
from pathlib import Path, PurePosixPath
from typing import TYPE_CHECKING

from tools.driver_errors import DriverError
from tools.landing_receipt import FailureChange
from tools.molt_dev_policy import (
    FailureKind,
    LandingMode,
    MainFailure,
    PytestGrant,
    SelectedGate,
    _red_gate_execution,
    collect_red_tests,
)
from tools.molt_dev_try_run import TryPhase

if TYPE_CHECKING:
    from molt.file_locks import _FileLockHandle
    from tools.finding_status import RetiredTest
    from tools.landing_receipt import OwnerApproval
    from tools.molt_dev import Git
    from tools.molt_dev_queue import RedVerdict
    from tools.molt_dev_precheck import GateRun, PrecheckResult, Replay
    from tools.molt_dev_try_run import TryRunClock


class Outcome(StrEnum):
    LANDED = "landed"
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
class GateMemoryStop:
    """A gate exceeded its grant alone, and has passed within that grant before.

    ``replay_peak_bytes`` is the stop that decided. A gate that ran alone with
    one worker from the start has no other stop, so both peaks are that one."""

    first_peak_bytes: int
    replay_peak_bytes: int
    requires_cases: bool

    def __post_init__(self) -> None:
        if not isinstance(self.requires_cases, bool) or any(
            type(peak) is not int or peak <= 0
            for peak in (self.first_peak_bytes, self.replay_peak_bytes)
        ):
            raise ValueError("a memory stop requires both measured peaks")


ResourceObservation = GateTimeout | GateMemoryStop


@dataclass(frozen=True, slots=True)
class CargoFailure:
    rust_test: str


@dataclass(frozen=True, slots=True)
class ProgramFailure:
    """One program that a closed differential run reports as not matching CPython."""

    program: str


@dataclass(frozen=True, slots=True)
class Uncollected:
    """A test file, or a class of one, that pytest could not collect.

    None of its tests ran, so none of them passed, failed or was lost."""

    uncollected: str


Observation = (
    str | ResourceObservation | CargoFailure | ProgramFailure | Uncollected | None
)


class Unobserved(StrEnum):
    """Why a gate that ran left no observation that both arms can state."""

    OPEN = "its processes or its output did not close"
    COLLECTION = "its tests did not collect, and pytest named no file"
    REPORT = "its test report is missing or incomplete"
    PROGRAM = "a program ended without a comparison"
    CHANGED_PROGRAM = "a changed program is red, and it can be red for a new reason"
    OUTPUT = "it printed nothing"
    CONTRADICTION = "its exit code and its results disagree"


@dataclass(frozen=True, slots=True)
class FailureId:
    kind: FailureKind
    subject: str
    cell: str
    # None records a collected node whose setup failed before any call.
    observation: Observation

    def identity(
        self,
    ) -> tuple[FailureKind, str, str, Observation]:
        """A closed pytest call is red by node and cell, independent of its traceback."""
        return (
            self.kind,
            self.subject,
            self.cell,
            None if self.kind is FailureKind.TEST else self.observation,
        )

    def receipt_key(self) -> str:
        kind, subject, cell, evidence = self.identity()
        return json.dumps(
            [
                kind,
                subject,
                cell,
                asdict(evidence)
                if isinstance(
                    evidence,
                    ResourceObservation | CargoFailure | ProgramFailure | Uncollected,
                )
                else evidence,
            ],
            separators=(",", ":"),
        )


@dataclass(frozen=True, slots=True)
class Decision:
    outcome: Outcome
    detail: str = ""
    red: dict[str, object] | None = None
    forced: dict[str, object] | None = None
    exhausted_budget: bool = False


def _incomplete_execution(failures: Iterable[FailureId]) -> Decision | None:
    for failure in failures:
        if failure.observation is None:
            return Decision(
                Outcome.UNDECIDED, f"pytest setup failed: {failure.subject}"
            )
        if isinstance(failure.observation, ResourceObservation):
            return Decision(
                Outcome.UNDECIDED,
                "a candidate resource stop cannot match a base failure",
            )
    return None


@dataclass(frozen=True, slots=True)
class Unit:
    gate: SelectedGate
    cell: str
    failures: frozenset[FailureId]
    passed_tests: frozenset[str]
    pytest_grant: PytestGrant | None = None
    skipped_tests: frozenset[str] = frozenset()

    def covers(self, failure: FailureId) -> bool:
        if self.cell != failure.cell:
            return False
        observation = failure.observation
        if isinstance(observation, ResourceObservation):
            if self.failures or failure.subject != gate_key(self.gate):
                return False
            if isinstance(observation, GateMemoryStop):
                return not observation.requires_cases or bool(self.passed_tests)
            return (
                self.gate.differential
                and self.passed_tests.issuperset(observation.timed_out)
                and self.passed_tests.issuperset(observation.other_failed)
            )
        if observation is None:
            return failure.subject in self.passed_tests
        if any(
            f.observation is not None and f.identity() == failure.identity()
            for f in self.failures
        ):
            return True
        if isinstance(observation, Uncollected):
            # Any result of one of its tests shows that it collects here.
            return any(
                node.startswith(f"{observation.uncollected}::")
                for node in (
                    *self.passed_tests,
                    *self.skipped_tests,
                    *(f.subject for f in self.failures),
                )
            )
        if isinstance(observation, CargoFailure):
            return (
                failure.subject == gate_key(self.gate)
                and observation.rust_test in self.passed_tests
            )
        if isinstance(observation, ProgramFailure):
            return (
                failure.subject == gate_key(self.gate)
                and observation.program in self.passed_tests
            )
        if failure.kind is FailureKind.TEST:
            return failure.subject in self.passed_tests
        return not self.failures and failure.subject == gate_key(self.gate)


def gate_key(gate: SelectedGate) -> str:
    return json.dumps(
        _red_gate_execution(gate).record(), sort_keys=True, separators=(",", ":")
    )


def _identity(failure: MainFailure) -> tuple[FailureKind, str]:
    return failure.kind, gate_key(failure.gate) if failure.gate else failure.name


@dataclass(frozen=True, slots=True)
class Retirement:
    """The prior owner ruling and the commit that removed the exact test."""

    finding: str
    source: str
    commit: str
    replacement: str | None = None
    mechanism: str | None = None


def _owner_rulings(
    git: Git, commit: str
) -> dict[str, tuple[str, tuple[RetiredTest, ...]]]:
    from tools.finding_status import LEDGER_PATH, project

    result = git._run(["show", f"{commit}:{LEDGER_PATH}"], check=False)
    if result.returncode:
        return {}
    ledger = project(result.stdout)
    if ledger.problems:
        return {}
    return {
        row.key: (result.stdout.splitlines()[row.line - 1], row.retired_by_owner)
        for row in ledger.rows
        if row.retired_by_owner
    }


class RetirementRefusal(StrEnum):
    NO_ROW = "no retired-test row on the base"
    CHANGED_ROW = "retired-test row changed between base and head"
    NO_COMMIT = "no non-merge commit citing the row is the only change to the file"
    AMBIGUOUS = "conflicting retirement proofs"
    NO_REASON = "row lacks an approved deletion or rename reason"
    BROKEN = "file did not collect"
    NOT_COMPARED = "NOT COMPARED: case still collects without a result on the original command and cell"
    REPLACEMENT = "replacement did not pass on the original command and cell"


def absent_tests(
    git: Git,
    base: str,
    head: str,
    verdict: RedVerdict | None,
    *,
    missing_passes: frozenset[str] = frozenset(),
) -> dict[str, Retirement | RetirementRefusal]:
    """Return a proof or a reason for each absence and each lost pass."""
    if verdict is None or verdict.commit != base:
        return {}
    names = {f.name for f in verdict.failures if f.kind is FailureKind.TEST}
    names.update(missing_passes)
    collected = collect_red_tests(git, head, sorted(names))
    absent = collected.absent
    outcomes: dict[str, Retirement | RetirementRefusal] = {
        name: RetirementRefusal.BROKEN
        if name.partition("::")[0] in collected.broken
        else RetirementRefusal.NOT_COMPARED
        for name in missing_passes - absent
    }
    outcomes.update(_row_proofs(git, base, head, absent))
    return outcomes


def _keeps_tests(git: Git, base: str, head: str, path: str) -> bool:
    """Whether ``head`` still defines each test that ``path`` defines at ``base``.

    It reads definitions, so it does not see a dropped parameter case, a new
    skip mark, or an inherited or imported test."""

    def defined(commit: str) -> set[str] | None:
        source = git._run(["show", f"{commit}:{path}"], check=False)
        if source.returncode:
            return None
        try:
            tree = ast.parse(source.stdout)
        except (SyntaxError, ValueError):
            return None
        names: set[str] = set()
        scopes: list[tuple[str, ast.AST]] = [("", tree)]
        while scopes:
            prefix, scope = scopes.pop()
            for node in ast.iter_child_nodes(scope):
                if isinstance(node, ast.ClassDef):
                    scopes.append((f"{prefix}{node.name}::", node))
                elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    if node.name.startswith("test"):
                        names.add(prefix + node.name)
                else:
                    scopes.append((prefix, node))
        return names

    before, after = defined(base), defined(head)
    return before is not None and after is not None and before <= after


def _row_proofs(
    git: Git, base: str, head: str, absent: Collection[str]
) -> dict[str, Retirement | RetirementRefusal]:
    """Prove each absent row node by its unchanged base row and the one
    non-merge commit that cites the row and alone changes the node's file."""
    outcomes: dict[str, Retirement | RetirementRefusal] = dict.fromkeys(
        absent, RetirementRefusal.NO_ROW
    )
    if not absent:
        return outcomes
    current = _owner_rulings(git, head)
    rulings: dict[str, list[RetiredTest]] = {}
    for key, row in _owner_rulings(git, base).items():
        for case in row[1]:
            if case.node not in absent:
                continue
            if current.get(key) == row:
                rulings.setdefault(key, []).append(case)
                outcomes[case.node] = RetirementRefusal.NO_COMMIT
            elif outcomes[case.node] == RetirementRefusal.NO_ROW:
                outcomes[case.node] = RetirementRefusal.CHANGED_ROW
    if not rulings:
        return outcomes
    history = git._run(
        [
            "log",
            "--no-merges",
            "--format=%H%x09%(trailers:key=Retires,valueonly,separator=%x2C)",
            f"{base}..{head}",
        ]
    )
    for line in history.stdout.splitlines():
        commit, _, cited = line.partition("\t")
        for key in cited.split(","):
            ids = rulings.get(key, [])
            if not ids:
                continue

            def changed(left: str, right: str) -> set[str]:
                return set(
                    git._run(
                        ["diff", "--name-only", "--no-renames", "-z", left, right, "--"]
                    ).stdout.split("\0")
                )

            parent = f"{commit}^"
            removed_here = (
                changed(parent, commit) - changed(base, parent) - changed(commit, head)
            )
            for case in ids:
                path = case.node.partition("::")[0]
                if path in removed_here:
                    if isinstance(outcomes[case.node], Retirement):
                        outcomes.update(
                            dict.fromkeys(absent, RetirementRefusal.AMBIGUOUS)
                        )
                        return outcomes
                    outcomes[case.node] = Retirement(
                        key, path, commit, case.replacement, case.mechanism
                    )
    return outcomes


def _rust_package(git: Git, commit: str, source: str) -> str | None:
    """The package of the nearest manifest above ``source`` in ``commit``."""
    import tomllib

    directory = PurePosixPath(source).parent
    while directory.parts:
        manifest = git._run(["show", f"{commit}:{directory}/Cargo.toml"], check=False)
        if not manifest.returncode:
            try:
                package = tomllib.loads(manifest.stdout).get("package")
            except tomllib.TOMLDecodeError:
                return None
            name = package.get("name") if isinstance(package, dict) else None
            return name if isinstance(name, str) else None
        directory = directory.parent
    return None


class _NotText(Exception):
    """A file the proof must read is not UTF-8 text."""


_RUST_TOKEN = re.compile(r"//[^\n]*|/\*|\w+|\S")
_RUST_COMMENT_EDGE = re.compile(r"/\*|\*/")


def _definitions(git: Git, commit: str, source: str, leaf: str) -> int:
    """How often ``source`` in ``commit`` defines ``fn <leaf>``. A Git error raises.

    One pass over the tokens. Space and comments may stand between ``fn`` and
    the name, and block comments nest, so a depth is counted. Only there is a
    comment skipped: the scan knows no string, and ``"src/*"`` must hide
    nothing. All other text is read as code, which can only count more.
    """
    if not git._run(["ls-tree", "-z", "--name-only", commit, "--", source]).stdout:
        return 0
    try:
        text = git._run(["show", f"{commit}:{source}"]).stdout
    except UnicodeDecodeError:
        raise _NotText(source) from None
    count = at = depth = 0
    after_fn = False
    while found := (_RUST_COMMENT_EDGE if depth else _RUST_TOKEN).search(text, at):
        token = found.group()
        at = found.end()
        if depth:
            depth += 1 if token == "/*" else -1
        elif after_fn and token == "/*":
            depth = 1
        elif not (after_fn and token.startswith("//")):
            if token.startswith("//"):
                at = found.start() + 2
            count += after_fn and token == leaf
            after_fn = token == "fn"
    # A comment that never ends after ``fn`` may hide the name, also beside
    # one real definition: it counts as two, so no rename reads it as one.
    return count + 2 * (depth > 0)


def _holders(git: Git, base: str, head: str, leaf: str) -> Iterator[str]:
    """Every file at ``head`` that may still hold the test named ``leaf``.

    A file of any kind that defines a function of that name holds it. So does
    a Rust file the change touched that still has the name as a word: the
    change may have turned the test into a macro call.
    """
    found = git._run(
        ["grep", "--no-color", "-a", "-z", "-l", "-w", "-F", "-e", leaf, head],
        check=False,
    )
    if found.returncode not in (0, 1):
        raise RuntimeError(f"git grep failed in {head}: {found.stderr.strip()}")
    changed = git._run(["diff", "-z", "--name-only", "--no-renames", base, head])
    touched = set(changed.stdout.split("\0"))
    for entry in found.stdout.split("\0"):
        path = entry.partition(":")[2]
        if not path:
            continue
        held = git._run(["ls-tree", "-z", "--name-only", head, "--", path]).stdout
        if not held:
            raise RuntimeError(f"git grep named {path!r}, which {head} does not hold")
        rewritten = path.endswith(".rs") and path in touched
        if rewritten or _definitions(git, head, path, leaf):
            yield path


def retired_rust_tests(
    git: Git,
    base: str,
    head: str,
    gate: SelectedGate,
    lost: Collection[str],
    paired: Iterable[Unit],
) -> dict[str, Retirement | str]:
    """A proof or a reason for each pass a direct Cargo gate lost.

    A libtest identity names no file, so the row does: its node is the source
    file, then the whole identity. Source and the paired run establish absence,
    where pytest has collection. The paired run reports the identity under no
    status. The row's file is in a package the gate selects by name and held
    ``fn <leaf>`` on the base. At the head no file in the tree defines
    ``fn <leaf>`` and no Rust file the change touched names it, so a test that
    a ``cfg``, a feature, a filter, a move or a macro kept from running is
    still a loss. The row and its citing commit then prove the rest, as for
    pytest.
    """
    reported: set[str] = set()
    for unit in paired:
        reported.update(unit.skipped_tests)
        reported.update(
            failure.observation.rust_test
            for failure in unit.failures
            if isinstance(failure.observation, CargoFailure)
        )
    flags = gate.argv[: gate.argv.index("--")] if "--" in gate.argv else gate.argv
    packages = {
        value for flag, value in zip(flags, flags[1:]) if flag in ("-p", "--package")
    } | {
        flag.partition("=")[2] if flag.startswith("--") else flag[2:]
        for flag in flags
        if flag.startswith("--package=") or (flag[:2] == "-p" != flag[:3])
    }

    def selected(commit: str, source: str) -> bool:
        return _rust_package(git, commit, source) in packages

    rows: dict[str, list[RetiredTest]] = {}
    for _, cases in _owner_rulings(git, base).values():
        for case in cases:
            source, _, identity = case.node.partition("::")
            if source.endswith(".rs") and selected(base, source):
                rows.setdefault(identity, []).append(case)

    def on_base(identity: str) -> str | None:
        leaf = identity.rpartition("::")[2]
        cases = rows.get(identity, ())
        if identity in reported:
            return "the candidate still reports the test"
        if not packages:
            return "the gate selects no package by name"
        if not re.fullmatch(r"\w+", leaf, re.ASCII):
            return "the identity does not end in a function name"
        if len(cases) != 1:
            return RetirementRefusal.AMBIGUOUS if cases else RetirementRefusal.NO_ROW
        if not _definitions(git, base, cases[0].node.partition("::")[0], leaf):
            return "the row's file did not define the test on the base"
        nodes[cases[0].node] = identity
        return None

    def at_head(identity: str, proof: Retirement | str) -> Retirement | str:
        leaf = identity.rpartition("::")[2]
        if not isinstance(proof, Retirement):
            return proof
        if not (proof.replacement or proof.mechanism):
            return RetirementRefusal.NO_REASON
        moved, _, successor = (proof.replacement or "").partition("::")
        renamed = successor.rpartition("::")[2]
        if proof.replacement and not (
            successor in passed
            and moved.endswith(".rs")
            and selected(head, moved)
            and _definitions(git, head, moved, renamed)
        ):
            return RetirementRefusal.REPLACEMENT
        # A rename that keeps the name leaves one definition, in its own file.
        kept = next(
            (
                path
                for path in _holders(git, base, head, leaf)
                if (path, renamed) != (moved, leaf)
                or _definitions(git, head, path, leaf) != 1
            ),
            None,
        )
        return f"{kept} still names the test" if kept else proof

    reasons: dict[str, Retirement | str] = {}
    nodes: dict[str, str] = {}
    passed = {test for unit in paired for test in unit.passed_tests}
    for identity in sorted(lost):
        try:
            if reason := on_base(identity):
                reasons[identity] = reason
        except _NotText as unread:
            reasons[identity] = f"{unread} is not UTF-8 text"
    for node, proof in _row_proofs(git, base, head, frozenset(nodes)).items():
        try:
            reasons[nodes[node]] = at_head(nodes[node], proof)
        except _NotText as unread:
            reasons[nodes[node]] = f"{unread} is not UTF-8 text"
    return reasons


def needs_comparison(git: Git, base: str) -> bool:
    """During recovery, compare even before the background sweep finishes."""
    from tools.molt_dev_queue import last_green, main_health_report, queue_paths

    return (
        last_green(git) not in (None, base)
        or main_health_report(queue_paths(git.repo)) is not None
    )


def settled_nodes(
    units: Iterable[Unit], gate: SelectedGate, *, red: Collection[str] = ()
) -> frozenset[str]:
    """The nodes of ``gate`` whose base result the candidate already settled.

    The verdict reads the base for two sets: the failures that excuse a
    candidate failure, and the passes the candidate lost. A node the
    candidate passed is in neither. A node main's verdict names ``red`` stays
    out, so the base still observes the failure and the receipt records its
    repair. A failure that names no test leaves the whole gate to the base.

    The base's own collection lists the nodes that stay open, and its replay
    runs only those (``OpenNodes`` in ``molt_dev_gates``).
    """
    own = [unit for unit in units if unit.gate == gate]
    failures = [failure for unit in own for failure in unit.failures]
    if any(failure.kind is not FailureKind.TEST for failure in failures):
        return frozenset()
    kept = {*red, *(failure.subject for failure in failures)}
    return frozenset(
        node for unit in own for node in unit.passed_tests if node not in kept
    )


def reported_nodes(
    units: Iterable[Unit], gate: SelectedGate, *, added: Collection[str] = ()
) -> frozenset[str]:
    """The nodes the candidate's run of ``gate`` reported, in files the base holds.

    A module that skips itself on a probe of the host, or a parametrization
    that a probe decides, can give the base's collection another set than its
    run would have. So the base runs whole when it did not collect a node the
    candidate reported and did not pass. A file in ``added`` does not exist on
    the base; its nodes are not expected there. A file that the candidate
    could not collect is no node.
    """
    return frozenset(
        node
        for unit in units
        if unit.gate == gate
        for node in (
            *unit.passed_tests,
            *unit.skipped_tests,
            *(
                failure.subject
                for failure in unit.failures
                if not isinstance(failure.observation, Uncollected)
            ),
        )
        if node.partition("::")[0] not in added
    )


def record_settled(
    gate: SelectedGate,
    directory: Path,
    ordinal: int,
    commit: str,
    settled: Sequence[str],
) -> None:
    """Close a base replay that did not run: it has no failure, and no pass
    its candidate lacks (``settled_nodes``).

    It reports every node it collected as not run. A candidate pass of one
    of them is then no gain (``_answered_passes``): a closed gate cannot
    answer a pass that another gate lost in the same file.
    """
    _write_unit(
        gate,
        directory,
        f"gate-{ordinal:03d}",
        commit,
        FailureKind.TEST,
        [],
        [],
        skipped=settled,
        pytest_grant=gate.pytest_grant,
    )


def _pair_replay(
    paired: dict[SelectedGate, SelectedGate], part: SelectedGate, gate: SelectedGate
) -> None:
    """Pair a base replay with the candidate gate it answers.

    Two candidate gates can share one replay: a command that names an added
    file projects onto the command without it. What one of them settled says
    nothing for the other, so that replay carries no list and runs whole.
    """
    if part in paired:
        del paired[part]
        part = replace(part, settled=(), known=())
    paired[part] = gate


def _base_parts(
    gate: SelectedGate,
    repo: Path,
    cases: int | None,
    *,
    grant: PytestGrant | None = None,
    settled: frozenset[str] = frozenset(),
    known: frozenset[str] = frozenset(),
) -> Iterable[SelectedGate]:
    from tools.molt_dev_gates import LOCAL_CARGO_GATE_BYTES, gate_runs_pytest
    from tools.proof_command_argv import pytest_allocation_request, with_pytest_options

    if not gate_runs_pytest(gate, repo=repo):
        yield gate
        return
    _, memory, requested = pytest_allocation_request(gate.argv, root=repo)
    # Until the candidate closes even a serial session has an unknown
    # memory grant (the executor can assign a lone session spare bytes).
    if cases is None:
        return
    argv = gate.argv
    if grant is not None and grant.workers != requested:
        argv = with_pytest_options(argv, "-n", str(grant.workers), repo=repo)
    # Seven 17-minute builds in one serial cohort exceeded the 90-minute
    # deadline. Spread neighboring cases over eight independent closed runs.
    count = 8 if memory > LOCAL_CARGO_GATE_BYTES and cases >= 8 else 1
    collect = with_pytest_options(gate.argv, "--collect-only", "-n", "0", repo=repo)
    for index in range(count):
        yield replace(
            gate,
            command=with_pytest_options(
                argv, f"--molt-replay-part={index}/{count}", repo=repo
            ),
            collection_command=collect,
            pytest_grant=grant,
            settled=tuple(sorted(settled)),
            known=tuple(sorted(known)),
        )


@dataclass(frozen=True, slots=True)
class DifferentialChanges:
    added: frozenset[str]
    deleted: frozenset[str]
    modified: frozenset[str]

    @classmethod
    def between(cls, git: Git, base: str, head: str) -> DifferentialChanges:
        # No rename inference: a new path does not prove the old program.
        fields = git._run(
            [
                "diff",
                "--no-renames",
                "--name-status",
                "--diff-filter=ADM",
                "-z",
                base,
                head,
                "--",
                "tests/differential/*.py",
            ]
        ).stdout.split("\0")
        paths: dict[str, set[str]] = {"A": set(), "D": set(), "M": set()}
        for status, path in zip(fields[0:-1:2], fields[1::2], strict=True):
            paths[status].add(path)
        return cls(frozenset(paths["A"]), frozenset(paths["D"]), frozenset(paths["M"]))

    def loss(self, gates: Sequence[SelectedGate]) -> str | None:
        if self.deleted:
            return "deleted differential programs: " + ", ".join(sorted(self.deleted))
        selected = {
            name
            for gate in gates
            if gate.changed_differential
            for name in gate.differential_programs
        }
        missing = (self.added | self.modified) - selected
        if missing:
            return "unrun differential programs: " + ", ".join(sorted(missing))
        return None

    def base_gate(self, gate: SelectedGate) -> SelectedGate | None:
        programs = gate.differential_programs
        present = tuple(path for path in programs if path not in self.added)
        if not present:
            return None
        if present == programs:
            return gate
        return gate.comparing(present)


def _parent_gate(
    gate: SelectedGate, programs: DifferentialChanges, added: set[str]
) -> SelectedGate | None:
    """Project a candidate command onto paths present on its parent."""
    parent = gate
    if gate.changed_differential:
        existing = programs.base_gate(gate)
        if existing is None:
            return None
        parent = existing
    elif gate.pytest and added:

        def keep(arg: str) -> bool:
            return arg.partition("::")[0] not in added

        args = tuple(filter(keep, gate.argv))
        if args != gate.argv:
            if not any(arg.startswith("tests/") for arg in args):
                return None
            collection = gate.collection_command
            parent = replace(
                gate,
                command=args,
                collection_command=tuple(filter(keep, collection))
                if collection
                else None,
            )
    return parent


def independent_replay(
    git: Git, base: str, head: str, gates: Sequence[SelectedGate]
) -> tuple[SelectedGate, ...]:
    """Only commands whose exact partition is known before candidate execution."""
    from tools.molt_dev_policy import changed_test_files

    programs = DifferentialChanges.between(git, base, head)
    added = changed_test_files(git, base, head, "A")
    return tuple(
        dict.fromkeys(
            part
            for gate in gates
            if (parent := _parent_gate(gate, programs, added)) is not None
            for part in _base_parts(parent, git.repo, None)
        )
    )


class BaseCheckoutState(StrEnum):
    """A base checkout that Git is making or removing. Nothing reads it: the
    first reader starts after the owner record names a finished checkout, and
    the last has closed before the removal starts."""

    ADDING = "adding"
    REMOVING = "removing"


def _change_worktrees(git: Git, slot: _FileLockHandle, *arguments: str) -> None:
    """Run `git worktree` for a base slot. Git inherits the slot's lock, so
    when the comparison is killed the slot stays held until Git exits too."""
    from molt.process_environment import ProcessEnvironment
    from tools.git_identity import immutable_git_environment
    from tools.molt_dev_common import _COMMANDS

    process = _COMMANDS.start_owned(
        ["git", "-C", str(git.repo.absolute()), "worktree", *arguments],
        cwd=git.repo,
        env=ProcessEnvironment(immutable_git_environment(os.environ)),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        pass_fds=() if os.name == "nt" else (slot.file.fileno(),),
    )
    output, _ = process.communicate()
    if process.returncode != 0:
        raise DriverError(
            f"git worktree {' '.join(arguments)} failed "
            f"(exit {process.returncode}):\n{output.strip()}"
        )


def _finish_interrupted(
    git: Git, slot: _FileLockHandle, root: Path, owner: Path
) -> None:
    """Remove what a killed `git worktree add` or `remove` left. Any part can
    be missing: the tree, its `.git` file, or its registration."""
    from molt.custody_layout import git_directories
    from molt.exact_json import write_exact
    from molt.file_deletion import delete_path
    from tools.molt_dev_lanes import _worktrees

    write_exact(owner, {BaseCheckoutState.REMOVING.value: str(root)})
    removed, error = delete_path(root, owning_root=root.parent)
    if not removed:
        raise DriverError(f"cannot remove the interrupted base checkout: {error}")
    if any(row.path == root for row in _worktrees(git)):
        # Git locks a worktree while it makes it; the second force passes that.
        _change_worktrees(git, slot, "remove", "--force", "--force", str(root))
    # Git stopped before it named the tree. It lists no such registration, and
    # its own prune keeps one that is still locked.
    directories = git_directories(git.repo)
    if directories is None:
        raise DriverError(f"cannot resolve the Git directories of {git.repo}")
    unnamed = directories[1] / "worktrees" / root.name
    if unnamed.is_dir() and not (unnamed / "gitdir").exists():
        removed, error = delete_path(unnamed, owning_root=unnamed.parent)
        if not removed:
            raise DriverError(f"cannot remove {unnamed}: {error}")
    owner.unlink()


def _retire_parent(git: Git, slot: _FileLockHandle, root: Path, owner: Path) -> None:
    """A dead controller releases its lock. Its readers can still be alive."""
    from molt.custody_layout import git_directories
    from molt.exact_json import read_exact, write_exact
    from tools.memory_guard_core.active_custody import artifact_guard_records
    from tools.molt_dev import _assert_integration_source
    from tools.molt_dev_lanes import _worktrees

    record = read_exact(owner, max_bytes=64 * 1024, label="base checkout owner")
    if any(record == {state.value: str(root)} for state in BaseCheckoutState):
        return _finish_interrupted(git, slot, root, owner)
    if not isinstance(record, dict) or record.get("root") != str(root):
        raise DriverError(f"unrecognized base checkout owner: {owner}")
    markers = record.get("markers")
    if (
        not isinstance(markers, list)
        or not markers
        or not all(
            isinstance(path, str) and Path(path).is_absolute() for path in markers
        )
    ):
        raise DriverError(f"missing base checkout guard coordinates: {owner}")
    for guard in artifact_guard_records(tuple(map(Path, markers))):
        scope = guard.record.artifact_scope
        if scope.checkout in (None, root) or any(
            path.is_relative_to(root) for path in scope.paths
        ):
            raise DriverError(
                f"base checkout still in use: {root} "
                f"({guard.reason}, {guard.record.path})"
            )
    row = next((item for item in _worktrees(git) if item.path == root), None)
    directories = git_directories(root)
    if (
        not row
        or not row.detached
        or row.locked
        or row.prunable
        or not row.head
        or row.head != record.get("base")
        or not directories
        or root.resolve() != root
        or root.stat().st_ino != record.get("checkout_inode")
        or str(directories[0]) != record.get("admin")
        or directories[0].stat().st_ino != record.get("inode")
    ):
        raise DriverError(f"base checkout changed ownership: {root}")
    _assert_integration_source(type(git)(root), row.head)
    write_exact(owner, {BaseCheckoutState.REMOVING.value: str(root)})
    _change_worktrees(git, slot, "remove", str(root))
    owner.unlink()


@contextmanager
def parent_checkout(
    git: Git, base: str, *, env: Mapping[str, str] | None = None
) -> Generator[Path, None, None]:
    """Lease a bounded replay path across all local comparisons.

    Concurrent farm groups need separate checkouts. A slot with an abandoned
    reader must settle before reuse, never spill to another temporary name.
    """
    from molt.custody_layout import LANE_SLOT_LIMIT, git_directories
    from molt.exact_json import write_exact
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock
    from molt.memory_guard_paths import active_guard_marker_dir
    from tools.git_identity import require_git_object_id
    from tools.molt_dev import _assert_integration_source
    from tools.molt_dev_queue import queue_paths

    require_git_object_id(base, label="replay base")
    paths = queue_paths(git.repo)
    for slot in range(LANE_SLOT_LIMIT):
        name = f"{paths.sandbox.name}-base-{slot}"
        lock = _try_acquire_file_lock(paths.root / f"{name}.lock")
        if lock is None:
            continue
        try:
            root = paths.sandbox.with_name(name)
            owner = paths.root / f"{name}.json"
            if root.resolve() != root:
                raise DriverError(f"base checkout path is redirected: {root}")
            if os.path.lexists(owner):
                _retire_parent(git, lock, root, owner)
            if os.path.lexists(root):
                raise DriverError(f"unowned base checkout: {root}")
            root.parent.mkdir(parents=True, exist_ok=True)
            write_exact(
                owner, {BaseCheckoutState.ADDING.value: str(root)}, exclusive=True
            )
            _change_worktrees(git, lock, "add", "--detach", "--quiet", str(root), base)
            directories = git_directories(root)
            if not directories or directories[1] != paths.root.parents[1]:
                raise DriverError(f"missing base checkout metadata: {root}")
            _assert_integration_source(type(git)(root), base)
            # A consumer runs the controller's guard with the base as cwd.
            # Record its actual marker locations before the first reader.
            markers = {
                str(active_guard_marker_dir(source, env))
                for source in (Path(__file__).resolve().parents[1], git.repo, root)
            }
            write_exact(
                owner,
                dict(
                    root=str(root),
                    checkout_inode=root.stat().st_ino,
                    base=base,
                    admin=str(directories[0]),
                    inode=directories[0].stat().st_ino,
                    markers=sorted(markers),
                ),
            )
            try:
                yield root
            finally:
                _retire_parent(git, lock, root, owner)
            return
        finally:
            _release_file_lock(lock)
    raise DriverError("all base comparison slots are in use")


def run_parent(
    git: Git,
    root: Path,
    base: str,
    request: Replay,
    session_id: str,
    clock: TryRunClock,
    advanced: Callable[[], bool],
) -> PrecheckResult:
    from tools.molt_dev_policy import PrecheckBudget
    from tools.molt_dev_precheck import precheck_landing

    return precheck_landing(
        type(git)(root),
        root,
        controller_repo=git.repo,
        head=base,
        upstream=base,
        session_id=session_id,
        request=request,
        budget=PrecheckBudget(seconds=clock.seconds),
        clock=clock,
        upstream_advanced=advanced,
    )


def compare_selection(
    git: Git,
    *,
    base: str,
    head: str,
    programs: DifferentialChanges,
    session_id: str,
    toolchain_root: Path,
    gates: Sequence[SelectedGate],
    failed: Sequence[SelectedGate],
    outputs: Iterable[tuple[Path, str | None]],
    incomplete: bool,
    advanced: Callable[[], bool],
    clock: TryRunClock,
    approval: OwnerApproval | None = None,
    parallel_base: Sequence[PrecheckResult] = (),
    unanswered: Sequence[SelectedGate] = (),
) -> Decision:
    """Measure the same affected work on the pinned parent, never on a moving ref.

    ``unanswered`` gates have no observation: no host of their cell answers.
    The base cannot run them either, so they enter no comparison. A file that
    only they run must keep each of its tests: no later run compares a loss."""
    from tools.molt_dev_policy import (
        changed_test_files,
        landing_gate_config,
        red_failure_gates,
        uncovered_red_failures,
    )
    from tools.molt_dev_precheck import Replay
    from tools.molt_dev_queue import main_red_tests, queue_paths

    if incomplete or clock.expired():
        return Decision(Outcome.UNDECIDED, "incomplete candidate comparison")
    if any(g.static for g in failed):
        return Decision(Outcome.REFUSED, "a static check failed")
    trials = [gate for gate in gates if not gate.static]
    outputs = tuple(outputs)
    observed = [(u, host) for root, host in outputs for u in recorded_units(root, head)]
    hosts = {host for _, host in observed if host is not None}
    if approval and (
        len(hosts) != 1
        or any(host is None and not u.gate.static for u, host in observed)
    ):
        return Decision(
            Outcome.UNDECIDED, "owner-approved comparison requires one farm host"
        )
    placement: dict[SelectedGate, str | None] = {}
    for unit, host in observed:
        if placement.setdefault(unit.gate, host) != host:
            return Decision(Outcome.UNDECIDED, "candidate gate ran on multiple hosts")
    local = {u.gate for u, host in observed if host is None}
    after = tuple(u for u, _ in observed)
    if stop := _incomplete_execution(f for unit in after for f in unit.failures):
        return stop
    if not approval and (loss := programs.loss(gates)):
        return Decision(Outcome.REFUSED, loss)
    # A resolved pass includes the harness's checked expected outcome. A
    # skipped or missing program supplies no pass, even on a green command.
    for gate in trials:
        if not gate.changed_differential:
            continue
        if gate in failed:
            if programs.added.intersection(gate.differential_programs):
                return Decision(
                    Outcome.REFUSED,
                    "changed differential cohort with new programs did not pass",
                )
            continue
        passed = {case for u in after if u.gate == gate for case in u.passed_tests}
        missing = set(gate.differential_programs) - passed
        if missing:
            return Decision(
                Outcome.REFUSED,
                "differential programs did not pass: " + ", ".join(sorted(missing)),
            )
    if {u.gate for u in after if u.failures} != set(failed):
        silent = set(failed).difference(u.gate for u in after if u.failures)
        return Decision(
            Outcome.UNDECIDED,
            "candidate failures lack complete observations"
            + _unobserved_detail(silent, (root for root, _ in outputs), head),
        )

    def changed(status: str) -> set[str]:
        return changed_test_files(git, base, head, status)

    added = set() if approval else changed("A")
    red = main_red_tests(queue_paths(git.repo), repo=git.repo)
    paired_gates: dict[SelectedGate, SelectedGate] = {}
    for gate in trials:
        parent = _parent_gate(gate, programs, added)
        if parent is None:
            if gate.pytest and (
                gate in failed
                or not any(u.gate == gate and u.passed_tests for u in after)
            ):
                return Decision(Outcome.UNDECIDED, "new test cohort did not pass")
            continue
        cases = sum(
            len(u.passed_tests) + len(u.failures) for u in after if u.gate == gate
        )
        grants = {u.pytest_grant for u in after if u.gate == gate}
        if len(grants) > 1:
            return Decision(Outcome.UNDECIDED, "candidate changed its worker grant")
        grant = next(iter(grants), None)
        if gate in placement and placement[gate] is not None and grant is None:
            from tools.molt_dev_gates import gate_runs_pytest

            if gate_runs_pytest(gate, repo=git.repo):
                return Decision(
                    Outcome.UNDECIDED, "candidate lacks pytest worker grant"
                )
        # An owner-approved comparison names tests that must close on each
        # side. A red verdict that is incomplete, or that names a pytest
        # gate without its tests, names no test green. Neither settles
        # anything.
        settled = (
            frozenset()
            if approval or red is None
            else settled_nodes(after, gate, red=red)
        )
        known = reported_nodes(after, gate, added=added) if settled else frozenset()
        for part in _base_parts(
            parent, git.repo, cases, grant=grant, settled=settled, known=known
        ):
            _pair_replay(paired_gates, part, gate)

    # A deleted file cannot occur in the candidate's collection. Run its real
    # parent tests too. A modified file replays through the candidate's own
    # command, which the selection sized: `select_landing_gates` gives every
    # modified test file a command, so any node of a file here means the
    # selection sized that file. One that no candidate command names runs
    # whole here.
    def files(selected: Iterable[SelectedGate]) -> set[str]:
        return {
            argument.partition("::")[0]
            for gate in selected
            if gate.precheck
            for argument in gate.argv
            if argument.startswith("tests/")
        }

    named = files(trials)
    named |= {
        path
        for path in (changed("M") & files(unanswered)) - named
        if _keeps_tests(git, base, head, path)
    }
    old = (
        []
        if approval
        else uncovered_red_failures(
            [
                MainFailure(FailureKind.TEST, path)
                for path in sorted(changed("D") | (changed("M") - named))
            ],
            trials,
        )
    )
    if not paired_gates and not old:
        return Decision(Outcome.LANDED)
    baselines = list(parallel_base)
    covered = {g for result in baselines for run in result.runs for g in run.gates}
    replay = list(paired_gates)
    if old or set(replay) - covered:
        with parent_checkout(git, base) as root:
            if old:
                _, config = landing_gate_config(git, root, base)
                replay.extend(
                    part
                    for g in red_failure_gates(old, config, upstream_commit=base)
                    for part in _base_parts(
                        g.bind_backend_profile(
                            LandingMode.PRESUBMIT.backend_cargo_profile
                        ),
                        root,
                        0,
                    )
                    if part not in replay
                )
            pending: dict[str | None, list[SelectedGate]] = {}
            for part in replay:
                if part in covered:
                    continue
                candidate = paired_gates.get(part)
                if candidate is not None and hosts and candidate not in placement:
                    return Decision(Outcome.UNDECIDED, "missing candidate placement")
                host = (
                    placement.get(candidate)
                    if candidate is not None
                    else next(iter(sorted(hosts)), None)
                )
                pending.setdefault(host, []).append(part)
            # The candidate's place on this host is a ticket at the queue's
            # head. Use it first, or end it when no replay runs here.
            if None not in pending and clock.place is not None:
                clock.place.end_local()
            for host, parts in sorted(
                pending.items(), key=lambda item: item[0] is not None
            ):
                if (ended := clock.ended()) is not None:
                    return Decision(
                        Outcome.UNDECIDED,
                        f"base comparison expired: {clock.limit_text()}",
                        exhausted_budget=ended is not TryPhase.WAITING,
                    )
                baselines.append(
                    run_parent(
                        git,
                        root,
                        base,
                        Replay(
                            tuple(parts),
                            toolchain_root,
                            host,
                            frozenset(
                                part
                                for part in parts
                                if paired_gates.get(part) in local
                            ),
                        ),
                        session_id,
                        clock,
                        advanced,
                    )
                )
    for baseline in baselines:
        if baseline.refusal:
            return Decision(
                Outcome.UNDECIDED,
                baseline.refusal.detail,
                exhausted_budget=baseline.refusal.exhausted_budget and not advanced(),
            )
        if baseline.deferred:
            return Decision(Outcome.UNDECIDED, "incomplete base comparison")
    base_runs = tuple(run for result in baselines for run in result.runs)

    # A replay also runs a gate that its parts need (the backend build) on its
    # own host. That run is no observation of the cell where the candidate ran
    # the gate. Compare each paired gate in the candidate's cell only, and
    # require a base run there.
    def same_cell(run: GateRun, gate: SelectedGate) -> bool:
        candidate = paired_gates.get(gate)
        return candidate is None or (
            candidate in placement and placement[candidate] == run.farm_host
        )

    executed = {g for run in base_runs for g in run.gates if same_cell(run, g)}
    for run in base_runs:
        for gate in run.gates:
            if gate not in executed:
                from tools.molt_dev_gates import display

                return Decision(
                    Outcome.UNDECIDED,
                    f"mismatched replay host: the base ran {display(gate.command)} "
                    f"on {run.farm_host}, the candidate on "
                    f"{placement.get(paired_gates[gate])}",
                )
    before = tuple(
        u
        for run in base_runs
        for u in recorded_units(run.output_dir, base)
        if same_cell(run, u.gate)
    )
    if advanced():
        return Decision(Outcome.UNDECIDED, "base changed during comparison")
    passed = {
        g
        for result in baselines
        for run in result.runs
        for g in run.gates
        if g in result.passed and same_cell(run, g)
    }
    if not set(replay) <= executed or {
        u.gate for u in before if u.failures
    } != executed.difference(passed):
        silent = executed.difference(passed, (u.gate for u in before if u.failures))
        return Decision(
            Outcome.UNDECIDED,
            "base failures lack complete observations"
            + _unobserved_detail(silent, (run.output_dir for run in base_runs), base),
        )
    for gate in replay:
        seen = {u.pytest_grant for u in before if u.gate == gate}
        if not seen:
            return Decision(Outcome.UNDECIDED, "missing base execution")
        if (candidate := paired_gates.get(gate)) is not None and seen != {
            u.pytest_grant for u in after if u.gate == candidate
        }:
            return Decision(
                Outcome.UNDECIDED, "mismatched pytest worker or memory grant"
            )
    decision = _compare_observations(
        git, base, head, paired_gates, before, after, failed
    )
    if not approval or decision.outcome is not Outcome.LANDED:
        return decision
    return _approved_comparison(
        approval,
        before,
        after,
        base_runs=[
            (r.output_dir, r.farm_host) for r in base_runs if r.phase == "try-run"
        ],
        base=base,
        head=head,
        candidate_runs=[(root, host) for root, host in outputs if host],
    )


def _approved_comparison(
    approval: OwnerApproval,
    before: Sequence[Unit],
    after: Sequence[Unit],
    *,
    base: str,
    head: str,
    base_runs: Sequence[tuple[Path, str | None]],
    candidate_runs: Sequence[tuple[Path, str | None]],
) -> Decision:
    """The ordinary comparison may discharge retirements. Here every ID must run."""
    wanted = set(approval.tests)
    evidence = approval.record()
    if (
        len(base_runs) != 1
        or len(candidate_runs) != 1
        or not base_runs[0][1]
        or base_runs[0][1] != candidate_runs[0][1]
    ):
        return Decision(Outcome.UNDECIDED, "missing same-host farm proof")
    for (directory, host), commit in ((base_runs[0], base), (candidate_runs[0], head)):
        try:
            farm = json.loads((directory / "receipt.json").read_bytes())
        except (OSError, ValueError):
            return Decision(Outcome.UNDECIDED, "missing farm receipt")
        if (
            not isinstance(farm, dict)
            or farm.get("source_commit") != commit
            or farm.get("status") not in ("success", "failure")
            or farm.get("deferred") != []
            or directory.parent.parent.name != host
        ):
            return Decision(Outcome.UNDECIDED, "incomplete or mismatched farm receipt")
    evidence.update(
        farm_host=base_runs[0][1],
        base_run=base_runs[0][0].name,
        candidate_run=candidate_runs[0][0].name,
    )
    cells: set[str] = set()
    failures = []
    for side, units in (("base", before), ("candidate", after)):
        passed: set[str] = set()
        failed: set[str] = set()
        for unit in units:
            if _incomplete_execution(unit.failures):
                return Decision(
                    Outcome.UNDECIDED, "incomplete execution inside approved comparison"
                )
            if not unit.gate.pytest:
                if unit.failures:
                    return Decision(
                        Outcome.UNDECIDED, "unproved comparison prerequisite"
                    )
                continue
            cells.add(unit.cell)
            passed.update(unit.passed_tests)
            failed.update(f.subject for f in unit.failures)
        if passed & failed or passed | failed != wanted or len(cells) != 1:
            return Decision(
                Outcome.UNDECIDED, f"incomplete {side} side of approved comparison"
            )
        evidence[f"{side}_passed"] = sorted(passed)
        evidence[f"{side}_failed"] = sorted(failed)
        failures.append(failed)
    prior, remaining = failures
    if not remaining <= prior or approval.defect not in prior - remaining:
        return Decision(
            Outcome.REFUSED, "named defect did not pass or a base pass regressed"
        )
    evidence["cell"] = cells.pop()
    return Decision(Outcome.LANDED, forced=evidence)


@dataclass(frozen=True, slots=True)
class Answer:
    """The lost passes of one test file on one cell, and the gains that answer them."""

    cell: str
    path: str
    lost: tuple[str, ...]
    gained: tuple[str, ...]


def _answered_passes(
    git: Git,
    base: str,
    head: str,
    pairs: Iterable[tuple[Unit, Sequence[Unit], Iterable[str]]],
    after: Iterable[Unit],
    outcomes: Mapping[str, Retirement | RetirementRefusal],
) -> list[Answer]:
    """The lost passes that new passes of their file answer.

    A renamed or replaced test needs no ledger row (owner, 2026-12-23). The
    rule is a count: a file answers its lost passes when, on the same cell,
    the candidate gained at least as many passing tests of that file. A gain
    is a pass whose test the base run did not report at all, as passed,
    failed or skipped, or one that is itself a lost pass under the file's
    new name. Git's rename detection gives a renamed file its base path. The
    base replays a deleted path in its own command, so the gains come from
    every candidate command of the cell. A file that lost more than it
    gained deleted a test, and none of its losses is answered here. A new
    test that a row names as a replacement answers that row only. A loss is
    open when the head no longer collects it and no row with a reason
    retires it.
    """
    claimed = {
        proof.replacement
        for proof in outcomes.values()
        if isinstance(proof, Retirement) and proof.replacement
    }
    reported: dict[str, set[str]] = {}
    lost: dict[tuple[str, str], set[str]] = {}
    for prior, _, missing in pairs:
        reported.setdefault(prior.cell, set()).update(
            prior.passed_tests,
            prior.skipped_tests,
            (f.subject for f in prior.failures),
        )
        for name in missing:
            proof = outcomes.get(name)
            if (
                not (proof.replacement or proof.mechanism)
                if isinstance(proof, Retirement)
                else proof is not None
                and proof
                not in (RetirementRefusal.BROKEN, RetirementRefusal.NOT_COMPARED)
            ):
                lost.setdefault((prior.cell, name.partition("::")[0]), set()).add(name)
    if not lost:
        return []
    fields = git._run(
        ["diff", "--name-status", "-M", "-z", "--diff-filter=R", base, head, "--"]
    ).stdout.split("\0")
    renamed = dict(zip(fields[2::3], fields[1::3]))
    passed: dict[str, set[str]] = {}
    for unit in after:
        passed.setdefault(unit.cell, set()).update(unit.passed_tests)
    answers: list[Answer] = []
    for (cell, path), names in sorted(lost.items()):
        gained = []
        for name in sorted(passed.get(cell, set()) - claimed):
            file, _, node = name.partition("::")
            if renamed.get(file, file) != path:
                continue
            # The base knew a test of a renamed file under its base path.
            known = f"{path}::{node}"
            if known in names or known not in reported[cell]:
                gained.append(name)
        if len(gained) >= len(names):
            answers.append(Answer(cell, path, tuple(sorted(names)), tuple(gained)))
    return answers


def _compare_observations(
    git: Git,
    base: str,
    head: str,
    paired_gates: Mapping[SelectedGate, SelectedGate],
    before: Sequence[Unit],
    after: Sequence[Unit],
    failed: Sequence[SelectedGate],
) -> Decision:
    from tools.molt_dev_queue import RedVerdict

    # Strip the proven new paths from a mixed command for coverage only.
    # A base timeout is keyed by that command and needs every old case.
    replay_keys = {
        candidate: gate
        for gate, candidate in paired_gates.items()
        if gate.changed_differential and gate != candidate
    }

    def coverage(unit: Unit) -> Unit:
        if unit.gate in replay_keys and not unit.failures:
            return replace(unit, gate=replay_keys[unit.gate])
        return unit

    for gate, candidate in paired_gates.items():
        a = {u.cell for u in before if u.gate == gate}
        b = {u.cell for u in after if u.gate == candidate}
        if not a or a != b:
            return Decision(Outcome.UNDECIDED, "missing matched execution cells")
    # One node may run in several commands on the same cell. A failure
    # cannot migrate to another command where the base skipped that node.
    matched = {
        (paired_gates.get(u.gate, u.gate), f.identity())
        for u in before
        for f in u.failures
        if f.kind is FailureKind.TEST
    }
    if any(
        (unit.gate, failure.identity()) not in matched
        for unit in after
        for failure in unit.failures
        if failure.kind is FailureKind.TEST
    ):
        return Decision(
            Outcome.REFUSED, "candidate adds a failing test on this command"
        )
    failures = {
        f: MainFailure(
            f.kind, f.subject, u.gate if f.kind is FailureKind.GATE else None
        )
        for u in before
        for f in u.failures
    }
    verdict = RedVerdict(base, tuple(failures.values()), tuple(failures))
    # A file that does not collect has no test ID to retire and no pass to
    # lose. Its failure ends when the file collects, or when the file is gone.
    uncollected = {f for f in failures if isinstance(f.observation, Uncollected)}
    files = sorted({f.subject.partition("::")[0] for f in uncollected})
    present = (
        set(
            git._run(
                ["ls-tree", "-r", "-z", "--name-only", head, "--", *files]
            ).stdout.split("\0")
        )
        if files
        else set()
    )
    deleted = {
        f.subject for f in uncollected if f.subject.partition("::")[0] not in present
    }
    pairs = []
    retired_rust: list[str] = []
    missing: set[str] = set()
    for prior in before:
        candidate_gate = paired_gates.get(prior.gate, prior.gate)
        paired = [u for u in after if u.gate == candidate_gate and u.cell == prior.cell]
        lost = prior.passed_tests.difference(*(u.passed_tests for u in paired))
        if lost and _cargo_test(prior.gate):
            proofs = retired_rust_tests(git, base, head, prior.gate, lost, paired)
            unproved = [
                f"{name} ({proof})"
                for name, proof in sorted(proofs.items())
                if not isinstance(proof, Retirement)
            ]
            if unproved:
                return Decision(
                    Outcome.REFUSED, "lost Rust passes: " + ", ".join(unproved)
                )
            retired_rust.extend(
                f"{name} on {prior.cell} under {proof.finding} at {proof.commit} "
                + (
                    f"renamed to {proof.replacement} with the same assertions"
                    if proof.replacement
                    else f"deleted with {proof.mechanism}"
                )
                for name, proof in sorted(proofs.items())
                if isinstance(proof, Retirement)
            )
            pairs.append((prior, paired, frozenset()))
            continue
        if lost and not prior.gate.pytest:
            return Decision(Outcome.UNDECIDED, "previously passing programs missing")
        missing.update(lost)
        pairs.append((prior, paired, lost))
    outcomes = absent_tests(
        git,
        base,
        head,
        verdict._replace(
            failures=tuple(v for f, v in failures.items() if f not in uncollected)
        ),
        missing_passes=frozenset(missing),
    )
    answers = _answered_passes(git, base, head, pairs, after, outcomes)
    answered = {(answer.cell, name) for answer in answers for name in answer.lost}
    accepted = [
        f"{len(answer.lost)} lost pass(es) of {answer.path} on {answer.cell} "
        f"answered by {len(answer.gained)} new passing test(s): "
        f"lost {', '.join(answer.lost)}; gained {', '.join(answer.gained)}"
        for answer in answers
    ]
    refused: dict[str, RetirementRefusal] = {}
    for prior, paired, lost in pairs:
        for name in sorted(lost.union(f.subject for f in prior.failures)):
            proof = outcomes.get(name)
            if (
                isinstance(proof, Retirement)
                and proof.replacement
                and not any(proof.replacement in u.passed_tests for u in paired)
            ):
                refused[name] = RetirementRefusal.REPLACEMENT
            elif name in lost:
                if (prior.cell, name) in answered:
                    continue
                if not isinstance(proof, Retirement):
                    refused[name] = proof or RetirementRefusal.NO_ROW
                elif not (proof.replacement or proof.mechanism):
                    refused[name] = RetirementRefusal.NO_REASON
                else:
                    accepted.append(
                        f"{name} on {prior.cell} under {proof.finding} at {proof.commit} "
                        + (
                            f"renamed to {proof.replacement} with the same assertions"
                            if proof.replacement
                            else f"deleted with {proof.mechanism}"
                        )
                    )
    if refused:
        paths = sorted({name.partition("::")[0] for name in refused})
        # Combined diffs list only paths whose merge result differs from
        # every parent, excluding changes inherited from a side branch.
        merged = set(
            git._run(
                [
                    "log",
                    "--merges",
                    "--full-history",
                    "--diff-merges=combined",
                    "--format=",
                    "--name-only",
                    "-z",
                    f"{base}..{head}",
                    "--",
                    *paths,
                ]
            ).stdout.split("\0")
        )
        reasons = [
            f"{name}: {reason}"
            + (
                " (file changed inside a merge)"
                if name.partition("::")[0] in merged
                else ""
            )
            for name, reason in sorted(refused.items())
        ]
        return Decision(
            Outcome.UNDECIDED, "incomplete test comparison:\n" + "\n".join(reasons)
        )

    # An answered pass is discharged. A red test of that name is not.
    red = {f.subject for prior in before for f in prior.failures}
    discharged = {name for _, name in answered} - red
    absent = {
        name: proof if isinstance(proof, Retirement) else None
        for name, proof in outcomes.items()
        if name not in discharged
    }
    for prior, paired, _ in pairs:
        for failure in prior.failures:
            if (
                failure.subject not in deleted
                and absent.get(failure.subject) is None
                and not any(coverage(u).covers(failure) for u in paired)
            ):
                return Decision(
                    Outcome.UNDECIDED,
                    "missing same-command result on the original cell",
                )
    for message in (*accepted, *retired_rust):
        print(f"Accepted prior pass retirement: {message}")
    return decide(
        base=base,
        verdict=verdict,
        failed=failed,
        uncovered=(),
        observations=map(coverage, after),
        absent=absent,
        deleted=deleted,
    )


def decide(
    *,
    base: str,
    verdict: RedVerdict | None,
    failed: Sequence[SelectedGate],
    uncovered: Sequence[MainFailure],
    observations: Iterable[Unit],
    absent: Mapping[str, Retirement | None],
    deleted: Collection[str] = (),
    incomplete: bool = False,
) -> Decision:
    """Admit a complete selection that preserves passes and adds no failure.

    A historical report may require replay but cannot excuse a failure.
    Only a certified retirement can discharge an absent test. ``deleted``
    names what did not collect on the base and left the tree with its file.
    """
    if incomplete:
        return Decision(Outcome.UNDECIDED, "the selected run is incomplete")
    missing = sorted(name for name, ruling in absent.items() if ruling is None)
    if missing:
        return Decision(Outcome.UNDECIDED, "missing red tests: " + ", ".join(missing))
    units = tuple(observations)
    if not failed:
        if uncovered:
            return Decision(
                Outcome.UNDECIDED,
                "unproved red obligations: " + ", ".join(f.name for f in uncovered),
            )
        if verdict is None or not verdict.failures:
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
    reported = {unit.gate for unit in units if unit.failures}
    if reported != set(failed):
        return Decision(Outcome.UNDECIDED, "failed gates lack complete observations")
    remaining = frozenset(f for unit in units for f in unit.failures)
    if any(f.kind is FailureKind.TEST and f.subject in absent for f in remaining):
        return Decision(Outcome.UNDECIDED, "an absent test also reported a failure")
    if stop := _incomplete_execution(remaining):
        return stop
    base_ids = {f.receipt_key() for f in before}
    candidate_ids = {f.receipt_key() for f in remaining}
    retired = {
        f.receipt_key(): asdict(ruling)
        for f in before
        if f.kind is FailureKind.TEST and (ruling := absent.get(f.subject)) is not None
    }
    if candidate_ids <= base_ids and any(
        f.receipt_key() not in retired
        and f.subject not in deleted
        and not any(unit.covers(f) for unit in units)
        for f in before
    ):
        return Decision(
            Outcome.UNDECIDED, "missing a result on a red obligation's own cell"
        )
    changes = sorted(
        f"{f.receipt_key()} red on both, diagnostic changed "
        f"from {old.observation} to {f.observation}"
        for f in remaining - before
        for old in before
        if f.identity() == old.identity()
    ) + [
        f"{name} did not collect on the base, and its file is deleted"
        for name in sorted(deleted)
    ]
    try:
        change = FailureChange.compare(base_ids, candidate_ids)
    except ValueError as error:
        return Decision(Outcome.REFUSED, str(error))
    return Decision(
        Outcome.LANDED,
        red={
            "verdict_commit": base,
            "change": change,
            "base_failures": sorted(base_ids),
            "candidate_failures": sorted(candidate_ids),
            **({"diagnostic_changes": changes} if changes else {}),
            **({"retired": retired} if retired else {}),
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


def _cargo_test(gate: SelectedGate) -> bool:
    return gate.argv[:2] == ("cargo", "test") and "--no-run" not in gate.argv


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
    base_replay: bool = False,
    pytest_grant: PytestGrant | None = None,
    settled: Sequence[str] = (),
) -> Unobserved | None:
    """Bind the executor to the closed attempt alongside its existing streams.

    Returns why the attempt has no observation, or None when it wrote one.

    ``settled`` are the collected nodes a partial base replay did not run. The
    observation reports them as not run (``record_settled``)."""
    from molt.pytest_junit import PytestOutcome, junit_results
    from tools.molt_dev_gates import gate_logs, junit_path

    name = f"gate-{ordinal:03d}"
    failures: list[tuple[str, str | dict[str, object] | None]] = []
    called: list[str] = []
    skipped: list[str] = list(settled)
    if pytest:
        report = junit_path(directory, ordinal)
        try:
            results = junit_results(
                report,
                require_complete=True,
                allow_setup_errors=base_replay,
                allow_uncollected=True,
            )
        except ValueError:
            return Unobserved.REPORT
        for node, result in results.items():
            if result.outcome is PytestOutcome.PASSED:
                called.append(node)
            elif result.outcome is PytestOutcome.SKIPPED:
                skipped.append(node)
            elif result.outcome is PytestOutcome.UNCOLLECTED:
                failures.append((node, asdict(Uncollected(node))))
            elif result.outcome is PytestOutcome.FAILED:
                if (call := result.failure) is None:
                    failures.append((node, None))
                    continue
                # The traceback prints values of one run: a temporary path, a
                # worker number. Two runs of one failure share only the message.
                failures.append((node, _digest(("call", call.message), repo, output)))
    elif gate.differential:
        # Only a closed base attempt can create a timeout obligation.
        # A candidate timeout never supplies a matching observation.
        from tools.compat import diff_results

        path = gate_logs(gate, directory / f"{name}.stdout.log")["results.jsonl"]
        try:
            outcomes = diff_results.outcomes(diff_results.load_rows(path))
        except ValueError:
            return Unobserved.REPORT
        # CPython itself exits 1 on the program, and the test compares no
        # error text. On a closed base run that is a red program like a
        # mismatch, and the candidate must pass it. If the base exit was a
        # flake, the receipt names a repair that was none; no regression lands,
        # because the candidate passes the program. Land107 passed 46 gates and
        # was undecided, because its base held one such program and recorded
        # nothing. On the candidate it stays no observation.
        rejected = {
            case
            for case, result in outcomes.items()
            if base_replay and result.reason == "oracle_exit"
        }
        if not outcomes or any(
            case not in rejected
            and (
                result.status == "errors"
                or result.reason
                in {"resources", "infrastructure", "no_oracle", "oracle_exit", "xpass"}
            )
            for case, result in outcomes.items()
        ):
            return Unobserved.PROGRAM
        failed = rejected | {
            case for case, result in outcomes.items() if result.status == "failed"
        }
        if passed:
            if failed:
                return Unobserved.CONTRADICTION
            called = sorted(
                case for case, result in outcomes.items() if result.status == "passed"
            )
        else:
            expired = {case for case in failed if outcomes[case].reason == "timeout"}
            if expired:
                timeout = GateTimeout(
                    tuple(sorted(expired)), tuple(sorted(failed - expired))
                )
                failures.append((gate_key(gate), asdict(timeout)))
            elif not base_replay:
                # A presubmit differential gate holds only programs the
                # candidate changed. Its red program is new source, which
                # can be red for a new reason: it matches no base failure.
                return Unobserved.CHANGED_PROGRAM
            else:
                # A complete base result names each red program, as libtest
                # names each red Rust test. Land92 passed 31 gates and was
                # undecided: its base failed one program and recorded nothing.
                called = sorted(
                    case
                    for case, result in outcomes.items()
                    if result.status == "passed"
                )
                failures.extend(
                    (gate_key(gate), asdict(ProgramFailure(case)))
                    for case in sorted(failed)
                )
    elif _cargo_test(gate):
        from tools.libtest_results import cargo_cases

        try:
            with (directory / f"{name}.stdout.log").open(encoding="utf-8") as stream:
                cases = cargo_cases(stream, gate.argv)
        except (OSError, ValueError):
            return Unobserved.REPORT
        called = sorted(test for test, status in cases.items() if status == "pass")
        skipped = sorted(t for t, status in cases.items() if status == "ignored")
        for test, status in cases.items():
            if status == "fail":
                failures.append((gate_key(gate), asdict(CargoFailure(test))))
    elif not passed:
        try:
            streams = [
                (directory / f"{name}.{suffix}.log")
                .read_bytes()
                .decode("utf-8", "surrogateescape")
                for suffix in ("stdout", "stderr")
            ]
        except OSError:
            return Unobserved.OUTPUT
        if not any(streams):
            return Unobserved.OUTPUT
        failures.append((gate_key(gate), _digest(streams, repo, output)))
    expected_exit = 0 if passed else 101 if _cargo_test(gate) else 1
    if bool(failures) == passed or returncode != expected_exit:
        return Unobserved.CONTRADICTION
    _write_unit(
        gate,
        directory,
        name,
        commit,
        FailureKind.TEST if pytest else FailureKind.GATE,
        failures,
        called,
        skipped=skipped,
        pytest_grant=pytest_grant,
    )
    return None


def record_unobserved(
    gate: SelectedGate, ordinal: int, directory: Path, commit: str, reason: Unobserved
) -> None:
    """State beside the gate's streams why it left no observation."""
    from molt.file_publication import atomic_write_bytes

    directory.mkdir(parents=True, exist_ok=True)
    record = {"commit": commit, "gate": gate.record(), "unobserved": reason}
    atomic_write_bytes(
        directory / f"gate-{ordinal:03d}.unobserved.json",
        json.dumps(record, sort_keys=True).encode(),
    )


def _unobserved_detail(
    gates: Collection[SelectedGate], outputs: Iterable[Path], commit: str
) -> str:
    """Each gate without an observation, and the reason its run recorded."""
    from tools.molt_dev_gates import display, gate_evidence_directories

    reasons: dict[SelectedGate, Unobserved] = {}
    for output in outputs:
        for directory in gate_evidence_directories(output):
            for path in directory.glob("gate-*.unobserved.json"):
                record = json.loads(path.read_bytes())
                if record["commit"] == commit:
                    gate = SelectedGate.from_record(record["gate"])
                    reasons[gate] = Unobserved(record["unobserved"])
    return "".join(
        f"\n{display(gate.command)}: {reasons.get(gate, 'no reason recorded')}"
        for gate in sorted(gates, key=lambda gate: display(gate.command))
    )


def record_memory_stop(
    gate: SelectedGate, ordinal: int, directory: Path, commit: str, stop: GateMemoryStop
) -> None:
    _write_unit(
        gate,
        directory,
        f"gate-{ordinal:03d}",
        commit,
        FailureKind.GATE,
        [(gate_key(gate), asdict(stop))],
        [],
    )


def _write_unit(
    gate: SelectedGate,
    directory: Path,
    name: str,
    commit: str,
    kind: FailureKind,
    failures: list[tuple[str, str | dict[str, object] | None]],
    called: list[str],
    *,
    skipped: Sequence[str] = (),
    pytest_grant: PytestGrant | None = None,
) -> None:
    from molt.file_publication import atomic_write_bytes

    record = {
        "commit": commit,
        "gate": gate.record(),
        "cell": execution_cell(gate),
        "kind": kind,
        "failed": failures,
        "passed": called,
        "skipped": list(skipped),
        "pytest_grant": asdict(pytest_grant) if pytest_grant else None,
    }
    atomic_write_bytes(
        directory / f"{name}.failure-units.json",
        json.dumps(record, sort_keys=True).encode(),
    )


def execution_cell(gate: SelectedGate) -> str:
    from molt.native_target import resolve_native_target_spec

    return json.dumps(
        [
            resolve_native_target_spec(None).triple,
            platform.python_version(),
            gate.backend_profile,
            gate.cells,
        ]
    )


def restore_unit(
    record: object,
    gate: SelectedGate,
    commit: str,
    directory: Path,
    ordinal: int,
    *,
    passed: bool,
) -> bool:
    """A shared result key alone cannot prove execution on this exact revision."""
    from molt.file_publication import atomic_write_bytes

    if not isinstance(record, dict) or record.get("commit") != commit:
        return False
    failed = record.get("failed")
    if not isinstance(failed, list) or bool(failed) == passed:
        return False
    if record.get("cell") != execution_cell(gate):
        return False
    called = record.get("passed")
    # A record from before the skipped list cannot answer a lost pass. Replay.
    skipped = record.get("skipped")
    if not all(
        isinstance(nodes, list) and all(isinstance(node, str) for node in nodes)
        for nodes in (called, skipped)
    ):
        return False
    try:
        if (
            PytestGrant.read(record) != gate.pytest_grant
            and gate.pytest_grant is not None
        ):
            return False
        if SelectedGate.from_record(record["gate"]) != gate:
            return False
        kind = FailureKind(record["kind"])
        for subject, observation in failed:
            if not isinstance(subject, str) or not subject:
                return False
            observed = _read_observation(observation, kind)
            if _cargo_test(gate) and not isinstance(
                observed, CargoFailure | ResourceObservation
            ):
                return False
        if _cargo_test(gate) and passed and not called:
            # Older passes have only a command result. Replay for the names.
            return False
    except (KeyError, TypeError, ValueError, AttributeError):
        return False
    atomic_write_bytes(
        directory / f"gate-{ordinal:03d}.failure-units.json",
        json.dumps(record, sort_keys=True).encode(),
    )
    return True


def _read_observation(
    value: str | dict[str, object] | None, kind: FailureKind
) -> Observation:
    if value is None and kind is FailureKind.TEST:
        return None
    if isinstance(value, str):
        return value
    match value:
        case {"rust_test": str(test)} if kind is FailureKind.GATE and test:
            return CargoFailure(test)
        case {"program": str(program)} if kind is FailureKind.GATE and program:
            return ProgramFailure(program)
        case {"uncollected": str(collector)} if kind is FailureKind.TEST and collector:
            return Uncollected(collector)
        case {
            "first_peak_bytes": int(first),
            "replay_peak_bytes": int(replay),
            "requires_cases": bool(cases),
        }:
            return GateMemoryStop(first, replay, cases)
        case {"timed_out": list(expired), "other_failed": list(others)}:
            return GateTimeout(tuple(expired), tuple(others))
        case _:
            raise ValueError("invalid resource observation")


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
                        _read_observation(observation, kind),
                    )
                    for subject, observation in record["failed"]
                ),
                frozenset(record["passed"]),
                PytestGrant.read(record),
                frozenset(record["skipped"]),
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
