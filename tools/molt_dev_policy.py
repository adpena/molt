"""The local landing gate policy: rules, their selection and binding.

``tools/proof_plan.toml`` declares the always gates and the local rules. A rule
matches a landing through the paths it globs or, for the plan file itself,
through the plan entries it claims with ``plan_entities``: an edit to the plan
selects only the rules that read what it changed (HF-457). Tests are selected
by what they read: ``tools/test_dependency_graph.py`` derives direct readers
for presubmit and the transitive closure for postsubmit. The test's proof cell
supplies its targets and toolchains. Rules keep the gates, the curated cohorts
of files whose cells need builds, and the edges the graph cannot derive.
``integrate``, the land precheck and the queue select through
``select_landing_gates``, the one selection authority.
"""

from __future__ import annotations

import shlex
import tomllib
from collections.abc import Callable, Collection, Iterable, Mapping, Sequence
from dataclasses import asdict, dataclass, field, fields, replace
from enum import StrEnum
from pathlib import Path
from types import MappingProxyType
from typing import TYPE_CHECKING, Any, Final, assert_never

from tools.proof_plan import CellId, LandingModeName, prerequisite_cell

from molt.process_environment import ProcessEnvironment
from tools.dirty_tree_policy import is_ignored as _is_ignored
from tools.git_identity import changed_paths
from tools.landing_receipt import LandingBackendCargoProfile
from tools.proof_plan import CargoTargetAccess, local_rule_paths_from
from tools.driver_errors import EXIT_USAGE, CandidateFailure, DriverError  # noqa: E402

if TYPE_CHECKING:
    from tools.cross_run import ExecutionIdentity
    from molt.lease_cgroup import GateCgroup
    from tools.memory_guard_core.memory_limits import MemoryLease
    from tools.molt_dev import Git
    from tools.test_dependency_graph import (
        DependencyGraph,
        GraphSelection,
        LandingEnvelope,
    )
    from tools.proof_plan import (
        LocalGateDeclaration,
        LocalPytestSelection,
        PlanEntity,
        PytestMemoryUnits,
    )

_REPO_ROOT = Path(__file__).resolve().parents[1]
GATES_CONFIG_NAME = "proof_plan.toml"


class LandingMode(StrEnum):
    PRESUBMIT = "presubmit"
    POSTSUBMIT = "postsubmit"

    @property
    def backend_cargo_profile(self) -> LandingBackendCargoProfile:
        match self:
            case LandingMode.PRESUBMIT:
                return LandingBackendCargoProfile.RELEASE_FAST
            case LandingMode.POSTSUBMIT:
                return LandingBackendCargoProfile.RELEASE

    @property
    def gate_binding(self) -> LandingModeName:
        """The `{landing_mode}` value a gate command binds."""
        match self:
            case LandingMode.PRESUBMIT:
                return "presubmit"
            case LandingMode.POSTSUBMIT:
                return "postsubmit"


class LandingClass(StrEnum):
    """What a lane changes, which orders it in the landing queue (HF-711).

    LEDGER: every changed path is in ``LEDGER_PATHS``, and there is at least
    one. CODE: anything else, including a mixed ledger-plus-code diff.
    """

    LEDGER = "ledger"
    CODE = "code"


# POSIX repository paths, compared with git_identity.changed_paths() output.
# tests/test_molt_dev.py holds them equal to finding_status.LEDGER_PATH and
# gen_finding_ids.OUTPUT; importing those here would bind repository imports.
LEDGER_PATHS: Final[frozenset[str]] = frozenset(
    {
        "docs/agent/V1_HANDOFF_FINDINGS.md",
        "tests/findings/finding_ids.py",
    }
)


def landing_class(changed: Collection[str]) -> LandingClass:
    """LEDGER when the change is nonempty and touches only the ledger paths."""
    if changed and LEDGER_PATHS.issuperset(changed):
        return LandingClass.LEDGER
    return LandingClass.CODE


class _EveryPlanEntity:
    """A plan edit whose changed entries cannot be read: every rule matches."""


EVERY_PLAN_ENTITY = _EveryPlanEntity()


@dataclass
class GateRule:
    name: str
    globs: list[str]
    gates: list[str]
    description: str = ""
    pytest: list[str] = field(default_factory=list)
    # Each selection runs as its own invocation with resolved prerequisites.
    pytest_select: list[LocalPytestSelection] = field(default_factory=list)
    # The plan entries this rule reads (proof_plan.local_rule_plan_claims).
    plan_entities: frozenset[PlanEntity] = frozenset()
    # `land` runs this rule's gates in the lane before it queues the lane.
    precheck: bool = False
    # The consumer gate runs this rule's gates before each commit (HF-937):
    # the lib tests a Rust change reaches, so no path to main skips them.
    commit: bool = False
    # The rule's gates admit the Molt backend, so they wait for the backend
    # prebuild (with_backend_prebuild) as pytest sessions do.
    backend: bool = False
    # The landing modes that select this rule; a postsubmit-only rule is a
    # named obligation presubmit defers (HF-1047).
    modes: tuple[LandingModeName, ...] = ("presubmit", "postsubmit")


# The toolchains of a gate that only reads the candidate's files: linters,
# formatters, type checkers, generators and policy audits. `land` runs those
# gates in the lane before it queues the lane (molt_dev_precheck), with the
# lane's try run: the dependency graph's test cohorts (changed tests and their
# direct readers) and the gates of rules that declare `precheck = true`
# (for example the runtime gate). Other Cargo builds, compiled programs and
# the rules' curated pytest cohorts wait for the queue's batch, which runs
# every selected gate once.
PRECHECK_TOOLCHAINS = frozenset({"generators", "git", "python", "rustfmt", "uv"})


@dataclass(frozen=True)
class PrecheckBudget:
    """The run-time limit of one lane try run, including any allowed retry.

    The static gates and the repairs before them run outside it, and so does
    the wait for a busy host (``TryRunClock``). The try run
    stops at the limit: its running gates are cancelled through
    their guards and later gates never start. `land` names every gate the
    limit refused; the queue's batch still runs each of them.
    """

    seconds: float

    def __post_init__(self) -> None:
        if not self.seconds > 0:
            raise ValueError("a precheck budget must be positive")


# Owner correction, 2026-11-05 19:50Z: presubmit targets 600 s p90 by
# selecting changed tests and their actual readers, never by a larger budget.
# Static/repair wall time remains visible outside this try-run guard; the
# whole-presubmit p90 must be qualified from the retained run measurements.
PRECHECK_BUDGET = PrecheckBudget(seconds=10 * 60)
# The ceiling of one `land --fast` attempt's try run (docs/design/
# landing_queue.md, section 9). A fast landing pushes only a complete run, so
# a refusal at this ceiling fails the landing instead of queueing its gates.
FAST_LANDING_BUDGET = PrecheckBudget(seconds=90 * 60)


@dataclass(frozen=True, slots=True)
class PytestGrant:
    workers: int
    memory_bytes: int

    def __post_init__(self) -> None:
        if type(self.workers) is not int or self.workers < 0:
            raise ValueError("invalid pytest worker count")
        if type(self.memory_bytes) is not int or self.memory_bytes < 1:
            raise ValueError("invalid pytest memory grant")

    @classmethod
    def read(cls, record: Mapping[str, object]) -> PytestGrant | None:
        grant = record.get("pytest_grant")
        if grant is None:
            return None
        if not isinstance(grant, dict) or set(grant) != {"workers", "memory_bytes"}:
            raise ValueError("invalid pytest grant")
        return cls(**grant)


@dataclass(frozen=True)
class SelectedGate:
    command: str | tuple[str, ...]
    toolchains: tuple[str, ...]
    # An always gate is a read-only whole-repository check; the leading run of
    # them executes as one concurrent block (run_selected_gates).
    concurrent: bool = False
    # The merged pytest session or one pytest_select cohort.
    pytest: bool = False
    # Named-node admission never replaces mandatory execution.
    collection_command: tuple[str, ...] | None = None
    cargo_target_access: CargoTargetAccess | None = None
    pinned_assets: tuple[str, ...] = ()
    cells: tuple[str, ...] = ()
    # Its selector runs it in the lane's try run (a graph test cohort or a
    # `precheck = true` rule); static gates qualify by their toolchains alone.
    try_run: bool = False
    # The rules whose `gates` list declares it, in plan order: a rule's later
    # gate may consume an earlier one's build (run_selected_gates).
    rules: tuple[str, ...] = ()
    # A `commit = true` rule declares it: the consumer gate runs it too.
    commit: bool = False
    # A `backend = true` rule declares it: it runs after the backend prebuild.
    backend: bool = False
    backend_profile: LandingBackendCargoProfile | None = None
    # Only paired replays carry a grant. It is part of their cache key.
    pytest_grant: PytestGrant | None = None
    # Only a base replay carries these: the nodes its candidate gate passed,
    # sorted. They decide whether the replay has to run, never what it runs,
    # so they are no part of the gate's identity (landing_verdicts.settled_nodes).
    settled: tuple[str, ...] = field(default=(), compare=False)
    # With them: every node that candidate gate reported, in files the base
    # holds, sorted. A base that collects another set runs
    # (landing_verdicts.reported_nodes).
    known: tuple[str, ...] = field(default=(), compare=False)

    def __post_init__(self) -> None:
        object.__setattr__(
            self,
            "cargo_target_access",
            CargoTargetAccess.resolve(self.toolchains, self.cargo_target_access),
        )

    @property
    def shares_cargo_target(self) -> bool:
        assert self.cargo_target_access is not None
        return self.cargo_target_access.shares_target

    def record(self) -> dict[str, object]:
        record = asdict(self)
        if self.pytest_grant is None:
            del record["pytest_grant"]
        if not self.settled:
            del record["settled"]
            del record["known"]
        return record

    @classmethod
    def from_record(cls, record: Mapping[str, object]) -> SelectedGate:
        grant = PytestGrant.read(record)
        expected = {item.name for item in fields(cls)}
        if grant is None:
            expected.remove("pytest_grant")
        if "settled" not in record:
            expected -= {"settled", "known"}
        if record.keys() != expected:
            raise ValueError("incomplete or unknown gate execution fields")

        def arguments(key: str) -> tuple[str, ...]:
            value = record[key]
            if not isinstance(value, (list, tuple)) or not all(
                isinstance(item, str) for item in value
            ):
                raise ValueError(f"invalid gate arguments for {key}")
            return tuple(value)

        def flag(key: str) -> bool:
            value = record[key]
            if not isinstance(value, bool):
                raise ValueError(f"invalid gate flag {key}")
            return value

        command = record["command"]
        profile = record["backend_profile"]
        return cls(
            command=command if isinstance(command, str) else arguments("command"),
            toolchains=arguments("toolchains"),
            pytest_grant=grant,
            settled=arguments("settled") if "settled" in record else (),
            known=arguments("known") if "settled" in record else (),
            concurrent=flag("concurrent"),
            pytest=flag("pytest"),
            collection_command=(
                None
                if record["collection_command"] is None
                else arguments("collection_command")
            ),
            cargo_target_access=CargoTargetAccess(record["cargo_target_access"]),
            pinned_assets=arguments("pinned_assets"),
            cells=arguments("cells"),
            try_run=flag("try_run"),
            rules=arguments("rules"),
            commit=flag("commit"),
            backend=flag("backend"),
            backend_profile=LandingBackendCargoProfile(profile)
            if profile is not None
            else None,
        )

    def bind_backend_profile(self, profile: LandingBackendCargoProfile) -> SelectedGate:
        if self.backend_profile is None and (
            self.requires_backend or self.command == backend_prebuild_command()
        ):
            return replace(self, backend_profile=profile)
        return self

    @property
    def requires_backend(self) -> bool:
        return self.pytest or self.backend

    @property
    def argv(self) -> tuple[str, ...]:
        return (
            tuple(shlex.split(self.command))
            if isinstance(self.command, str)
            else self.command
        )

    @property
    def differential(self) -> bool:
        """The differential harness, including plan rules and replayed gates."""
        return self.argv[:2] == DIFFERENTIAL_COMMAND

    @property
    def changed_differential(self) -> bool:
        """The presubmit comparison owned by changed_differential_gate."""
        return self.commit and self.differential

    @property
    def differential_programs(self) -> tuple[str, ...]:
        """The program arguments of changed_differential_gate."""
        if not self.changed_differential:
            raise ValueError("expected a changed-program comparison")
        return self.argv[self.argv.index("--jobs") + 2 :]

    @property
    def differential_jobs(self) -> int | None:
        """The jobs a differential command asks for; None leaves it automatic."""
        argv = self.argv
        if not self.differential or "--jobs" not in argv:
            return None
        return int(argv[argv.index("--jobs") + 1])

    def comparing(self, programs: Sequence[str]) -> SelectedGate:
        """This changed-program comparison over ``programs``, one job for each."""
        if not self.changed_differential:
            raise ValueError("expected a changed-program comparison")
        head = self.argv[: self.argv.index("--jobs") + 1]
        return replace(self, command=(*head, str(len(programs)), *programs))

    @property
    def native_corpus(self) -> bool:
        return "native-differential-corpus" in self.rules

    def default_pytest_files(
        self, root: Path, *, skip_slow: bool = False
    ) -> tuple[str, ...]:
        """Known file arguments under the checkout's normal fixture configuration."""
        from molt.pytest_memory_guard_bootstrap import parse_pytest_arguments
        from tools.proof_command_argv import pytest_arguments

        try:
            args = pytest_arguments(self.argv, root=root)
            if args is None or (skip_slow and "--skip-slow" not in args):
                return ()
            parsed = parse_pytest_arguments(args, plugin_options=True)
        except ValueError:
            return ()
        if (
            parsed.pyargs
            or parsed.inifile is not None
            or parsed.override_ini
            or parsed.rootdir is not None
            or parsed.noconftest
            or parsed.confcutdir is not None
            or parsed.plugins
        ):
            return ()
        return tuple(target.path for target in parsed.targets)

    @property
    def static(self) -> bool:
        """A gate that only reads the candidate's files."""
        return (
            not self.requires_backend
            and frozenset(self.toolchains) <= PRECHECK_TOOLCHAINS
        )

    @property
    def precheck(self) -> bool:
        """Whether `land` runs this gate in the lane before queueing it."""
        return self.static or self.try_run


def backend_prebuild_command() -> tuple[str, ...]:
    from molt.backend_executable_names import PREBUILD_ARGS

    return ("python", "-m", "molt.cli", *PREBUILD_ARGS)


def pytest_needs_backend(graph: DependencyGraph, targets: Sequence[str]) -> bool:
    """Omit the producer only for a known selection behind the fixture gate."""
    from tools.test_dependency_graph import function_node

    harness = "tests/conftest.py"
    producer = function_node(harness, "host_syntax_facts")
    guard = function_node(harness, "_host_syntax_facts_gate")
    return not targets or any(
        (inputs := graph.inputs.get(target.partition("::")[0])) is None
        or guard not in inputs.roots
        or producer in inputs.roots
        for target in targets
    )


def with_backend_prebuild(
    gates: Sequence[SelectedGate],
    *,
    config: GateConfig | None = None,
    profile: LandingBackendCargoProfile | None = None,
) -> list[SelectedGate]:
    """Keep the cold producer outside its consumers' test timeouts."""
    command = backend_prebuild_command()

    def reader(gate: SelectedGate) -> bool:
        if gate.backend or not gate.pytest:
            return gate.backend
        if config is None or config.dependency_graph is None:
            return True
        return pytest_needs_backend(
            config.dependency_graph(), gate.default_pytest_files(config.root)
        )

    readers = [gate for gate in gates if reader(gate)]
    if not readers or any(gate.command == command for gate in gates):
        return list(gates)
    prebuild = SelectedGate(
        command,
        ("python", "rustc", "cargo"),
        cargo_target_access=CargoTargetAccess.SHARED,
        try_run=any(gate.try_run for gate in readers),
        backend_profile=profile,
    )
    return [prebuild, *gates]


@dataclass(frozen=True)
class GateEnvironment:
    """One operation's selection, not permission to reuse physical admission."""

    environment: ProcessEnvironment
    python_root: Path | None
    managed: bool
    # The launch's place in its block's memory budget (`BlockMemoryLedger`):
    # its guard's kill limit, set by the executor for one gate launch.
    memory_lease: MemoryLease | None = field(default=None, compare=False)
    # Where the kernel holds the launch to its lease's grant.
    memory_cgroup: GateCgroup | None = field(default=None, compare=False)

    def __post_init__(self) -> None:
        if self.python_root is None and self.managed:
            raise ValueError("an absent gate image cannot be managed")
        if self.python_root is not None and not self.python_root.is_absolute():
            raise ValueError("a prepared gate image must be absolute")

    def overlay(self, values: Mapping[str, str]) -> "GateEnvironment":
        return replace(self, environment=self.environment.updated(values))


class PrerequisiteKind(StrEnum):
    TOOLCHAIN = "toolchain"
    PINNED_ASSET = "pinned asset"
    EXECUTION_CELL = "execution cell"
    EXECUTION_HOST = "answer from host"
    # The gate's least demand is more than its run's class can ever hold.
    HOST_CLASS = "host class"


@dataclass(frozen=True)
class Prerequisite:
    kind: PrerequisiteKind
    name: str
    setup_value: str = ""
    setup_evidence: tuple[str, ...] = ()


@dataclass(frozen=True)
class Runnable:
    command: SelectedGate


@dataclass(frozen=True)
class Deferred:
    command: SelectedGate
    missing: tuple[Prerequisite, ...]
    owner: CellId | None

    @property
    def unanswered(self) -> bool:
        """Every host of this gate's cell is silent. Only such a gate may stay
        unproven in a landing (owner, 2026-12-25)."""
        return bool(self.missing) and all(
            item.kind is PrerequisiteKind.EXECUTION_HOST for item in self.missing
        )

    def record(self) -> dict:
        return {
            "command": self.command.command,
            "missing": [
                {"kind": item.kind.value, "name": item.name} for item in self.missing
            ],
            "owner": self.owner,
        }

    def diagnostic(self) -> str:
        command = self.command.command
        display = shlex.join(command) if isinstance(command, tuple) else command
        missing = ", ".join(f"{item.kind.value} {item.name}" for item in self.missing)
        hints = "; ".join(
            f"provide {item.name}: {item.setup_value}; setup: {', '.join(item.setup_evidence)}"
            for item in self.missing
            if item.kind is PrerequisiteKind.TOOLCHAIN
        )
        return (
            f"deferred (unproven here): {display}; missing: {missing}"
            + (f"; runs in: proof cell {self.owner}" if self.owner else "")
            + (f"; {hints}" if hints else "")
        )


@dataclass(frozen=True)
class NotRun:
    """A gate that its post-submit class cannot hold, so no verdict exists.

    Its declared least memory is more than all that the class holds, or the
    guard stopped it at ``stopped_bytes`` while it ran alone with the class.
    ``floor_bytes`` is that least memory, or the grant that it ran with.
    ``host`` is the farm host (None: the controller's own). While these facts
    stay the same, so does the answer for one commit."""

    gate: SelectedGate
    floor_bytes: int
    class_bytes: int | None
    host: str | None = None
    stopped_bytes: int | None = None

    def diagnostic(self) -> str:
        command = self.gate.command
        display = shlex.join(command) if isinstance(command, tuple) else command
        where = f" on {self.host}" if self.host else ""
        cause = (
            f"it needs at least {self.floor_bytes} bytes"
            if self.stopped_bytes is None
            else f"alone, it was stopped at {self.stopped_bytes} bytes with a "
            f"grant of {self.floor_bytes} bytes"
        )
        return (
            f"not run (unproven): {display}; {cause}; its class{where} holds "
            f"{self.class_bytes} bytes"
        )

    def record(self) -> dict[str, object]:
        return {
            "gate": self.gate.record(),
            "floor_bytes": self.floor_bytes,
            "class_bytes": self.class_bytes,
            "host": self.host,
            "stopped_bytes": self.stopped_bytes,
        }

    @classmethod
    def from_record(cls, record: Mapping[str, Any]) -> NotRun:
        return cls(
            SelectedGate.from_record(record["gate"]),
            record["floor_bytes"],
            record["class_bytes"],
            record["host"],
            record.get("stopped_bytes"),
        )


GateResolution = Runnable | Deferred


@dataclass(frozen=True)
class PreparedGates:
    environments: dict[tuple[str, ...], GateEnvironment]
    fingerprints: dict[str, dict]
    resolutions: tuple[GateResolution, ...]

    def runnable(self) -> list[SelectedGate]:
        gates = []
        for resolution in self.resolutions:
            match resolution:
                case Runnable(command):
                    gates.append(command)
                case Deferred():
                    pass
                case _:
                    assert_never(resolution)
        return gates

    @property
    def deferred(self) -> tuple[Deferred, ...]:
        return tuple(item for item in self.resolutions if isinstance(item, Deferred))

    def joined(self, other: PreparedGates) -> PreparedGates:
        """This preparation and a later one of more gates on the same host."""
        return PreparedGates(
            {**self.environments, **other.environments},
            {**self.fingerprints, **other.fingerprints},
            (*self.resolutions, *other.resolutions),
        )


@dataclass(frozen=True, slots=True)
class PytestOwner:
    targets: Sequence[str]
    toolchains: Sequence[str]
    pinned_assets: Sequence[str] = ()
    command_id: str | None = None
    cell: str | None = None


@dataclass
class GateConfig:
    pytest_memory_units: "PytestMemoryUnits"
    rules: list[GateRule] = field(default_factory=list)
    # Each always gate, in plan order, and the landing modes that run it.
    always: dict[str, tuple[LandingModeName, ...]] = field(default_factory=dict)
    prerequisites: dict[str, LocalGateDeclaration] = field(default_factory=dict)
    prerequisite_policy: dict = field(default_factory=dict)
    root: Path = field(default_factory=lambda: Path(__file__).resolve().parents[1])
    # The checkout's test harness registers --skip-slow. Standalone rule
    # policies can also drive pytest projects without that harness.
    pytest_skip_slow_available: bool = False
    # The proof executor's declared admission: its ceiling and resource classes.
    executor_max_workers: int | None = None
    resource_limits: dict[str, int] = field(default_factory=dict)
    # The plan's proof commands: each test file's cell and envelope.
    commands: tuple[Mapping, ...] = ()
    # The plan's matrix cells; a portability cell verifies one executor
    # identity (OS, architecture, interpreter minor).
    matrix_cells: tuple[Mapping, ...] = ()
    # The farm executors that run this selection, when it leaves the
    # controller; a cell any of them admits is selectable.
    selection: tuple[ExecutionIdentity, ...] | None = None
    pinned_assets: Mapping[str, Mapping] = field(default_factory=dict)
    # The graph that selects tests by what they read. Without one (a driver
    # test's synthetic policy), rules alone select.
    dependency_graph: Callable[[], DependencyGraph] | None = None
    # Presubmit graph cohorts stop at their first failure; `land --fast
    # --keep-going` runs every test instead.
    fail_fast: bool = True
    # The revision the change applies to; with it, presubmit refines a touched
    # module to the definitions the change touches (``direct_readers``).
    change_base: str | None = None
    # Mechanical repairs, in order; `land` applies them before its precheck.
    repair: list[str] = field(default_factory=list)
    # One graph selection per request: the gates it selects and the receipt
    # that names what it left to postsubmit read the same object.
    _graph_selections: dict = field(default_factory=dict, repr=False, compare=False)

    @staticmethod
    def load(path: Path) -> "GateConfig":
        """A policy file; a checkout's own plan selects over its working tree.

        The dependency graph belongs to the checkout that owns the plan, at
        ``tools/proof_plan.toml``. Another manifest file (a driver test's
        synthetic policy) names no checkout, so its rules alone select.
        """
        if not path.exists():
            raise DriverError(
                f"gate manifest missing: {path}. The change-class->gates manifest "
                "is required for `integrate`.",
                code=EXIT_USAGE,
            )
        config = GateConfig.parse(
            path.read_text(encoding="utf-8"), str(path), root=path.parent.parent
        )
        root = config.root
        if path.resolve() == (root / "tools" / GATES_CONFIG_NAME).resolve():
            from tools.test_dependency_graph import cached_graph

            config.dependency_graph = lambda: cached_graph(root)
        return config

    @staticmethod
    def parse(source: str, label: str, *, root: Path | None = None) -> "GateConfig":
        from tools.proof_plan import (
            PytestMemoryUnits,
            always_gates,
            local_gate_commands,
            PlanClaims,
            local_pytest_select_errors,
            local_pytest_selections,
            local_pytest_target_errors,
            local_rule_field_error,
            local_rule_modes,
        )

        root = root or Path(__file__).resolve().parents[1]
        try:
            data = tomllib.loads(source)
        except tomllib.TOMLDecodeError as exc:
            raise DriverError(f"gate manifest is not valid TOML ({label}): {exc}")
        plan_claims = PlanClaims(data, root=root)
        toolchain_names = {
            row["name"]
            for row in data.get("toolchain_policy", [])
            if isinstance(row, dict) and isinstance(row.get("name"), str)
        }
        rules: list[GateRule] = []
        for entry in data.get("rule", []):
            if field_error := local_rule_field_error(entry):
                raise DriverError(field_error)
            name = entry.get("name")
            globs = entry.get("globs")
            gates = entry.get("gates")
            if not isinstance(name, str) or not name:
                raise DriverError(f"gate rule missing string `name`: {entry!r}")
            if not isinstance(globs, list) or not all(
                isinstance(g, str) for g in globs
            ):
                raise DriverError(f"gate rule {name!r} `globs` must be a list of str")
            if not isinstance(gates, list) or not all(
                isinstance(g, str) for g in gates
            ):
                raise DriverError(f"gate rule {name!r} `gates` must be a list of str")
            pytest_targets = entry.get("pytest", [])
            errors = local_pytest_target_errors(name, pytest_targets, root=root)
            errors += local_pytest_select_errors(
                name,
                entry.get("pytest_select", []),
                toolchain_names=toolchain_names,
                root=root,
            )
            try:
                claim_errors, claims = plan_claims.claims(entry)
            except ValueError as exc:
                raise DriverError(f"invalid proof plan ({label}): {exc}") from exc
            errors += claim_errors
            try:
                resolved_selections = local_pytest_selections(entry)
            except (ValueError, TypeError, KeyError) as exc:
                errors.append(f"{name}: {exc}")
                resolved_selections = []
            try:
                derived = local_rule_paths_from(entry, root)
            except ValueError as exc:
                errors.append(str(exc))
                derived = ()
            if errors:
                raise DriverError("\n".join(errors))
            rules.append(
                GateRule(
                    name=name,
                    globs=[*globs, *derived],
                    gates=gates,
                    description=str(entry.get("description", "")),
                    pytest=pytest_targets,
                    pytest_select=resolved_selections,
                    plan_entities=claims,
                    precheck=entry.get("precheck", False),
                    commit=entry.get("commit", False),
                    backend=entry.get("backend", False),
                    modes=local_rule_modes(entry),
                )
            )
        try:
            always = always_gates(data)
        except ValueError as exc:
            raise DriverError(f"invalid gate manifest `always`: {exc}") from exc
        repair = data.get("repair", [])
        if not isinstance(repair, list) or not all(isinstance(g, str) for g in repair):
            raise DriverError("gate manifest `repair` must be a list of str")
        # Repairs rewrite the checkout before any gate runs, so their
        # declaration is proven here, by the plan's own section contract.
        from tools.proof_plan import (
            load_toolchain_policies,
            local_command_section_errors,
        )

        repair_toolchains = data.get("repair_toolchains", [])
        try:
            repair_errors = local_command_section_errors(
                load_toolchain_policies(data, root=root, names=repair_toolchains),
                {"repair": (repair, repair_toolchains)},
            )
        except (ValueError, KeyError, OSError, TypeError) as exc:
            repair_errors = [f"local repair: {exc}"]
        if repair_errors:
            raise DriverError(
                f"invalid repair declaration ({label}): " + "; ".join(repair_errors)
            )
        try:
            memory_units = PytestMemoryUnits(data.get("command", ()), root=root)
            commands = local_gate_commands(data, memory_units=memory_units)
            from tools.proof_plan import load_pinned_assets

            assets = load_pinned_assets(data)
        except ValueError as exc:
            raise DriverError(f"invalid local gate policy: {exc}") from exc
        ceiling = data.get("executor_max_workers")
        if ceiling is not None and (type(ceiling) is not int or ceiling < 1):
            raise DriverError("gate manifest `executor_max_workers` must be positive")
        resource_limits = {
            str(entry["name"]): int(entry["max_parallel"])
            for entry in data.get("resource_policy", [])
        }
        return GateConfig(
            pytest_memory_units=memory_units,
            rules=rules,
            always=always,
            prerequisites=commands,
            prerequisite_policy={"toolchain_policy": data.get("toolchain_policy", [])},
            root=_REPO_ROOT if root is None else root,
            pytest_skip_slow_available=(root / "tests" / "conftest.py").is_file(),
            executor_max_workers=ceiling,
            resource_limits=resource_limits,
            commands=tuple(data.get("command", ())),
            matrix_cells=tuple(data.get("matrix_cell", ())),
            pinned_assets=assets,
            repair=list(repair),
        )

    def graph_selection(
        self,
        touched: list[str],
        *,
        mode: LandingMode = LandingMode.PRESUBMIT,
        recent_failures: Collection[str] = (),
    ) -> GraphSelection | None:
        """The tests that read a touched path, and where each one runs."""
        if self.dependency_graph is None or not (touched or recent_failures):
            return None
        # The provider is part of the request: a reassigned graph is another one.
        key = (
            self.dependency_graph,
            tuple(touched),
            mode,
            tuple(recent_failures),
            self.change_base,
            self.selection,
        )
        if key not in self._graph_selections:
            self._graph_selections[key] = self._compute_graph_selection(
                touched, mode=mode, recent_failures=recent_failures
            )
        return self._graph_selections[key]

    def _compute_graph_selection(
        self,
        touched: list[str],
        *,
        mode: LandingMode,
        recent_failures: Collection[str],
    ) -> GraphSelection:
        from tools.test_dependency_graph import (
            ObservedTestInputs,
            graph_selection,
            observation_context,
            observation_directory,
            observed_test_targets,
        )

        assert self.dependency_graph is not None
        graph = self.dependency_graph()
        qualified = observed_test_targets(self.commands)

        return graph_selection(
            graph,
            touched,
            self.commands,
            mode=mode,
            recent_failures=recent_failures,
            foreign_cells=self.foreign_cells(*(self.selection or ())),
            controller_foreign=self.foreign_cells(),
            base=self.change_base,
            observations=(
                ObservedTestInputs(
                    observation_directory(
                        observation_context(graph.tree, self.commands)
                    ),
                    targets=qualified,
                    guest_only=True,
                    current_inputs=graph.tree.blobs,
                )
                if mode is LandingMode.PRESUBMIT and qualified
                else None
            ),
        )

    def pytest_owners(self) -> Iterable[PytestOwner]:
        """The full plan, including cohorts this change did not trigger."""
        for row in self.commands:
            if targets := row.get("pytest"):
                yield PytestOwner(
                    targets,
                    row["toolchains"],
                    command_id=row["id"],
                    cell=row.get("cell"),
                )
        for rule in self.rules:
            prefix = f"local.{rule.name}.pytest"
            if rule.pytest:
                gate = self.prerequisites[prefix]
                yield PytestOwner(rule.pytest, gate.toolchains, gate.pinned_assets)
            for index, cohort in enumerate(rule.pytest_select):
                gate = self.prerequisites[f"{prefix}-select-{index}"]
                yield PytestOwner(cohort.targets, gate.toolchains, gate.pinned_assets)

    def pytest_requirements(self, tests: Iterable[str]) -> dict[str, list[PytestOwner]]:
        from tools.proof_plan import PytestScope

        owners: dict[str, list[PytestOwner]] = {test: [] for test in tests}
        scope = PytestScope(owners)
        for owner in self.pytest_owners():
            for test in dict.fromkeys(
                match for target in owner.targets for match in scope.overlapping(target)
            ):
                owners[test].append(owner)
        return owners

    def identity(self) -> ExecutionIdentity:
        """This host's executor identity for the checkout's interpreter pin."""
        from molt.native_target import resolve_native_target_spec
        from molt.uv_environment import pinned_python
        from tools.cross_run import ExecutionIdentity

        return ExecutionIdentity.of(
            resolve_native_target_spec(None).triple, pinned_python(self.root)
        )

    def foreign_cells(self, *executors: ExecutionIdentity) -> frozenset[str]:
        """Portability cells none of ``executors`` admits (this host when none
        is given): a cell verifies one executor identity's hosted shells and
        compilers, and admits only an executor equal in OS, architecture and
        interpreter minor."""
        portability = [
            cell for cell in self.matrix_cells if cell.get("profile") == "portability"
        ]
        if not portability:
            # Only a portability cell needs the executor's identity.
            return frozenset()
        identities = executors or (self.identity(),)
        return frozenset(
            str(cell["id"])
            for cell in portability
            if not any(identity.admits(cell) for identity in identities)
        )

    def refused(
        self, executor: ExecutionIdentity, gates: Sequence[SelectedGate]
    ) -> tuple[SelectedGate, ...]:
        """The gates of ``gates`` that ``executor`` cannot run by cell."""
        foreign = self.foreign_cells(executor)
        return tuple(gate for gate in gates if not self.runs_on(gate, foreign))

    def farm_share(
        self, executors: Sequence[ExecutionIdentity], gates: Sequence[SelectedGate]
    ) -> tuple[tuple[SelectedGate, ...], tuple[SelectedGate, ...]]:
        """Split ``gates`` before any admission (deferral is per share): the
        farm's share, which its executor admits, and the gates left out of it
        (``whole_share``). Static gates and gates no farm executor admits by
        cell stay with this host."""
        foreign = self.foreign_cells(*executors)
        return self.whole_share(
            executors,
            [gate for gate in gates if not gate.static and self.runs_on(gate, foreign)],
        )

    def farm_groups(
        self, executors: Sequence[ExecutionIdentity], gates: Sequence[SelectedGate]
    ) -> tuple[tuple[SelectedGate, ...], ...]:
        """Partition before placement. A constrained gate cannot narrow a sibling's hosts."""
        foreign = tuple(self.foreign_cells(identity) for identity in executors)
        groups: dict[tuple[int, ...], list[SelectedGate]] = {}
        for gate in gates:
            if gate.static:
                continue
            allowed = tuple(
                i for i, cells in enumerate(foreign) if self.runs_on(gate, cells)
            )
            if allowed:
                groups.setdefault(allowed, []).append(gate)
        return tuple(tuple(group) for group in groups.values())

    def whole_share(
        self, executors: Sequence[ExecutionIdentity], gates: Sequence[SelectedGate]
    ) -> tuple[tuple[SelectedGate, ...], tuple[SelectedGate, ...]]:
        """The farm share one host can take whole, and the gates left out.

        A share runs on one host that admits every gate (``place_run``).
        When some executor admits all of ``gates``, the share is ``gates``.
        Otherwise each gate an executor refuses is left out, and the share
        is what every executor admits; a gate left out holds no verdict
        unless another executor of the run admits it. A split across farm
        hosts requires separate candidate and replay assignments (HF-629)."""
        if not executors or any(not self.refused(e, gates) for e in executors):
            return tuple(gates), ()
        left = {
            gate for executor in executors for gate in self.refused(executor, gates)
        }
        return (
            tuple(gate for gate in gates if gate not in left),
            tuple(gate for gate in gates if gate in left),
        )

    def admitted_toolchain_names(
        self, gates: Sequence[SelectedGate]
    ) -> tuple[str, ...]:
        """The toolchains ``prepare`` fingerprints when it admits every gate:
        the closure of each gate's declared toolchains. A remote landing's
        request names this set, so its receipt is checked against exactly
        what the remote host admitted (it adds git, for one)."""
        from tools.proof_plan import load_toolchain_policies, toolchain_closure

        gates = tuple(gates)
        names = tuple(dict.fromkeys(name for gate in gates for name in gate.toolchains))
        policies = load_toolchain_policies(
            self.prerequisite_policy, root=self.root, names=names
        )
        return tuple(
            sorted(
                {
                    name
                    for tools in dict.fromkeys(gate.toolchains for gate in gates)
                    for name in toolchain_closure(policies, tools)
                }
            )
        )

    @staticmethod
    def runs_on(gate: SelectedGate, foreign: frozenset[str]) -> bool:
        """Whether a host whose foreign cells are ``foreign`` can run ``gate``:
        a gate bound only to foreign cells runs on another OS's host."""
        return not gate.cells or not set(gate.cells) <= foreign

    def prepare(
        self,
        gates: list[SelectedGate],
        *,
        baseline: Mapping[str, str],
        prepare_python: Callable[[ProcessEnvironment, bool], GateEnvironment],
    ) -> PreparedGates:
        """Prepare selected closures once, then identify the tools they execute.

        ``gates`` is this host's share: the farm's share is split off first
        (``farm_share``) and its executor admits it, so deferral is per share.

        No command spelling grants a source environment. Explicit selectors
        remain obligations even for an empty closure. Aggregate admission never
        supplies a child's compiler projection.
        """
        from tools.proof_plan import (
            admit_toolchains,
            load_toolchain_policies,
            project_toolchains,
            toolchain_closure,
            provision_pinned_assets,
        )
        from tools.venv_exec import venv_python

        try:
            foreign = self.foreign_cells()
            local = [gate for gate in gates if self.runs_on(gate, foreign)]
            absent_assets = provision_pinned_assets(
                self.pinned_assets,
                tuple(
                    dict.fromkeys(name for gate in local for name in gate.pinned_assets)
                ),
                root=self.root,
                environment=baseline,
            )
            names = tuple(
                dict.fromkeys(name for gate in local for name in gate.toolchains)
            )
            policies = load_toolchain_policies(
                self.prerequisite_policy, root=self.root, names=names
            )
            by_name = {policy.name: policy for policy in policies}
            closures = {
                tools: toolchain_closure(policies, tools)
                for tools in dict.fromkeys(gate.toolchains for gate in local)
            }
            needs_python = {
                tools: any(
                    by_name[name].python_identity_role == "environment"
                    for name in closure
                )
                for tools, closure in closures.items()
            }
            selected = prepare_python(
                ProcessEnvironment(baseline), any(needs_python.values())
            )
            explicit = bool(
                baseline.get("MOLT_VENV")
                or baseline.get("UV_PROJECT_ENVIRONMENT", "").strip()
            )
            owners: dict[str, list[str]] = {}
            for gate in local:
                identifiers = [
                    identifier
                    for identifier, declaration in self.prerequisites.items()
                    if declaration.command == gate.command
                ]
                if not identifiers:
                    identifiers = [
                        shlex.join(gate.command)
                        if isinstance(gate.command, tuple)
                        else gate.command
                    ]
                for name in closures[gate.toolchains]:
                    owners.setdefault(name, []).extend(identifiers)
            admitted = admit_toolchains(
                policies,
                tuple(owners),
                environ=selected.environment,
                owners=owners,
                python_executable=(
                    venv_python(selected.python_root)
                    if selected.python_root is not None
                    else None
                ),
                root=self.root,
                defer_absent=True,
            )
            resolutions: list[GateResolution] = []
            tool_owners: dict[frozenset[str], CellId] = {}
            for gate in gates:
                missing = (
                    tuple(
                        Prerequisite(PrerequisiteKind.EXECUTION_CELL, cell)
                        for cell in gate.cells
                    )
                    if not self.runs_on(gate, foreign)
                    else (
                        *(
                            Prerequisite(
                                PrerequisiteKind.TOOLCHAIN,
                                name,
                                str(by_name[name].data.get("setup_value", "")),
                                tuple(by_name[name].data.get("setup_evidence", ())),
                            )
                            for name in closures[gate.toolchains]
                            if name in admitted.absent
                        ),
                        *(
                            Prerequisite(PrerequisiteKind.PINNED_ASSET, name)
                            for name in gate.pinned_assets
                            if name in absent_assets
                        ),
                    )
                )
                if missing:
                    plan = {"matrix_cell": self.matrix_cells, "command": self.commands}
                    candidates = list(gate.cells) or [
                        self.pinned_assets[item.name]["owner"]
                        for item in missing
                        if item.kind is PrerequisiteKind.PINNED_ASSET
                    ]
                    if not candidates:
                        required = frozenset(
                            item.name
                            for item in missing
                            if item.kind is PrerequisiteKind.TOOLCHAIN
                        )
                        if required in tool_owners:
                            candidates = [tool_owners[required]]
                        else:
                            candidates = [
                                row["cell"]
                                for row in self.commands
                                if required
                                <= set(
                                    toolchain_closure(
                                        policies,
                                        (
                                            name
                                            for name in row.get("toolchains", ())
                                            if name in by_name
                                        ),
                                    )
                                )
                            ]
                            if candidates:
                                tool_owners[required] = prerequisite_cell(
                                    plan, candidates[0]
                                )
                    if not candidates:
                        raise ValueError(
                            "deferred command has no declared execution owner"
                        )
                    owner = prerequisite_cell(plan, candidates[0])
                    resolutions.append(Deferred(gate, missing, owner))
                else:
                    resolutions.append(Runnable(gate))
            environments = {}
            runnable_tools = {
                item.command.toolchains
                for item in resolutions
                if isinstance(item, Runnable)
            }
            for tools, closure in closures.items():
                if tools not in runnable_tools:
                    continue
                context = (
                    selected
                    if needs_python[tools] or explicit
                    else GateEnvironment(ProcessEnvironment(baseline), None, False)
                )
                projection = project_toolchains(
                    policies, closure, environ=context.environment, root=self.root
                )
                environments[tools] = context.overlay(projection.delta)
            return PreparedGates(
                environments, admitted.fingerprints, tuple(resolutions)
            )
        except (ValueError, OSError, KeyError) as exc:
            raise DriverError(
                f"selected gate prerequisites failed; executed=0: {exc}"
            ) from exc

    def select(
        self,
        touched: list[str],
        *,
        extra: list[str] | None = None,
        rule_paths: Collection[str] | None = None,
        plan_changes: Collection[PlanEntity] | _EveryPlanEntity | None = None,
        mode: LandingMode = LandingMode.PRESUBMIT,
        recent_failures: Collection[str] = (),
    ) -> tuple[list[SelectedGate], list[GateRule]]:
        """Select commands with their declared prerequisites intact.

        A rule matches the paths it globs. An edit to the plan file matches the
        rules that claim an entry it changed and every rule it changed, so a
        caller that touches the plan must say what changed (``plan_changes``).
        Proven generated-only edits can be omitted from ``rule_paths``. The
        dependency graph and always gates still see the full input.
        Deduplicated commands union their owners' tools. Only rules contributing
        to the merged pytest invocation supply its tools; each selector cohort
        keeps its own. Command binding happens after this policy selection.
        """
        from tools.proof_plan import (
            PLAN_PATH,
            local_pytest_argv,
            local_pytest_collection_argv,
            plan_claim_matches,
        )

        plan_touched = PLAN_PATH in touched
        paths_for_rules = touched if rule_paths is None else rule_paths
        if plan_touched and plan_changes is None:
            raise DriverError(
                f"{PLAN_PATH} changed but its changed entries are unknown; "
                "select through select_landing_gates"
            )

        selected: list[SelectedGate] = []
        indices: dict[tuple[str, tuple[str, ...]], int] = {}
        foreign = (
            self.foreign_cells(*(self.selection or ()))
            if self.matrix_cells
            else frozenset()
        )
        seen_pytest: set[str] = set()
        matched_rules: list[GateRule] = []
        pytest_targets: list[str] = []
        pytest_tools: dict[str, dict[str, None]] = {}
        pytest_access: dict[str, list[CargoTargetAccess]] = {}
        pytest_assets: dict[str, dict[str, None]] = {}
        pytest_index: int | None = None
        pytest_commands: set[str] = set()
        graph_commands: set[str] = set()

        def command_key(command: str | tuple[str, ...]) -> str:
            return command if isinstance(command, str) else shlex.join(command)

        def add(
            command: str | tuple[str, ...],
            tools: tuple[str, ...],
            *,
            concurrent: bool = False,
            pytest: bool = False,
            collection_command: tuple[str, ...] | None = None,
            cargo_target_access: CargoTargetAccess,
            pinned_assets: tuple[str, ...] = (),
            cells: tuple[str, ...] = (),
            try_run: bool = False,
            rules: tuple[str, ...] = (),
            commit: bool = False,
            backend: bool = False,
        ) -> None:
            from tools.proof_command_argv import pytest_arguments

            argv = tuple(shlex.split(command)) if isinstance(command, str) else command
            pytest = pytest or pytest_arguments(argv, root=self.root) is not None
            key = (
                command_key(command),
                cells if cells and set(cells) <= foreign else (),
            )
            if key in indices:
                index = indices[key]
                prior = selected[index]
                selected[index] = replace(
                    prior,
                    toolchains=tuple(dict.fromkeys((*prior.toolchains, *tools))),
                    pytest=prior.pytest or pytest,
                    collection_command=prior.collection_command or collection_command,
                    cargo_target_access=CargoTargetAccess.union(
                        (prior.cargo_target_access, cargo_target_access)
                    ),
                    pinned_assets=tuple(
                        dict.fromkeys((*prior.pinned_assets, *pinned_assets))
                    ),
                    cells=tuple(dict.fromkeys((*prior.cells, *cells))),
                    try_run=prior.try_run or try_run,
                    rules=tuple(dict.fromkeys((*prior.rules, *rules))),
                    commit=prior.commit or commit,
                    backend=prior.backend or backend,
                )
            else:
                indices[key] = len(selected)
                selected.append(
                    SelectedGate(
                        command,
                        tools,
                        concurrent,
                        pytest,
                        collection_command,
                        cargo_target_access,
                        pinned_assets,
                        cells,
                        try_run,
                        rules,
                        commit,
                        backend,
                    )
                )

        def tools(identifier: str) -> tuple[str, ...]:
            return self.prerequisites[identifier].toolchains

        def access(identifier: str) -> CargoTargetAccess:
            return self.prerequisites[identifier].cargo_target_access

        def matches(rule: GateRule) -> bool:
            by_path = any(
                _is_ignored(path, tuple(rule.globs)) for path in paths_for_rules
            )
            by_plan = plan_touched and (
                isinstance(plan_changes, _EveryPlanEntity)
                or (
                    plan_changes is not None
                    and (
                        ("rule", rule.name) in plan_changes
                        or plan_claim_matches(rule.plan_entities, plan_changes)
                    )
                )
            )
            return by_path or by_plan

        rules = [
            rule
            for rule in self.rules
            if mode.gate_binding in rule.modes and matches(rule)
        ]
        # What matched rules already run of each file: () is the whole file.
        rule_scopes: dict[str, set[tuple[str, ...]]] = {}
        for rule in rules:
            for target in rule.pytest:
                if "::" not in target:
                    rule_scopes.setdefault(target, set()).add(())
            for cohort in rule.pytest_select:
                for target in cohort.targets:
                    if "::" not in target:
                        rule_scopes.setdefault(target, set()).add(cohort.select)
        # The graph adds each selected file in its cell's envelope unless a
        # rule already runs the same or a wider scope of it.
        graph_runs: list[tuple[str, LandingEnvelope]] = []
        selection = self.graph_selection(
            touched, mode=mode, recent_failures=recent_failures
        )
        for envelope in selection.run.values() if selection else ():
            for target in envelope.targets:
                scopes = rule_scopes.get(target.partition("::")[0], set())
                if () in scopes or envelope.select in scopes:
                    continue
                graph_runs.append((target, envelope))
        # A direct reader the graph selects that a matched rule already runs
        # is still a direct reader: in presubmit its rule cohort splits, and
        # the readers' part runs in the lane's try run while the rest stays
        # with the batch, which runs both (HF-701: a lane's own tests were
        # left to the batch when a rule curated them).
        readers = (
            {
                target.partition("::")[0]
                for envelope in selection.run.values()
                for target in envelope.targets
            }
            if selection is not None and mode is LandingMode.PRESUBMIT
            else set()
        )

        rule_options = (
            ("--skip-slow",)
            if mode is LandingMode.PRESUBMIT and self.pytest_skip_slow_available
            else ()
        )

        def split(targets) -> list[tuple[list[str], bool]]:
            direct = [t for t in targets if t.partition("::")[0] in readers]
            rest = [t for t in targets if t.partition("::")[0] not in readers]
            return [(part, part is direct) for part in (direct, rest) if part]

        if touched:
            for index, (command, modes) in enumerate(self.always.items()):
                if mode.gate_binding not in modes:
                    continue
                add(
                    command,
                    tools(f"local.always.{index}"),
                    concurrent=True,
                    cargo_target_access=access(f"local.always.{index}"),
                )
        for rule in rules:
            matched_rules.append(rule)
            owner = f"local.{rule.name}"
            for index, command in enumerate(rule.gates):
                add(
                    command,
                    tools(f"{owner}.{index}"),
                    cargo_target_access=access(f"{owner}.{index}"),
                    pinned_assets=self.prerequisites[f"{owner}.{index}"].pinned_assets,
                    try_run=rule.precheck,
                    rules=(rule.name,),
                    commit=rule.commit,
                    backend=rule.backend,
                )
            if rule.pytest:
                if pytest_index is None:
                    pytest_index = len(selected)
                for target in rule.pytest:
                    pytest_tools.setdefault(target, {}).update(
                        dict.fromkeys(tools(f"{owner}.pytest"))
                    )
                    pytest_access.setdefault(target, []).append(
                        access(f"{owner}.pytest")
                    )
                    pytest_assets.setdefault(target, {}).update(
                        dict.fromkeys(
                            self.prerequisites[f"{owner}.pytest"].pinned_assets
                        )
                    )
            for index, cohort in enumerate(rule.pytest_select):
                for part, reads_change in split(cohort.targets):
                    command = local_pytest_argv(
                        part,
                        (*cohort.select, *rule_options),
                        memory_units=self.pytest_memory_units,
                    )
                    pytest_commands.add(command_key(command))
                    add(
                        command,
                        tools(f"{owner}.pytest-select-{index}"),
                        cargo_target_access=access(f"{owner}.pytest-select-{index}"),
                        pytest=True,
                        collection_command=(
                            local_pytest_collection_argv(command)
                            if any("::" in target for target in part)
                            else None
                        ),
                        pinned_assets=self.prerequisites[
                            f"{owner}.pytest-select-{index}"
                        ].pinned_assets,
                        try_run=reads_change,
                    )
            for target in rule.pytest:
                if target not in seen_pytest:
                    seen_pytest.add(target)
                    pytest_targets.append(target)
        # Graph commands keep their failure-first order and fail-fast policy.
        # Rule-owned pytest commands retain their selectors and prerequisites.
        filtered: dict[
            tuple[
                tuple[bool, bool],
                tuple[str, ...],
                bool,
                tuple[str, ...],
                CargoTargetAccess,
                tuple[str, ...],
            ],
            list[str],
        ] = {}
        # The focused rule still runs and collects its literal names with its
        # own toolchain and resource envelope. Leave the graph's first-failure
        # checks and foreign cells alone.
        explicit_nodes: dict[str, list[str]] = {}
        if mode is LandingMode.POSTSUBMIT:
            for target in pytest_targets:
                path, separator, _ = target.partition("::")
                if separator:
                    explicit_nodes.setdefault(path, []).append(target)
        recent_paths = {target.partition("::")[0] for target in recent_failures}
        for target, envelope in graph_runs:
            graph_access = CargoTargetAccess.resolve(envelope.toolchains)
            path = target.partition("::")[0]
            priority = (path not in recent_paths, path not in touched)
            key = (
                priority,
                envelope.select,
                envelope.skip_slow,
                envelope.toolchains,
                graph_access,
                envelope.skip,
            )
            filtered.setdefault(key, []).append(target)
        for (
            (_, select, skip_slow, cohort_tools, cohort_access, skip),
            targets,
        ) in sorted(filtered.items(), key=lambda item: item[0][0]):
            # A build cell's named cases stay with that cell (LandingEnvelope).
            skips = build_skips(skip)
            match mode:
                case LandingMode.PRESUBMIT:
                    # tests/conftest.py skips `slow` tests under --skip-slow; a
                    # skip, unlike -m "not slow", never empties the session.
                    options = (
                        *cohort_options(select, skip_slow, self.fail_fast),
                        *skips,
                    )
                case LandingMode.POSTSUBMIT:
                    options = (*select, *skips)
                case _:
                    assert_never(mode)
            for shard in pytest_shards(targets):
                recorded = (
                    *options,
                    *(
                        f"--molt-skip-selection={node}"
                        for target in shard
                        if not select and target not in recent_paths
                        for node in explicit_nodes.get(target, ())
                    ),
                )
                command = local_pytest_argv(
                    shard, recorded, memory_units=self.pytest_memory_units
                )
                pytest_commands.add(command_key(command))
                graph_commands.add(command_key(command))
                add(
                    command,
                    cohort_tools,
                    cargo_target_access=cohort_access,
                    pytest=True,
                    # Changed tests and their direct readers: the lane's try run.
                    try_run=mode is LandingMode.PRESUBMIT,
                    cells=tuple(
                        dict.fromkeys(
                            cell
                            for target, envelope in graph_runs
                            if target in shard
                            for cell in envelope.cells
                        )
                    ),
                    collection_command=(
                        local_pytest_collection_argv(command)
                        if any("::" in target for target in shard)
                        else None
                    ),
                )
        for envelope in selection.foreign if selection else ():
            add(
                local_pytest_argv(
                    envelope.targets,
                    envelope.select,
                    memory_units=self.pytest_memory_units,
                ),
                envelope.toolchains,
                cargo_target_access=CargoTargetAccess.resolve(envelope.toolchains),
                pytest=True,
                cells=envelope.cells,
            )
        # Extras are raw policy commands, not bound argv or unowned shell text.
        for command in extra or ():
            owners = [
                declaration
                for declaration in self.prerequisites.values()
                if declaration.command == command
            ]
            if not owners:
                raise DriverError(
                    "extra gates lack declared prerequisite custody; declare them in "
                    "proof_plan.toml before selection: " + command
                )
            add(
                command,
                tuple(
                    dict.fromkeys(name for owner in owners for name in owner.toolchains)
                ),
                cargo_target_access=CargoTargetAccess.union(
                    tuple(owner.cargo_target_access for owner in owners)
                ),
                pinned_assets=tuple(
                    dict.fromkeys(
                        asset for owner in owners for asset in owner.pinned_assets
                    )
                ),
            )
        if pytest_index is not None:
            assignments: dict[
                str, tuple[tuple[str, ...], CargoTargetAccess, tuple[str, ...]]
            ] = {}
            for group in self.pytest_memory_units.overlapping_requests(pytest_targets):
                group_tools = tuple(
                    dict.fromkeys(
                        tool for target in group for tool in pytest_tools[target]
                    )
                )
                group_access = CargoTargetAccess.union(
                    tuple(
                        effect for target in group for effect in pytest_access[target]
                    )
                )
                group_assets = tuple(
                    dict.fromkeys(
                        asset for target in group for asset in pytest_assets[target]
                    )
                )
                assignments.update(
                    dict.fromkeys(group, (group_tools, group_access, group_assets))
                )
            cohorts: dict[
                tuple[tuple[str, ...], CargoTargetAccess, tuple[str, ...]], list[str]
            ] = {}
            for target in pytest_targets:
                cohorts.setdefault(assignments[target], []).append(target)
            parts = [
                (key, part, reads_change)
                for key, targets in cohorts.items()
                for part, reads_change in split(targets)
            ]
            # Keep add()'s command indices valid until every deduplication and
            # prerequisite union is complete. Only newly appended cohorts move.
            before_cohorts = len(selected)
            for (
                cohort_tools,
                cohort_access,
                cohort_assets,
            ), targets, reads_change in parts:
                command = local_pytest_argv(
                    targets, rule_options, memory_units=self.pytest_memory_units
                )
                pytest_commands.add(command_key(command))
                # Preserve each literal request; only explicit nodes collect early.
                named_targets = tuple(target for target in targets if "::" in target)
                add(
                    command,
                    cohort_tools,
                    cargo_target_access=cohort_access,
                    pytest=True,
                    pinned_assets=cohort_assets,
                    try_run=reads_change,
                    collection_command=(
                        local_pytest_collection_argv(
                            local_pytest_argv(
                                named_targets,
                                rule_options,
                                memory_units=self.pytest_memory_units,
                            )
                        )
                        if named_targets
                        else None
                    ),
                )
            appended = selected[before_cohorts:]
            del selected[before_cohorts:]
            selected[pytest_index:pytest_index] = appended
        # Run declared source/metadata and compilation controls before Python
        # consumers. This also moves already-required Cargo gates earlier; it
        # adds no commands or builds and preserves each phase's relative order.
        explicit: list[SelectedGate] = []
        graph_consumers: list[SelectedGate] = []
        consumers: list[SelectedGate] = []
        for gate in selected:
            key = command_key(gate.command)
            phase = (
                graph_consumers
                if key in graph_commands
                else (consumers if key in pytest_commands else explicit)
            )
            phase.append(gate)
        selected = explicit + graph_consumers + consumers
        if mode is LandingMode.POSTSUBMIT and self.dependency_graph is not None:
            from tools.proof_command_argv import pytest_arguments, pytest_run_selections
            from tools.test_dependency_graph import (
                OBSERVED_CONTEXT_OPTION,
                OBSERVED_PLUGIN,
                observation_context,
                observed_test_targets,
            )

            qualified = observed_test_targets(self.commands)
            if not qualified:
                return selected, matched_rules
            context = observation_context(self.dependency_graph().tree, self.commands)
            observed_gates = []
            for gate in selected:
                arguments = (
                    pytest_arguments(gate.argv, root=self.root) if gate.pytest else None
                )
                targets = (
                    pytest_run_selections(arguments, root=self.root)
                    if arguments is not None
                    else ()
                )
                subjects = sorted(
                    path
                    for path in qualified
                    if any(
                        path == target.partition("::")[0]
                        or path.startswith(target.rstrip("/") + "/")
                        for target in targets
                    )
                )
                if subjects:
                    options = (
                        "-p",
                        OBSERVED_PLUGIN,
                        OBSERVED_CONTEXT_OPTION,
                        context,
                        *("--molt-observed-target=" + path for path in subjects),
                    )
                    gate = replace(
                        gate,
                        command=(*gate.argv, *options),
                        collection_command=(*gate.collection_command, *options)
                        if gate.collection_command is not None
                        else None,
                    )
                observed_gates.append(gate)
            selected = observed_gates
        return selected, matched_rules

    def cargo_outputs(
        self,
        environments: dict[tuple[str, ...], GateEnvironment],
        gates: Collection[SelectedGate],
    ) -> dict[tuple[str, ...], tuple[Path, ...]]:
        """Shared outputs of the selected writers, not all admitted tools.

        Isolated fixtures and shared selectors admit writes at child spawn.
        An empty selection or a cache hit must never start a disk reclaim.
        A toolchain shared with a writer does not make a read-only gate a writer.
        """
        from molt.cargo_execution_policy import cargo_output_paths

        shared = {
            gate.toolchains
            for gate in gates
            if gate.cargo_target_access is CargoTargetAccess.SHARED
        }
        outputs = {}
        for tools, context in environments.items():
            if tools in shared:
                outputs[tools] = cargo_output_paths(
                    (), cwd=self.root, env=context.environment
                )
        return outputs


# --------------------------------------------------------------------------
# Content marker byte membership
# --------------------------------------------------------------------------


#: Test files per pytest gate. A cohort is sharded into gates of at most this
#: many files: each gate's workers import fewer test modules, its process tree
#: closes quickly, and a failure or a retry costs one shard. Landing attempts
#: 15-17 ran one 300-file cohort: 8.6 GiB, two memory-pressure stops and one
#: indeterminate descendant closure after its tests had passed to 99%.
PYTEST_SHARD_FILES: Final = 40


def pytest_shards(targets: Sequence[str]) -> list[list[str]]:
    """``targets`` in order, cut into shards of at most ``PYTEST_SHARD_FILES``
    files; the nodes of one file stay in one shard."""
    shards: list[list[str]] = []
    files: set[str] = set()
    for target in targets:
        path = target.partition("::")[0]
        if path not in files and len(files) == PYTEST_SHARD_FILES:
            shards.append([])
            files = set()
        if not shards:
            shards.append([])
        files.add(path)
        shards[-1].append(target)
    return shards


def left_to_postsubmit(
    selection: "GraphSelection | None", gates: Sequence[SelectedGate]
) -> tuple[str, ...]:
    """The data readers presubmit leaves to postsubmit (owner 2026-11-06,
    importers only), less any target a selected gate runs anyway: a curated
    rule cohort that runs a node or a whole file covers it here."""
    if selection is None:
        return ()
    ran = {
        argument
        for gate in gates
        if isinstance(gate.command, tuple)
        for argument in gate.command
        if isinstance(argument, str) and argument.startswith("tests/")
    }
    return tuple(
        target
        for target in selection.postsubmit_only
        if target not in ran and target.partition("::")[0] not in ran
    )


# The toolchains a differential program's build and its CPython oracle need.
DIFFERENTIAL_TOOLCHAINS: Final = ("python", "uv", "rustc", "cargo")


def build_skips(nodes: Iterable[str]) -> tuple[str, ...]:
    """Options that omit a build cell's named cases from a landing cohort."""
    return tuple(f"--molt-skip-selection={node}" for node in nodes)


def cohort_options(
    select: Sequence[str], skip_slow: bool, fail_fast: bool = True
) -> tuple[str, ...]:
    """The pytest options a presubmit graph cohort runs with: its result-cache key part."""
    return (
        *select,
        *(("--maxfail=1",) if fail_fast else ()),
        *(("--skip-slow",) if skip_slow else ()),
    )


def changed_differential_programs(
    touched: Collection[str], present: Callable[[str], bool]
) -> tuple[str, ...]:
    """The added or changed differential programs a landing runs itself.

    No rule runs a changed differential program before the push; named lanes
    run fixed lists. On 2026-11-30 a lane landed a new differential that
    failed on every backend, and post-submit found it hours later.
    ``present`` says whether the path exists in the tested commit.
    """
    return tuple(
        sorted(
            path
            for path in touched
            if path.startswith("tests/differential/")
            and path.endswith(".py")
            and present(path)
        )
    )


# Each target needs its own release backend build: native is the Cranelift-only
# backend, llvm the LLVM-enabled one. Presubmit compares on native and
# postsubmit on llvm (HF-1047), so a landing builds one backend. Native comes
# first: in the 60 days to 2026-12-06, 180 main commits changed non-LLVM backend
# sources and 17 changed only LLVM ones (57 both; 498 changed the IR, passes or
# runtime both consume), and its build needs no LLVM toolchain. An LLVM-only
# difference surfaces at postsubmit, which owes every range it has not finished.
DIFFERENTIAL_TARGETS: Final[Mapping[LandingMode, str]] = MappingProxyType(
    {LandingMode.PRESUBMIT: "native", LandingMode.POSTSUBMIT: "llvm"}
)


DIFFERENTIAL_COMMAND = ("python", "tests/molt_diff.py")


def changed_differential_gate(
    programs: Sequence[str], mode: LandingMode
) -> SelectedGate:
    """One gate that compares ``programs`` with CPython on ``mode``'s target.

    It asks for one job for each program. The host's grant bounds the jobs
    that run (``molt_dev_gates._gate_work_demand``).
    """
    return SelectedGate(
        command=(
            *DIFFERENTIAL_COMMAND,
            "--target",
            DIFFERENTIAL_TARGETS[mode],
            "--jobs",
            str(len(programs)),
            *programs,
        ),
        toolchains=DIFFERENTIAL_TOOLCHAINS,
        try_run=mode is LandingMode.PRESUBMIT,
        # The native comparison runs the prebuilt release-fast backend. Unbound,
        # it built a second, `release` backend: 308 s beside the 209 s
        # prebuild on molt-gate run da337ef171 (2026-12-13).
        backend=mode is LandingMode.PRESUBMIT,
        # A changed program is the change's own proof: the consumer gate,
        # which every path runs, compares it before the commit (2026-12-13: a
        # witness landed without its fix and turned the LLVM cell red).
        commit=mode is LandingMode.PRESUBMIT,
    )


def red_test_gates(tests: Sequence[str], config: GateConfig) -> list[SelectedGate]:
    """Replay each literal selection with its own tools and admitted execution cells."""
    from tools.molt_dev_gates import LOCAL_CARGO_GATE_BYTES
    from tools.proof_plan import local_pytest_argv

    portability = {
        cell["id"]
        for cell in config.matrix_cells
        if cell.get("profile") == "portability"
    }
    groups: dict[
        tuple[tuple[str, ...], tuple[str, ...], tuple[str, ...]], list[str]
    ] = {}
    for target, owners in config.pytest_requirements(tests).items():
        tools = dict.fromkeys(DIFFERENTIAL_TOOLCHAINS)
        assets: dict[str, None] = {}
        cells: dict[str, None] = {}
        for owner in owners:
            tools.update(dict.fromkeys(owner.toolchains))
            assets.update(dict.fromkeys(owner.pinned_assets))
            if owner.cell:
                cells[owner.cell] = None
        # A portable file owner cannot admit a node tied to a specific executor.
        restricted = tuple(cell for cell in cells if cell in portability)
        groups.setdefault(
            (tuple(tools), tuple(assets), restricted or tuple(cells)), []
        ).append(target)
    return [
        SelectedGate(
            command=local_pytest_argv(
                targets,
                memory_units=config.pytest_memory_units,
                build_floor_gb=LOCAL_CARGO_GATE_BYTES / 2**30,
            ),
            toolchains=tools_key,
            pinned_assets=pinned,
            cells=admitted,
            pytest=True,
            try_run=True,
        )
        for (tools_key, pinned, admitted), targets in groups.items()
    ]


class FailureKind(StrEnum):
    """What a red main failed."""

    TEST = "test"  # a pytest node id
    GATE = "gate"  # a gate that failed without naming a failing test


@dataclass(frozen=True, slots=True)
class MainFailure:
    """One failure of a postsubmit run: what the next landing must run and
    account for and what the culprit probe reproduces."""

    kind: FailureKind
    # TEST: the node id. GATE: the gate's display form.
    name: str
    # GATE only: the failed gate as postsubmit ran it (bound command).
    gate: SelectedGate | None = None

    def __post_init__(self) -> None:
        if (self.kind is FailureKind.GATE) != (self.gate is not None):
            raise ValueError(f"a {self.kind} failure carries a gate only if GATE")

    def record(self) -> dict[str, object]:
        if self.gate is None:
            return {"kind": self.kind.value, "name": self.name}
        return {
            "kind": self.kind.value,
            "name": self.name,
            **self.gate.record(),
        }

    @classmethod
    def load(cls, record: Mapping[str, object]) -> MainFailure:
        kind = FailureKind(record["kind"])
        if kind is FailureKind.TEST:
            return cls(kind, str(record["name"]))
        if "cargo_target_access" in record:
            gate = SelectedGate.from_record(
                {
                    key: value
                    for key, value in record.items()
                    if key not in ("kind", "name")
                }
            )
            return failed_gate(
                gate.bind_backend_profile(LandingBackendCargoProfile.RELEASE)
            )
        # Durable verdicts published before gate metadata was retained.
        command = record["command"]
        toolchains = record["toolchains"]
        if not isinstance(command, (str, list)) or not isinstance(toolchains, list):
            raise ValueError(f"gate failure record: {record!r}")
        return failed_gate(
            SelectedGate(
                command if isinstance(command, str) else tuple(map(str, command)),
                tuple(map(str, toolchains)),
            ).bind_backend_profile(LandingBackendCargoProfile.RELEASE)
        )


def failed_gate(gate: SelectedGate) -> MainFailure:
    """A failed gate as a red main's obligation: a landing reruns it in its
    try run."""
    command = gate.command
    name = command if isinstance(command, str) else shlex.join(command)
    return MainFailure(
        FailureKind.GATE,
        name,
        replace(gate, try_run=True),
    )


def main_failures(
    tests: Sequence[str],
    gates: Sequence[SelectedGate],
    *,
    runs_pytest: Callable[[SelectedGate], bool],
    whole_gates: Collection[SelectedGate] = (),
) -> tuple[MainFailure, ...]:
    """A postsubmit run's failures: each failing test its JUnit names, then
    each failed gate. A failed pytest gate is its failing tests; it is named
    itself if no test failed or a whole-gate obligation survived a stop,
    even when another gate supplied failing nodes."""
    return (
        *(MainFailure(FailureKind.TEST, test) for test in tests),
        *(
            failed_gate(gate)
            for gate in gates
            if gate in whole_gates or not (tests and runs_pytest(gate))
        ),
    )


def _red_gate_execution(gate: SelectedGate) -> SelectedGate:
    """Compare the work covered by a passed gate with the recorded obligation."""
    command = gate.command
    # The generated differential command has an explicit target and case list.
    # Its worker count changes scheduling only. Keep the whole recorded cohort
    # owed until it can publish a per-case failure.
    if (
        isinstance(command, tuple)
        and len(command) > 6
        and command[:2] == DIFFERENTIAL_COMMAND
        and command[2] == "--target"
        and command[4] == "--jobs"
        and command[5].isascii()
        and command[5].isdecimal()
        and command[5].lstrip("0")
    ):
        command = (*command[:4], *command[6:])
    return replace(
        gate, command=command, rules=(), concurrent=False, commit=False, try_run=True
    )


def uncovered_red_failures(
    red: Sequence[MainFailure], gates: Sequence[SelectedGate]
) -> tuple[MainFailure, ...]:
    """The failures of a red main that none of ``gates`` covers in precheck.

    A precheck gate covers a test when its command names the test's node or
    its file, and a failed gate when it is that gate. A postsubmit-only gate
    cannot satisfy the publication check.
    """
    precheck = [gate for gate in gates if gate.precheck]
    ran = {
        argument
        for gate in precheck
        for argument in gate.argv
        if argument.startswith("tests/")
    }
    executions = {_red_gate_execution(gate) for gate in precheck}
    return tuple(
        failure
        for failure in red
        if (
            failure.name not in ran and failure.name.partition("::")[0] not in ran
            if failure.gate is None
            else _red_gate_execution(failure.gate) not in executions
        )
    )


@dataclass(frozen=True, slots=True)
class TestCollection:
    absent: frozenset[str]
    broken: frozenset[str]


def _uncollected_tests(repo: Path, names: Sequence[str]) -> TestCollection:
    """The node ids that pytest collection of ``repo`` no longer finds.

    One ``--collect-only`` over the ids' files lists every collectable node,
    parameter cases included; an id missing from a file that collected
    cleanly is gone. A file that fails to import or parse removes nothing,
    and neither does a collection run that did not complete; each is named.

    Collection imports the checkout's test modules, so it runs in the
    environment that checkout's gates run in. The controller's own
    interpreter judges a change and carries none of its dependencies."""
    import os

    from tools.molt_dev import _gate_environment, prepare_gate_environment
    from tools.molt_dev_common import _COMMANDS

    root = repo.resolve()
    files = sorted({name.partition("::")[0] for name in names})
    context = prepare_gate_environment(
        root, ProcessEnvironment(os.environ), requires_python=True
    )
    command, selected = _gate_environment(
        (
            "python",
            "-B",
            "-m",
            "pytest",
            "--collect-only",
            "-q",
            "--rootdir",
            str(root),
            "--continue-on-collection-errors",
            "-p",
            "no:cacheprovider",
            *files,
        ),
        root,
        context,
    )
    env = dict(selected)
    env["PYTHONPATH"] = os.pathsep.join((str(root), str(root / "src")))
    collected = _COMMANDS.run(
        list(command),
        cwd=root,
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=600,
    )
    lines = collected.stdout.splitlines()
    # 0: collected; 1: collected with a collection error (reported per file).
    if collected.returncode not in (0, 1):
        detail = next((line for line in reversed(lines) if line.strip()), "no output")
        print(
            f"    WARN: red-test collection in {root} exited "
            f"{collected.returncode} and proves no absence: {detail}"
        )
        return TestCollection(frozenset(), frozenset(files))
    return _collection_result(names, lines)


def _collection_result(names: Sequence[str], lines: Sequence[str]) -> TestCollection:
    files = {name.partition("::")[0] for name in names}
    nodes = {line.strip() for line in lines if "::" in line}
    broken = {
        path
        for path in files
        if any(line.startswith(f"ERROR {path}") for line in lines)
    }
    for path in sorted(broken):
        cause = next(
            (line[1:].strip() for line in lines if line.startswith("E ")),
            "import error",
        )
        print(f"    WARN: {path} did not collect and proves no absence: {cause}")
    absent = frozenset(
        name
        for name in names
        if name.partition("::")[0] not in broken and name not in nodes
    )
    return TestCollection(absent, frozenset(broken))


def collect_red_tests(git: Git, head: str, names: Sequence[str]) -> TestCollection:
    """Distinguish absent nodes from files that failed collection at ``head``.

    Recent failures can predate the base. Collection decides which nodes
    can run, including parameter cases. It cannot attribute a deletion.
    """
    if not names:
        return TestCollection(frozenset(), frozenset())
    if git._run(["diff", "--quiet", head, "--"], check=False).returncode != 0:
        raise DriverError(
            f"red-test collection needs the tree of {head[:12]} in {git.repo}"
        )
    paths = sorted({name.partition("::")[0] for name in names})
    present = set(
        git._run(
            ["ls-tree", "-r", "-z", "--name-only", head, "--", *paths]
        ).stdout.split("\0")
    )
    removed = {name for name in names if name.partition("::")[0] not in present}
    nodes = sorted({name for name in names if "::" in name} - removed)
    if not nodes:
        return TestCollection(frozenset(removed), frozenset())
    collected = _uncollected_tests(git.repo, nodes)
    return TestCollection(collected.absent.union(removed), collected.broken)


def changed_test_files(git: Git, base: str, head: str, status: str) -> set[str]:
    """The test files ``head`` changed over ``base`` with a diff status in ``status``."""
    return set(
        git._run(
            [
                "diff",
                "--no-renames",
                "--name-only",
                f"--diff-filter={status}",
                "-z",
                base,
                head,
                "--",
                "tests/test_*.py",
                "tests/**/test_*.py",
            ]
        ).stdout.split("\0")
    ) - {""}


def modified_test_targets(
    git: Git, base: str, head: str, selected: Iterable[str]
) -> tuple[str, ...]:
    """What a comparison runs of each test file ``head`` modified over ``base``.

    ``selected`` is the dependency graph's selection for the change, and the
    graph decides. It names single tests of a file only when the change is
    the bodies of that file's own tests and nothing else the file reads
    changed. Both revisions then collect the same IDs, so no case can leave
    the file unseen. A file the graph names whole, or does not name, stands
    whole."""
    chosen: dict[str, list[str]] = {}
    for target in selected:
        chosen.setdefault(target.partition("::")[0], []).append(target)
    targets: list[str] = []
    for path in sorted(changed_test_files(git, base, head, "M")):
        own = chosen.get(path, [path])
        targets.extend([path] if path in own else own)
    return tuple(targets)


def red_failure_gates(
    failures: Sequence[MainFailure], config: GateConfig, *, upstream_commit: str
) -> list[SelectedGate]:
    """The gates that run ``failures``, each failed gate as itself.

    A test that a rule's declared gate runs reruns with all of that rule's
    gates in plan order, so the products it reads are built first. The other
    tests share a try-run pytest gate only for identical prerequisites."""
    from tools.proof_command_argv import pytest_arguments
    from tools.proof_plan import bind_local_gate_command

    tests = [failure.name for failure in failures if failure.gate is None]
    owned: set[str] = set()
    declared: list[SelectedGate] = []
    binding = LandingMode.PRESUBMIT.gate_binding
    for rule in config.rules:
        if binding not in rule.modes:
            continue
        argvs = [
            tuple(shlex.split(command)) if isinstance(command, str) else command
            for command in rule.gates
        ]
        named = {
            test
            for test in tests
            if any(test in argv or test.partition("::")[0] in argv for argv in argvs)
        }
        if not named:
            continue
        owned |= named
        for index, (command, argv) in enumerate(zip(rule.gates, argvs)):
            prerequisite = config.prerequisites[f"local.{rule.name}.{index}"]
            declared.append(
                SelectedGate(
                    bind_local_gate_command(
                        command, upstream_commit=upstream_commit, landing_mode=binding
                    ),
                    prerequisite.toolchains,
                    pytest=pytest_arguments(argv, root=config.root) is not None,
                    cargo_target_access=prerequisite.cargo_target_access,
                    pinned_assets=prerequisite.pinned_assets,
                    try_run=True,
                    rules=(rule.name,),
                    commit=rule.commit,
                    backend=rule.backend,
                )
            )
    rest = [test for test in tests if test not in owned]
    return [
        *red_test_gates(rest, config),
        *dict.fromkeys(declared),
        *(failure.gate for failure in failures if failure.gate is not None),
    ]


def landing_gate_config(git: Git, repo: Path, commit: str) -> tuple[str, GateConfig]:
    """The gate policy text of ``commit`` and its parsed configuration."""
    policy = git._run(["show", f"{commit}:tools/{GATES_CONFIG_NAME}"]).stdout
    try:
        config = GateConfig.parse(
            policy, f"{commit}:tools/{GATES_CONFIG_NAME}", root=repo
        )
    except DriverError as exc:
        # The selected commit's own gate policy is invalid.
        raise CandidateFailure(str(exc), code=exc.code) from exc
    return policy, config


def _bind_cargo_reach(
    gates: list[SelectedGate], repo: Path, touched: Collection[str]
) -> list[SelectedGate]:
    """Keep the changed-package selectors, even when no child can write.

    Use the conservative reach before Cargo.lock narrowing. A plan edit
    alone can select the rules. It cannot create a package for them to build.
    """
    from tools.cargo_reach import Workspace, reach

    change = reach(Workspace.load(repo), touched)
    if change.packages or change.projects or change.whole_workspace or change.toolchain:
        return gates
    return [
        replace(gate, cargo_target_access=CargoTargetAccess.NONE)
        if gate.cargo_target_access is CargoTargetAccess.SHARED_CHILD
        else gate
        for gate in gates
    ]


def select_landing_gates(
    git: Git,
    repo: Path,
    commit: str,
    upstream: str | None,
    *,
    extra: list[str],
    mode: LandingMode = LandingMode.PRESUBMIT,
    recent_failures: Collection[str] = (),
    diff_base: str | None = None,
    trigger_paths: list[str] | None = None,
    fail_fast: bool = True,
    comparison: bool = False,
    execution: tuple[ExecutionIdentity, ...] | None = None,
) -> tuple[str, GateConfig, list[str], list[SelectedGate], list[GateRule]]:
    """The policy, touched paths and bound gates of ``commit`` over ``upstream``.

    Policy comes from the same immutable commit whose clean source executes it.
    A replay may select the upstream move's trigger paths through that policy
    and dependency graph. Without a known green base, postsubmit selects every
    tracked input.
    ``{integration_upstream_commit}`` binds to ``diff_base`` when given, else
    to ``upstream``: postsubmit selects over everything since the last green
    main but measures its diff-relative gates (added lines, changed crates,
    commit attribution) from the main it last observed, so a red streak does
    not widen them to every commit since green.
    """
    if upstream is None and mode is not LandingMode.POSTSUBMIT:
        raise DriverError(
            "presubmit selection requires an upstream commit", code=EXIT_USAGE
        )
    policy, config = landing_gate_config(git, repo, commit)
    config.selection = execution
    if trigger_paths is not None:
        touched = trigger_paths
    elif upstream is None:
        touched = [
            path
            for path in git._run(
                ["ls-tree", "--full-tree", "--name-only", "-r", "-z", commit]
            ).stdout.split("\0")
            if path
        ]
    else:
        touched = changed_paths(
            upstream, commit, run_git=lambda arguments: git._run(arguments).stdout
        )
    from tools.proof_plan import PLAN_PATH, bind_local_gate_command
    from tools.test_dependency_graph import cached_graph

    profile = mode.backend_cargo_profile
    # The selected commit's tree, read through Git objects: what executes.
    config.dependency_graph = lambda: cached_graph(repo, commit=commit)
    config.fail_fast = fail_fast
    # Postsubmit (no upstream) selects every tracked input; nothing to refine.
    config.change_base = upstream

    plan_changes = None
    if upstream is None:
        plan_changes = EVERY_PLAN_ENTITY
    elif PLAN_PATH in touched:
        plan_changes = _plan_changes(git, upstream, policy)
    rule_paths = touched
    if mode is LandingMode.PRESUBMIT and upstream is not None:
        from tools.perf_methodology import AUTHORITY_PATH, only_lock_fields_changed

        if AUTHORITY_PATH in touched:
            baseline = git._run(["show", f"{upstream}:{AUTHORITY_PATH}"], check=False)
            candidate = git._run(["show", f"{commit}:{AUTHORITY_PATH}"], check=False)
            if (
                baseline.returncode == candidate.returncode == 0
                and only_lock_fields_changed(baseline.stdout, candidate.stdout)
            ):
                rule_paths = [path for path in touched if path != AUTHORITY_PATH]
    gates, matched_rules = config.select(
        touched,
        extra=extra,
        rule_paths=rule_paths,
        plan_changes=plan_changes,
        mode=mode,
        recent_failures=recent_failures,
    )
    # The full corpus publishes program outcomes independently of trunk
    # qualification. Split before inferring the verdict's backend producers.
    if mode is LandingMode.POSTSUBMIT:
        gates = [gate for gate in gates if not gate.native_corpus]
    # A synthetic trigger set or another checkout cannot prove the absence
    # of writes at the selector's actual base and tip. Preserve its budget.
    if (
        upstream is not None
        and trigger_paths is None
        and diff_base in (None, upstream)
        and any(g.cargo_target_access is CargoTargetAccess.SHARED_CHILD for g in gates)
        and git.head_sha() == commit
    ):
        gates = _bind_cargo_reach(gates, repo, touched)
    if upstream is not None:
        programs = changed_differential_programs(
            touched,
            lambda path: (
                git._run(["cat-file", "-e", f"{commit}:{path}"], check=False).returncode
                == 0
            ),
        )
        if programs:
            gates.append(changed_differential_gate(programs, mode))
    # A comparison replays the candidate's commands on the base. Give each
    # modified test file a command here, or a case that left it has no
    # base run. The graph's own selection says how much of the file.
    if comparison and upstream is not None and trigger_paths is None:
        selection = config.graph_selection(
            touched, mode=mode, recent_failures=recent_failures
        )
        modified = uncovered_red_failures(
            [
                MainFailure(FailureKind.TEST, target)
                for target in modified_test_targets(
                    git, upstream, commit, selection.selected if selection else ()
                )
            ],
            gates,
        )
        gates.extend(
            gate
            for gate in red_failure_gates(modified, config, upstream_commit=upstream)
            if gate not in gates
        )
    try:
        gates = [
            replace(
                gate,
                command=bind_local_gate_command(
                    gate.command,
                    upstream_commit=diff_base or upstream or commit,
                    landing_mode=mode.gate_binding,
                ),
                collection_command=(
                    bind_local_gate_command(
                        gate.collection_command,
                        upstream_commit=diff_base or upstream or commit,
                        landing_mode=mode.gate_binding,
                    )
                    if gate.collection_command is not None
                    else None
                ),
            )
            for gate in gates
        ]
    except ValueError as exc:
        raise CandidateFailure(
            f"invalid local gate binding; executed=0: {exc}"
        ) from exc
    bound = [gate.bind_backend_profile(profile) for gate in gates]
    return (
        policy,
        config,
        touched,
        with_backend_prebuild(bound, config=config, profile=profile),
        matched_rules,
    )


def _plan_changes(
    git: Git, upstream: str, policy: str
) -> frozenset[PlanEntity] | _EveryPlanEntity:
    """The plan entries ``policy`` changed over ``upstream``'s plan. Without a
    readable pair of plans the change is unknown, and every rule matches."""
    from tools.proof_plan import changed_plan_entities

    shown = git._run(["show", f"{upstream}:tools/{GATES_CONFIG_NAME}"], check=False)
    if shown.returncode != 0:
        return EVERY_PLAN_ENTITY
    try:
        return changed_plan_entities(tomllib.loads(shown.stdout), tomllib.loads(policy))
    except (tomllib.TOMLDecodeError, ValueError):
        return EVERY_PLAN_ENTITY
