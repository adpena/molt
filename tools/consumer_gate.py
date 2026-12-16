#!/usr/bin/env python3
"""Run a change's static gates and first-hop importer tests before commit.

``run -- PATHS`` first runs the static gates the landing selects for the
change (the repository-wide policy checks that read every file as data, which
no importer trace selects), then traces the change with
``tools/test_dependency_graph.py`` (first-hop importers and data readers),
prints cohort counts (use ``--verbose`` for the file lists), runs the importer
test files with this checkout's interpreter, and records a receipt
for the exact tree the commit would produce: ``HEAD`` plus the working-tree
bytes of ``PATHS``, which is what ``git commit --only -- PATHS`` commits. A
failed run records a failure receipt naming what failed; it proves nothing,
and ``tools/gate_yield.py`` counts it as the gate's pre-commit catch.

``check -- PATHS`` refuses (exit 1) unless a passing receipt exists for that
tree; it reads no test and runs nothing. A change that touches only generator
outputs (``tools/generator_manifest.toml``) needs no receipt: the generator
gates check those bytes.

Presubmit runs admitted importers. A deferred group remains owed at landing
and never counts toward the receipt's importer coverage. An exact committed
tree also runs landing-selected commands for data readers and tests that need build artifacts. Remaining
data readers run in postsubmit. The receipt records the commands that ran.
Prior art: pytest-testmon and Bazel ``rdeps`` select tests by dependency; this
tool only moves that selection before the commit.
"""

from __future__ import annotations

import argparse
import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
from collections.abc import Callable, Iterator, Mapping, Sequence
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import TYPE_CHECKING

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

ROOT = bind_repository_imports(__file__)

from tools import gate_result_cache  # noqa: E402
from tools.command_execution import CommandExecutor  # noqa: E402
from tools.proof_command_argv import proof_child_environment  # noqa: E402

if TYPE_CHECKING:
    from molt.host_capacity import Demand
    from tools.test_dependency_graph import DependencyGraph
    from tools.landing_receipt import LandingBackendCargoProfile
    from tools.molt_dev_policy import GateConfig, SelectedGate
    from tools.trunk_landing import RemoteRun

# Git probes and the importer-test child run under the developer-test guard.
_COMMANDS = CommandExecutor.for_file(__file__, stem="MOLT_DEV_TEST")
# The importer run holds a share of the host (``host_capacity``). Unbounded,
# one hung test held it for 37 minutes at 0% CPU on 2026-11-17 and every
# other lane's gate queued behind it. Presubmit's p90 target is 10 minutes;
# three times that is a hang, not a slow suite. pytest's
# ``faulthandler_timeout`` (pyproject) dumps the stuck test's stacks first.
IMPORTER_RUN_TIMEOUT_S = 1800
# Each rerun (alone, then on the base) runs at most RERUN_LIMIT tests, about a
# minute each alone under load. Unbounded, the base rerun's hung backend
# daemon held the host slot for 41 minutes on 2026-11-18, the same queueing
# the importer bound above was added for.
RERUN_TIMEOUT_S = 600

SCHEMA = "molt.consumer-receipt.v1"


def _git(root: Path, *args: str, env: dict[str, str] | None = None) -> str:
    return _COMMANDS.run(
        ["git", "-C", str(root), *args],
        check=True,
        capture_output=True,
        text=True,
        env=env,
        encoding="utf-8",
    ).stdout.strip()


def commit_tree(root: Path, paths: list[str]) -> str:
    """The tree ``git commit --only -- paths`` would record: HEAD plus the
    working-tree bytes of ``paths`` (a deleted path is removed).

    A path absent from both the working tree and HEAD (a deletion already
    committed) changes nothing; ``git add`` would refuse it as unmatched.
    """
    with tempfile.TemporaryDirectory(prefix="molt-consumer-gate-") as scratch:
        env = dict(os.environ, GIT_INDEX_FILE=str(Path(scratch) / "index"))
        _git(root, "read-tree", "HEAD", env=env)
        tracked = set(
            _git(root, "ls-files", "-z", "--", *paths, env=env).split("\0")
            if paths
            else ()
        )
        present = [
            path for path in paths if os.path.lexists(root / path) or path in tracked
        ]
        if present:
            _git(root, "add", "--all", "--", *present, env=env)
        return _git(root, "write-tree", env=env)


def changed_paths(root: Path, tree: str, *, base: str = "HEAD") -> list[str]:
    output = _git(root, "diff", "--name-only", base, tree)
    return [line for line in output.splitlines() if line]


def generator_outputs(root: Path) -> frozenset[str]:
    manifest = tomllib.loads(
        (root / "tools/generator_manifest.toml").read_text(encoding="utf-8")
    )
    return frozenset(
        output for row in manifest.get("generator", []) for output in row["outputs"]
    )


def receipt_path(root: Path, tree: str) -> Path:
    common = Path(_git(root, "rev-parse", "--path-format=absolute", "--git-common-dir"))
    return common / "molt" / "consumer-receipts" / f"{tree}.json"


def junit_path(root: Path, tree: str) -> Path:
    """The importer run's JUnit report, in the integration evidence store
    (storage authority: durable gate receipts and streams), so the tests the
    gate executed stay readable beside the landings' own; the receipt names
    it."""
    from molt.dx import storage_path

    return (
        storage_path(root, "integration-receipts", os.environ)
        / f"{tree}.consumer.d"
        / "junit.xml"
    )


def passing_receipt(root: Path, tree: str) -> dict | None:
    """The receipt of a passing run over ``tree``, or None. A failed run
    leaves a receipt too (``status = "failure"``), so ``tools/gate_yield.py``
    counts the defects the gate caught before a commit; it proves nothing."""
    try:
        payload = json.loads(receipt_path(root, tree).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if (
        not isinstance(payload, dict)
        or payload.get("schema") != SCHEMA
        or payload.get("tree") != tree
        or payload.get("status") != "success"
    ):
        return None
    return payload


def _write_receipt(root: Path, tree: str, payload: dict) -> Path:
    from molt.file_publication import PublicationDurability, atomic_write_bytes

    path = receipt_path(root, tree)
    atomic_write_bytes(
        path,
        (json.dumps(payload, indent=1) + "\n").encode("utf-8"),
        durability=PublicationDurability.RECONSTRUCTIBLE,
        purpose="consumer-receipt",
    )
    return path


def proven_gates(
    root: Path, tree: str, *, exact: bool = False
) -> Callable[[SelectedGate], bool] | None:
    """The landing gates the receipt for ``tree`` already ran, or None.

    A static gate reads only the tree's files, so the receipt's run of the
    same command proves it. A pytest gate is proven when it skips slow
    tests, the receipt explicitly records a canonical presubmit run, and
    each target is a file that run covered. Custom pytest arguments and
    older receipts cannot prove a whole file. A test that needs landing-built artifacts is never a receipt
    importer, so its cohort is never proven. A failure attributed to main
    or cleared in isolation still leaves the original cohort unproven.

    ``exact`` accepts only a receipt whose run saw exactly the tree's files
    (no other tracked edit and no untracked file in the checkout). Lane
    prechecks and landing batches require it.
    """
    payload = passing_receipt(root, tree)
    if payload is None:
        return None
    if exact and payload.get("exact") is not True:
        return None
    statics = frozenset(payload["static_gates"])
    importers = frozenset(payload["importers"])
    from tools.molt_dev_policy import LandingMode

    expected = (
        LandingMode.PRESUBMIT.backend_cargo_profile
        if (root / "tools" / "proof_plan.toml").is_file()
        else None
    )
    clean_presubmit = (
        payload.get("canonical_presubmit") is True
        and payload.get("backend_profile", "") == expected
        and not payload.get("preexisting_failures")
        and not payload.get("flaky_reruns")
    )
    from tools.molt_dev_gates import display

    from tools.landing_receipt import LandingBackendCargoProfile

    def proven(gate: SelectedGate) -> bool:
        if gate.backend_profile is LandingBackendCargoProfile.RELEASE:
            return False
        if gate.static:
            return display(gate.command) in statics
        if gate.commit:
            # A commit gate proves itself by its key (run_commit_gates).
            return False
        if not gate.pytest or not clean_presubmit:
            return False
        targets = gate.default_pytest_files(root, skip_slow=True)
        return bool(targets) and all(
            target in importers
            and not Path(target).is_absolute()
            and (root / target).is_file()
            for target in targets
        )

    return proven


def checkout_matches(root: Path, tree: str) -> bool:
    """Whether the checkout holds exactly ``tree``'s files: no file of the
    tree differs on disk and no untracked, unignored file exists. A scratch
    index holds the tree, so a new file of the change counts as tracked."""
    live_index = Path(
        _git(root, "rev-parse", "--path-format=absolute", "--git-path", "index")
    )
    with tempfile.TemporaryDirectory(prefix="molt-consumer-gate-") as scratch:
        index = Path(scratch) / "index"
        env = dict(os.environ, GIT_INDEX_FILE=str(index))
        check_index = (
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.ignoreStat=false",
            "-c",
            "core.trustctime=true",
            "-c",
            "core.checkStat=default",
        )
        # A one-tree merge preserves Git's stat data for identical entries.
        # Keep the index timestamp so Git still checks racily clean entries.
        try:
            shutil.copy2(live_index, index)
        except FileNotFoundError:
            pass
        else:
            _git(
                root,
                *check_index,
                "read-tree",
                "--reset",
                "--no-sparse-checkout",
                tree,
                env=env,
            )
            entries = _git(root, "-c", "core.quotePath=true", "ls-files", "-v", env=env)
            if any(
                entry and not entry.startswith("H ") for entry in entries.splitlines()
            ):
                # An exact receipt cannot trust assume-unchanged or skip-worktree.
                index.unlink()
        if not index.exists():
            _git(root, *check_index, "read-tree", "--no-sparse-checkout", tree, env=env)
        return not _git(
            root, *check_index, "diff", "--name-only", env=env
        ) and not _git(root, "ls-files", "--others", "--exclude-standard", env=env)


def _needs_receipt(root: Path, changed: list[str]) -> bool:
    return bool(changed) and not set(changed) <= generator_outputs(root)


def _selected(
    root: Path, tree: str, base: str
) -> tuple[tuple[SelectedGate, ...], GateConfig | None]:
    """Bind the landing policy to the prospective commit tree once."""
    if not (root / "tools" / "proof_plan.toml").is_file():
        return (), None
    from tools import molt_dev as drv
    from tools.molt_dev_policy import select_landing_gates

    head = _git(root, "rev-parse", base)
    _policy, config, _touched, gates, _rules = select_landing_gates(
        drv.Git(root), root, tree, head, extra=[]
    )
    return tuple(gates), config


def run_commit_gates(
    root: Path,
    gates: Sequence[SelectedGate],
    config: GateConfig | None,
    *,
    tree: str,
    exact: bool,
) -> list[str]:
    """Run the gates the plan runs before each commit; return those that failed.

    Each runs in the toolchains the landing admits for it. On a checkout that
    holds exactly ``tree``, a pass is recorded under the key a landing of the
    same tree computes (``molt_dev_gates.gate_key``), and a recorded pass is
    reused: the landing then proves the gate by key.
    """
    from tools.molt_dev_gates import (
        backend_cargo_profile,
        display,
        gate_environment,
        gate_key,
        gate_logs,
        gate_result_environment,
    )

    if not gates:
        return []
    if config is None:
        # A checkout without a proof plan has no toolchain policy to admit.
        return run_static_gates(
            root,
            [display(gate.command) for gate in gates],
            label="commit gate",
            fail_fast=True,
        )
    from tools import molt_dev as drv
    from tools.molt_dev_policy import LandingMode

    prepared = config.prepare(
        list(gates),
        baseline=proof_child_environment(os.environ, root=root),
        prepare_python=lambda baseline, needed: drv.prepare_gate_environment(
            root, baseline, requires_python=needed
        ),
    )
    if prepared.deferred:
        for item in prepared.deferred:
            print(f"consumer-gate: commit gate: {item.diagnostic()}", file=sys.stderr)
        return [display(item.command.command) for item in prepared.deferred]
    results = gate_result_cache.cache_directory(
        Path(_git(root, "rev-parse", "--path-format=absolute", "--git-common-dir"))
    )
    for gate in prepared.runnable():
        shown = display(gate.command)
        key = (
            gate_key(
                gate,
                repo=root,
                mode=LandingMode.PRESUBMIT,
                toolchains=prepared.fingerprints,
                tree=tree,
                commit=None,
            )
            if exact
            else None
        )
        if key is not None and (
            record := gate_result_cache.recorded_pass(key, results)
        ):
            print(f"consumer-gate: commit gate reused {key} from {record['path']}")
            continue
        print(f"consumer-gate: commit gate: {shown}", flush=True)
        argv = list(gate.argv)
        if argv and argv[0] == "python":
            argv[0] = sys.executable
        with tempfile.TemporaryDirectory() as scratch:
            stdout = Path(scratch) / "stdout.log"
            stderr = Path(scratch) / "stderr.log"
            started = time.monotonic()
            returncode = _COMMANDS.run(
                argv,
                cwd=root,
                env=gate_result_environment(
                    gate,
                    gate_environment(
                        prepared.environments[gate.toolchains],
                        backend_cargo_profile(gate, LandingMode.PRESUBMIT),
                    ),
                    stdout,
                ).environment,
                capture_output=True,
                stdout_capture_path=stdout,
                stderr_capture_path=stderr,
                capture_tail_bytes=64 * 1024,
            ).returncode
            sys.stdout.write(stdout.read_text(encoding="utf-8", errors="replace"))
            sys.stdout.flush()
            sys.stderr.write(stderr.read_text(encoding="utf-8", errors="replace"))
            sys.stderr.flush()
            if returncode != 0:
                return [shown]
            if key is not None:
                gate_result_cache.record_pass(
                    key,
                    shown,
                    time.monotonic() - started,
                    {"tree": tree},
                    gate_logs(gate, stdout),
                    results,
                )
    return []


def run_static_gates(
    root: Path,
    commands: list[str],
    *,
    label: str = "static gate",
    fail_fast: bool = False,
) -> list[str]:
    """Run each gate command in the checkout; return the commands that failed."""
    import shlex

    environment = proof_child_environment(os.environ, root=root)
    failed = []
    for command in commands:
        argv = shlex.split(command)
        if argv and argv[0] == "python":
            argv[0] = sys.executable
        print(f"consumer-gate: {label}: {command}", flush=True)
        if _COMMANDS.run(argv, cwd=root, env=environment).returncode != 0:
            failed.append(command)
            if fail_fast:
                break
    return failed


def selected_reader_gates(
    root: Path, gates: Sequence[SelectedGate], readers: Sequence[str]
) -> tuple[dict[SelectedGate, tuple[str, ...]], set[str]]:
    """Find landing gates that overlap readers and readers fully selected by them."""
    if not readers:
        return {}, set()
    from molt.pytest_memory_guard_bootstrap import PytestTarget
    from tools.proof_command_argv import pytest_arguments, pytest_run_selection

    def contains_node(parent: str | None, child: str | None) -> bool:
        return parent is None or (
            child is not None
            and (child == parent or child.startswith((parent + "::", parent + "[")))
        )

    selected = {}
    covered: set[str] = set()
    reader_targets = {reader: PytestTarget.from_argument(reader) for reader in readers}
    for gate in gates:
        if not gate.pytest:
            continue
        arguments = pytest_arguments(gate.argv, root=root)
        if arguments is None:
            continue
        targets: dict[str, set[str | None]] = {}
        selection = pytest_run_selection(arguments, root=root)
        for target in selection.targets:
            targets.setdefault(target.path, set()).add(target.node)
        overlapping = []
        for reader, subject in reader_targets.items():
            nodes = targets.get(subject.path)
            if not nodes:
                continue
            includes_target = any(contains_node(node, subject.node) for node in nodes)
            if not includes_target and not any(
                contains_node(subject.node, node) for node in nodes
            ):
                continue
            if includes_target and not selection.filters_cases:
                covered.add(reader)
            # An overlapping gate still runs with its selectors and producers.
            # A filtered command cannot certify the entire reader obligation.
            overlapping.append(reader)
        if overlapping:
            selected[gate] = tuple(overlapping)
    return selected, covered


@dataclass(frozen=True, slots=True)
class ImporterNeeds:
    """What the plan's owners of each test file need beyond a bare session.

    A pytest command consumes what its dependency closure in
    tools/proof_plan.toml produces. Only a compiler build (resource class
    `compiler-build-resource`, for example the checkout's WASM runtime pair)
    makes an artifact that a pre-commit run cannot provide: the proof executor
    builds it from the committed tree, so the landing runs these tests
    (``builds``). Ordering dependencies on checks keep a test in the
    pre-commit run. Every rule that runs a file declares its toolchains
    (``toolchains``). The importer tests group by that set, and each group
    is admitted as its own gate: a refused toolchain defers only its group.
    """

    builds: dict[str, tuple[str, ...]]
    toolchains: dict[str, tuple[str, ...]]

    def groups(self, tests: Sequence[str]) -> dict[tuple[str, ...], tuple[str, ...]]:
        """``tests`` by distinct toolchain set, in first-seen order; the
        plain-Python files are one group."""
        grouped: dict[tuple[str, ...], list[str]] = {}
        for test in tests:
            tools = tuple(sorted({"python", *self.toolchains.get(test, ())}))
            grouped.setdefault(tools, []).append(test)
        return {tools: tuple(files) for tools, files in grouped.items()}


@dataclass(frozen=True, slots=True)
class RefusedGroup:
    """Importer test files whose toolchain set the host refused."""

    toolchains: tuple[str, ...]
    tests: tuple[str, ...]
    reason: str

    def line(self) -> str:
        return (
            f"consumer-gate: deferred {len(self.tests)} test file(s) needing "
            f"{', '.join(self.toolchains)}: {self.reason}"
        )


def importer_needs(root: Path, config: GateConfig | None) -> ImporterNeeds:
    """Each test file's needs, from the whole plan: never only the rules a
    change selects. A checkout with no proof plan declares none."""
    from tools.proof_plan import ProofPlan

    manifest = root / "tools" / "proof_plan.toml"
    if not manifest.is_file() or config is None:
        return ImporterNeeds({}, {})
    toolchains: dict[str, dict[str, None]] = {}
    for rule in config.rules:
        owned = [(target, "pytest") for target in rule.pytest] + [
            (target, f"pytest-select-{index}")
            for index, cohort in enumerate(rule.pytest_select)
            for target in cohort.targets
        ]
        for target, kind in owned:
            toolchains.setdefault(target.partition("::")[0], {}).update(
                dict.fromkeys(
                    config.prerequisites[f"local.{rule.name}.{kind}"].toolchains
                )
            )
    commands = {command.id: command for command in ProofPlan.load(manifest).commands}

    def builds(command_id: str) -> tuple[str, ...]:
        found: list[str] = []
        pending = list(commands[command_id].dependencies)
        seen: set[str] = set()
        while pending:
            dependency = pending.pop()
            if dependency in seen:
                continue
            seen.add(dependency)
            if commands[dependency].data["resource_class"] == "compiler-build-resource":
                found.append(dependency)
            pending.extend(commands[dependency].dependencies)
        return tuple(sorted(found))

    owners: dict[str, tuple[str, ...]] = {}
    for command in commands.values():
        needed = builds(command.id) if command.pytest_targets else ()
        if not needed:
            continue
        for target in command.pytest_targets:
            owners.setdefault(target.split("::", 1)[0], needed)
    return ImporterNeeds(
        owners, {path: tuple(names) for path, names in toolchains.items()}
    )


def admit_importer_groups(
    root: Path,
    config: GateConfig | None,
    groups: Mapping[tuple[str, ...], tuple[str, ...]],
    profile: LandingBackendCargoProfile | None,
) -> tuple[
    Mapping[str, str], tuple[str, ...], tuple[RefusedGroup, ...], dict[str, dict]
]:
    """Admit distinct toolchains together, then project the runnable union."""
    from tools import molt_dev as drv
    from tools.molt_dev_gates import gate_environment
    from tools.molt_dev_policy import PreparedGates, SelectedGate

    baseline = proof_child_environment(os.environ, root=root)
    if config is None:
        return baseline, tuple(t for files in groups.values() for t in files), (), {}

    def prepare(sets: Sequence[tuple[str, ...]]) -> PreparedGates:
        return config.prepare(
            [
                SelectedGate(f"importer tests ({', '.join(tools)})", tools, pytest=True)
                for tools in sets
            ],
            baseline=baseline,
            prepare_python=lambda environment, needed: drv.prepare_gate_environment(
                root, environment, requires_python=needed
            ),
        )

    prepared = prepare(tuple(groups))
    refused = tuple(
        RefusedGroup(
            item.command.toolchains, groups[item.command.toolchains], item.diagnostic()
        )
        for item in prepared.deferred
    )
    admitted = prepared.environments
    if not admitted:
        return baseline, (), refused, {}
    tests = tuple(test for tools in admitted for test in groups[tools])
    union = tuple(sorted({name for tools in admitted for name in tools}))
    if union not in admitted:
        prepared = prepare((union,))
        if prepared.deferred:
            raise ValueError(prepared.deferred[0].diagnostic())
    session = gate_environment(prepared.environments[union], profile)
    return session.environment, tests, refused, prepared.fingerprints


def _pytest_demand(argv: Sequence[str], files: int, *, root: Path) -> Demand:
    """The host share a pytest session asks for (``molt.host_capacity``): one
    worker per test file, and never less than half the host, since one file
    can hold thousands of tests (tests/test_molt_dev.py holds about 2,700).
    Run with the available share while other admitted work holds capacity.
    A full request remains the target when the host has room."""
    from molt import host_capacity
    from tools.proof_command_argv import pytest_allocation_request

    _arguments, bytes_per_worker, _requested = pytest_allocation_request(
        argv, root=root
    )
    half = (host_capacity.cpu_count() + 1) // 2
    return host_capacity.Demand(
        cpus=max(half, files), bytes_per_cpu=bytes_per_worker, minimum_cpus=1
    )


@contextmanager
def _pytest_session(
    root: Path,
    argv: list[str],
    files: int,
    session: Mapping[str, str],
    *,
    explicit: bool = False,
) -> Iterator[tuple[list[str], dict[str, str]]]:
    """Own tests and their importers share one admission rule."""
    from molt import host_capacity

    demand = None if explicit else _pytest_demand(argv, files, root=root)
    with host_capacity.host_work_slot(
        host_capacity.host_work_dir(root),
        label=f"consumer gate ({root.name}, {files} test files)",
        work=host_capacity.HostWorkClass.DEVELOPMENT,
        say=lambda message: print(message, flush=True),
        demand=demand,
    ) as admission:
        if admission.waited_seconds >= 1:
            print(
                f"consumer-gate: admitted after {admission.waited_seconds:.0f} s",
                flush=True,
            )
        # The tests are the holder's job: a test that runs a
        # consumer gate in a child is admitted inside this slot.
        env = {**session, **host_capacity.held_slot_environment()}
        if (lease := admission.lease) is not None:
            from tools.proof_command_argv import allocated_pytest_argv

            # The lease's limit, not its share, is the tree's kill limit:
            # the share sizes -n, and a worker over its declared unit
            # runs on while the memory free at admission holds.
            if lease.limit_bytes is not None:
                env[host_capacity.MEMORY_SLICE_ENV] = str(lease.limit_bytes)
            allocated, workers = allocated_pytest_argv(
                argv, root=root, cpus=lease.cpus, environment=env
            )
            argv = list(allocated)
            print(
                f"consumer-gate: leased {lease.cpus} worker(s) and "
                f"{lease.memory_bytes / 1024**3:.1f} GiB, limit "
                f"{(lease.limit_bytes or 0) / 1024**3:.1f} GiB; running {workers}",
                flush=True,
            )
        yield argv, env


def format_failures(root: Path, changed: Sequence[str]) -> list[str]:
    """The landing's own formatters (the plan's ``repair``), checking only the
    changed files: an unformatted file fails here, not in a later landing."""
    present = [path for path in changed if (root / path).is_file()]
    python = [path for path in present if path.endswith((".py", ".pyi"))]
    rust = [path for path in present if path.endswith(".rs")]
    commands = []
    if python:
        commands.append(
            [sys.executable, "-m", "ruff", "format", "--check", "--force-exclude"]
            + python
        )
    if rust:
        commands.append([sys.executable, "tools/check_rustfmt.py", *rust])
    environment = proof_child_environment(os.environ, root=root)
    return [
        shlex.join(command)
        for command in commands
        if _COMMANDS.run(command, cwd=root, env=environment).returncode != 0
    ]


def owned_tests(graph: DependencyGraph, changed: Sequence[str]) -> list[str]:
    """The tests a change owns outright: a changed test, and a test that
    names a changed script by path, which is that script's reader rather
    than a data reader. A suite reached only by import stays an importer."""
    from tools.test_dependency_graph import is_test_file

    tests = set(graph.tests)
    scripts = {
        path for path in changed if path.endswith(".py") and not is_test_file(path)
    }
    own = {path for path in changed if path in tests}
    own |= {test for test in tests if graph.inputs[test].files & scripts}
    return sorted(own)


def first_checks(
    root: Path,
    changed: Sequence[str],
    *,
    graph: DependencyGraph,
    config: GateConfig | None,
    own: bool = True,
) -> tuple[str | None, list[str]]:
    """The change's cheapest proofs, before any build or farm: the formatters,
    then its own tests (2026-12-13: a 7.4 s failure surfaced after 46 minutes
    of landing). Like importers they skip `slow` cases, which the landing
    runs. ``own=False`` (a bypass or a caller's own pytest session) checks
    format only. Return the failure, if any, and the own tests that ran,
    which the importer run then skips."""
    from tools.molt_dev_policy import pytest_needs_backend

    started = time.monotonic()
    if failed := format_failures(root, changed):
        return (
            "consumer-gate: unformatted changed files (`python tools/molt_dev.py "
            "fix` repairs them):\n" + "\n".join(f"  {command}" for command in failed),
            [],
        )
    print(f"consumer-gate: format checked in {time.monotonic() - started:.1f} s")
    if not own:
        return None, []
    builds = importer_needs(root, config).builds
    owned = [
        test
        for test in owned_tests(graph, changed)
        if test not in builds and not pytest_needs_backend(graph, [test])
    ]
    if not owned:
        return None, []
    started = time.monotonic()
    print(
        f"consumer-gate: {len(owned)} own test file(s) first: " + " ".join(owned),
        flush=True,
    )
    with _pytest_session(
        root,
        presubmit_pytest_argv(owned, config),
        len(owned),
        proof_child_environment(os.environ, root=root),
    ) as (argv, env):
        if _COMMANDS.run(
            argv, cwd=root, env=env, timeout=IMPORTER_RUN_TIMEOUT_S
        ).returncode:
            return "consumer-gate: the change's own tests failed", owned
    print(f"consumer-gate: own tests passed in {time.monotonic() - started:.0f} s")
    return None, owned


def presubmit_pytest_argv(tests: Sequence[str], config: GateConfig | None) -> list[str]:
    """The pytest session as presubmit makes it: the landing's own formatter
    (``local_pytest_argv``: ``-n auto``, the tests' declared worker memory)
    with ``--skip-slow``, so a `slow` test runs in postsubmit, as it does for
    the landing, and never holds a commit."""
    from tools.proof_plan import local_pytest_argv

    units = config.pytest_memory_units if config is not None else None
    command = local_pytest_argv(tests, ("--skip-slow",), memory_units=units)
    assert command[0] == "python", command
    return [sys.executable, *command[1:]]


def _consumer_base(root: Path, requested: str) -> str:
    """A guest has the submitted objects but no current upstream refs."""
    from tools.git_identity import require_git_object_id

    path = os.environ.get("MOLT_FARM_RUN_RECORD")
    if not path:
        if os.environ.get("MOLT_RUN_WORKSPACE") and root.resolve() == ROOT:
            raise ValueError("farm run has no submitter base record")
        return requested
    record = json.loads(Path(path).read_text(encoding="utf-8"))
    if Path(record["checkout"]).resolve() != root.resolve():
        # A test repository has its own history.
        return requested
    head = _git(root, "rev-parse", "HEAD")
    if head != record["commit"]:
        raise ValueError(
            f"farm checkout {head} differs from submitted {record['commit']}"
        )
    base = require_git_object_id(record.get("base_commit"), label="submitted base")
    if requested not in ("HEAD", base):
        raise ValueError(
            f"farm base {requested} differs from submitted {base} for {head}"
        )
    return base


def run(
    root: Path,
    paths: list[str],
    *,
    pytest_args: list[str] | None,
    base: str = "HEAD",
    bypass_importers: str | None = None,
    verbose: bool = False,
) -> int:
    """Gate the tree a commit of ``paths`` would record, against ``base``.

    ``base`` is HEAD for work about to be committed. A committed stack (a
    rebase onto a new main, a bypass push) names the main it lands on, so
    every commit since that main is the change.

    ``bypass_importers`` (a reason) is the owner's bounded bypass for work
    that unblocks development velocity (2026-11-13, 2026-11-15): the static
    gates and the change's own test files still run; the importer suites do
    not, and the receipt names the reason and every skipped importer. Such a
    receipt proves only the gates that ran (``proven_gates``), so the landing
    and postsubmit still run the rest; a red postsubmit is reverted within the
    hour.
    """
    from tools.driver_errors import DriverError
    from tools.molt_dev_gates import display
    from tools.test_dependency_graph import git_blob_reader, load_graph

    try:
        base = _consumer_base(root, base)
    except (KeyError, OSError, ValueError) as exc:
        print(f"consumer-gate: {exc}", file=sys.stderr)
        return 1
    stack_base = base != "HEAD"
    base = _git(root, "rev-parse", "--verify", f"{base}^{{commit}}")
    tree = commit_tree(root, paths)
    changed = changed_paths(root, tree, base=base)
    if paths and (
        not changed
        or (
            stack_base
            and not _git(root, "diff", "--name-only", base, tree, "--", *paths)
        )
    ):
        missing = [path for path in paths if not os.path.lexists(root / path)]
        reason = (
            f"path does not exist: {missing[0]!r} (pass each path separately)"
            if missing
            else "no uncommitted change at these paths (run before committing)"
        )
        print(f"consumer-gate: {reason}", file=sys.stderr)
        return 1
    exact = checkout_matches(root, tree)
    selected, config = _selected(root, tree, base)
    statics = [display(gate.command) for gate in selected if gate.static]
    commit_gates = [gate for gate in selected if gate.commit and not gate.static]

    report: Path | None = None

    def refuse(message: str, **failed: list[str]) -> int:
        # The failure receipt names what failed; it proves nothing.
        path = _write_receipt(
            root,
            tree,
            {
                "schema": SCHEMA,
                "tree": tree,
                "base": base,
                "changed": changed,
                "status": "failure",
                **failed,
                "junit": str(report)
                if report is not None and report.is_file()
                else None,
            },
        )
        print(f"{message}; failure receipt {path}", file=sys.stderr)
        return 1

    if "tools/proof_plan.toml" in changed:
        from tools.molt_dev_controller import main_controller_plan_error

        # A committed stack names the main it lands on; the check uses that
        # admitted commit, because a farm guest never fetches and its own
        # origin/main is stale. Work about to be committed has no such base
        # (HEAD may carry the stack's own unlanded policy), so it reads the
        # local view of main.
        main = (
            base
            if stack_base
            else _git(root, "rev-parse", "--verify", "origin/main^{commit}")
        )
        if error := main_controller_plan_error(root, main):
            return refuse(f"consumer-gate: {error}", failed_static_gates=[error])
    # A changed module selects the tests that reach the definitions it
    # changes, not every test below a conftest that uses one of its functions.
    # Selection already loaded this exact Git tree. A partial checkout still
    # needs its own live reads, including changes outside the commit.
    graph = (
        config.dependency_graph()
        if exact and config is not None and config.dependency_graph is not None
        else load_graph(root)
    )
    needs = importer_needs(root, config)
    build_owners = needs.builds
    failure, owned = first_checks(
        root,
        changed,
        graph=graph,
        config=config,
        own=pytest_args is None and bypass_importers is None,
    )
    if failure is not None:
        return refuse(failure, failed_tests=owned)
    print(f"consumer-gate: {len(statics)} static gate(s) the landing selects")
    failed = run_static_gates(root, statics)
    if failed:
        return refuse(
            "consumer-gate: static gates failed:\n"
            + "\n".join(f"  {command}" for command in failed),
            failed_static_gates=failed,
        )
    failed = run_commit_gates(root, commit_gates, config, tree=tree, exact=exact)
    if failed:
        return refuse(
            "consumer-gate: commit gates failed:\n"
            + "\n".join(f"  {command}" for command in failed),
            failed_commit_gates=failed,
        )
    readers = graph.direct_readers(changed, before=git_blob_reader(root, base))
    landing_built = {
        test: build_owners[test] for test in readers.importers if test in build_owners
    }
    data_readers = readers.data_readers
    deferred_readers: list[str] = []
    required, covered = selected_reader_gates(
        root, selected, (*data_readers, *build_owners)
    )
    if required:
        # A selected reader gate builds or runs at landing scale (a WASM
        # runtime pair, multi-file groups): 2026-12-13 a consumer gate ran
        # them for 11 min 29 s before a commit. The landing runs them.
        deferred_readers = sorted(
            {target for targets in required.values() for target in targets}
        )
        data_readers = tuple(target for target in data_readers if target not in covered)
        print(
            "consumer-gate: selected readers run at landing: "
            + ", ".join(deferred_readers),
            flush=True,
        )
    run_now = [
        test
        for test in readers.importers
        if test not in landing_built and test not in owned
    ]
    bypassed: list[str] = []
    if bypass_importers is not None:
        own_tests = [
            path
            for path in changed
            if path.startswith("tests/")
            and path.endswith(".py")
            and PurePosixPath(path).name.startswith("test_")
            and (root / path).is_file()
        ]
        # The landing builds what these own tests consume and runs them, as on
        # the importer path; a local run would build the artifacts cold.
        landing_built |= {
            test: build_owners[test] for test in own_tests if test in build_owners
        }
        bypassed = [test for test in run_now if test not in own_tests]
        run_now = [test for test in own_tests if test not in landing_built]
        print(
            f"consumer-gate: BYPASS ({bypass_importers}): running the change's own "
            f"{len(run_now)} test file(s); {len(bypassed)} importer file(s) and the "
            "landing-built tests are left to the landing and postsubmit",
            flush=True,
        )
    print(
        f"consumer-gate: {len(changed)} changed path(s), tree {tree[:12]}. "
        f"{len(run_now)} importer file(s) now, {len(landing_built)} at landing, "
        f"{len(data_readers)} data reader(s) at postsubmit",
        flush=True,
    )
    if verbose:
        for label, tests in (
            ("importers (run now)", run_now),
            (
                "importers that need landing-built artifacts",
                [
                    f"{test} <- {', '.join(deps)}"
                    for test, deps in landing_built.items()
                ],
            ),
            ("data readers (postsubmit)", data_readers),
        ):
            print(f"# {label}")
            for test in tests:
                print(f"  {test}")
    flaky_reruns: list[str] | None = []
    preexisting: list[str] = []
    slow_cases: list[tuple[str, float]] = []
    importer_argv: list[str] = []
    farm = (
        _farm_host_for(root, tree)
        if run_now and pytest_args is None and exact
        else None
    )
    # Admit before cache lookup. A subset cannot consume or publish a pass
    # keyed to the full cohort, even if this host later gains a toolchain.
    from tools.molt_dev_policy import LandingMode, pytest_needs_backend

    profile = (
        LandingMode.PRESUBMIT.backend_cargo_profile
        if pytest_args is None and config is not None
        else None
    )
    refused_groups: tuple[RefusedGroup, ...] = ()
    session: Mapping[str, str] = proof_child_environment(os.environ, root=root)
    fingerprints: dict[str, dict] = {}
    if farm is None and run_now:
        try:
            session, admitted, refused_groups, fingerprints = admit_importer_groups(
                root, config, needs.groups(run_now), profile
            )
        except (DriverError, ValueError) as exc:
            return refuse(
                f"consumer-gate: importer admission failed: {exc}",
                owed_importers=run_now,
            )
        run_now = [test for test in run_now if test in admitted]
    results = gate_result_cache.cache_directory(
        Path(_git(root, "rev-parse", "--path-format=absolute", "--git-common-dir"))
    )
    if farm is not None:
        from molt.pytest_junit import PytestOutcome, junit_outcomes

        groups = needs.groups(run_now)
        prebuild_required = pytest_needs_backend(graph, run_now)
        try:
            remote, reports, importer_argv = _run_importers_on_farm(
                root, groups, farm, prebuild_required, config
            )
        except DriverError as exc:
            return refuse(
                f"consumer-gate: importer tests could not run: {exc}",
                owed_importers=run_now,
            )
        refused_groups = tuple(
            RefusedGroup(tools, files, f"{farm} refused it; its reason: {remote.logs}")
            for index, (tools, files) in enumerate(
                groups.items(), start=int(prebuild_required)
            )
            if index in remote.deferred
        )
        report = next((path for path in reports if path.is_file()), None)
        if remote.failure is not None:
            # The farm owns its isolation attempts. A local retry cannot
            # clear a failure from the farm's execution cell.
            outcomes: dict[str, PytestOutcome] = {}
            for path in reports:
                try:
                    outcomes.update(junit_outcomes(path))
                except ValueError:
                    pass
            return refuse(
                f"consumer-gate: importer tests failed on {farm}",
                failed_tests=[
                    node
                    for node, outcome in outcomes.items()
                    if outcome is PytestOutcome.FAILED
                ],
            )
        slow_cases = [
            case for path in reports if path.is_file() for case in _slow_cases(path)
        ]
        for name, seconds in slow_cases:
            print(
                f"consumer-gate: unmarked slow test ({seconds:.0f} s): {name}; "
                "mark it @pytest.mark.slow or make it fast",
                file=sys.stderr,
                flush=True,
            )
        refused = [
            name
            for name, seconds in slow_cases
            if seconds >= SLOW_TEST_REFUSE_S and _case_in_paths(name, paths)
        ]
        if refused:
            print(
                f"consumer-gate: {len(refused)} unmarked test(s) this change "
                f"touches ran {SLOW_TEST_REFUSE_S:.0f} s or more; no receipt",
                file=sys.stderr,
            )
            return 1

    # Use the landing's bounded importer cohorts. One 854-file command
    # charged every worker 4 GiB and expired twice before writing JUnit.
    from tools.molt_dev_policy import pytest_shards

    shards: list[list[str]] = []
    if run_now and farm is None:
        if pytest_args is None and config is not None:
            units = config.pytest_memory_units
            shards = pytest_shards(
                sorted(run_now, key=lambda test: units.memory_gb((test,)))
            )
        else:
            shards = [run_now]
    built = False
    reports_local: list[Path] = []
    for index, shard in enumerate(shards):
        started = time.monotonic()
        argv = (
            presubmit_pytest_argv(shard, config)
            if pytest_args is None
            else [sys.executable, "-m", "pytest", "-q", *pytest_args, *shard]
        )
        key = (
            _importer_key(graph, tree, argv, shard, profile, fingerprints)
            if pytest_args is None and exact
            else None
        )
        report = junit_path(root, tree)
        if len(shards) > 1:
            report = report.with_name(f"shard-{index}.xml")
        report.parent.mkdir(parents=True, exist_ok=True)
        reports_local.append(report)
        reused = None if key is None else gate_result_cache.recorded_pass(key, results)
        if reused is not None and "junit.xml" in reused["logs"]:
            gate_result_cache.restore_logs(reused, {"junit.xml": report})
            print(f"consumer-gate: importers reused {key} from {reused['path']}")
            importer_argv.extend(argv if len(shards) == 1 else [shlex.join(argv)])
            continue
        with _pytest_session(
            root, argv, len(shard), session, explicit=pytest_args is not None
        ) as (argv, env):
            # The backend the tests' fixtures admit builds first, as at landing
            # (molt_dev_policy.with_backend_prebuild), outside any test timeout.
            # Explicit pytest arguments are a caller's own session.
            from tools.molt_dev_policy import backend_prebuild_command

            if pytest_args is None and not built and pytest_needs_backend(graph, shard):
                prebuild = [sys.executable, *backend_prebuild_command()[1:]]
                if _COMMANDS.run(prebuild, cwd=root, env=env).returncode != 0:
                    return refuse(
                        "consumer-gate: the backend prebuild failed: "
                        + shlex.join(prebuild),
                        failed_tests=[],
                    )
                built = True
            argv = [*argv, f"--junitxml={report}"]
            importer_argv.extend(argv if len(shards) == 1 else [shlex.join(argv)])
            if verbose:
                print("consumer-gate: " + shlex.join(argv), flush=True)
            try:
                failed = (
                    _COMMANDS.run(
                        argv,
                        cwd=root,
                        env=env,
                        timeout=IMPORTER_RUN_TIMEOUT_S,
                    ).returncode
                    != 0
                )
            except subprocess.TimeoutExpired:
                return refuse(
                    f"consumer-gate: importer tests ran past {IMPORTER_RUN_TIMEOUT_S} s "
                    "and were stopped (a hang: the faulthandler stacks above name "
                    "the test)",
                    failed_tests=[],
                )
            cases = _slow_cases(report)
            slow_cases.extend(cases)
            for name, seconds in cases:
                print(
                    f"consumer-gate: unmarked slow test ({seconds:.0f} s): {name}; "
                    "mark it @pytest.mark.slow or make it fast",
                    file=sys.stderr,
                    flush=True,
                )
            still_failing: list[str] = []
            if failed:
                reruns, still_failing = _rerun_failures_alone(root, report, env)
                failed = reruns is None
                if reruns is None:
                    flaky_reruns = None
                elif flaky_reruns is not None:
                    flaky_reruns.extend(reruns)
                if failed and still_failing:
                    known = _failures_on_base(root, base, still_failing, env)
                    preexisting.extend(known)
                    failed = known != still_failing
        if failed:
            return refuse(
                "consumer-gate: importer tests failed",
                failed_tests=[t for t in still_failing if t not in preexisting],
            )
        try:
            refused = _slow_alone(
                root,
                [
                    name
                    for name, seconds in cases
                    if seconds >= SLOW_TEST_REFUSE_S and _case_in_paths(name, paths)
                ],
                env,
            )
        except DriverError as exc:
            print(f"consumer-gate: {exc}, no receipt", file=sys.stderr)
            return 1
        if refused:
            print(
                f"consumer-gate: {len(refused)} unmarked test(s) this change "
                f"touches ran {SLOW_TEST_REFUSE_S:.0f} s or more, and "
                f"{SLOW_TEST_S:.0f} s or more again alone; no receipt",
                file=sys.stderr,
            )
            return 1
        if key is not None and not flaky_reruns and not preexisting:
            gate_result_cache.record_pass(
                key,
                shlex.join(argv),
                time.monotonic() - started,
                {"tree": tree},
                {"junit.xml": report},
                results,
            )
    if len(reports_local) > 1:
        import xml.etree.ElementTree as ET

        combined = ET.Element("testsuites")
        for path in reports_local:
            combined.extend(ET.parse(path).getroot())
        report = junit_path(root, tree)
        ET.ElementTree(combined).write(report, encoding="utf-8", xml_declaration=True)
        for path in reports_local:
            path.unlink()
    owed = [test for group in refused_groups for test in group.tests]
    if owed:
        for group in refused_groups:
            print(group.line(), file=sys.stderr, flush=True)
        print("consumer-gate: owed at landing: " + ", ".join(owed), file=sys.stderr)
        # Farm requests include the deferred groups. Only executed files
        # may satisfy a later cohort in proven_gates().
        run_now = [test for test in run_now if test not in owed]
    if commit_tree(root, paths) != tree:
        print("consumer-gate: the change moved while its tests ran", file=sys.stderr)
        return 1
    exact = exact and checkout_matches(root, tree)
    payload = {
        "schema": SCHEMA,
        "tree": tree,
        "base": base,
        "changed": changed,
        "status": "success",
        "static_gates": statics,
        "importers": run_now,
        "deferred_importers": [group.line() for group in refused_groups],
        "owed_importers": owed,
        "canonical_presubmit": pytest_args is None and bool(run_now),
        "backend_profile": profile,
        "pytest_argv": importer_argv,
        "landing_built_importers": {
            test: list(deps) for test, deps in landing_built.items()
        },
        "data_readers": list(data_readers),
        "landing_readers": deferred_readers,
        # Tests that failed beside the suite's load and passed alone (Chromium's
        # retry rule); tests/ owners replace their wall-clock waits.
        "flaky_reruns": flaky_reruns,
        # Tests that fail on the base commit too (Chromium's "without patch"
        # retry): main's defects, not this change's; their owners fix main.
        "preexisting_failures": preexisting,
        # Unmarked tests that ran SLOW_TEST_S or more (AGENTS.md 60 s rule).
        "slow_unmarked": [[name, round(seconds, 1)] for name, seconds in slow_cases],
        # The owner's bounded bypass: its reason and the importers not run here.
        "bypass": bypass_importers,
        "bypassed_importers": bypassed,
        # The tests saw only the tree's files; the queue's batch reuses only
        # such a receipt (proven_gates(exact=True)).
        "exact": exact,
        "junit": str(report) if report is not None and report.is_file() else None,
    }
    path = _write_receipt(root, tree, payload)
    print(f"consumer-gate: receipt {path}")
    if preexisting:
        # The change passed, but main did not: say so last, where a reader
        # of a "passed" gate looks.
        print(
            f"consumer-gate: MAIN IS RED: {len(preexisting)} test(s) fail on "
            f"{base}: " + ", ".join(preexisting),
            flush=True,
        )
    return 0


def _importer_key(
    graph: DependencyGraph,
    tree: str,
    argv: Sequence[str],
    tests: Sequence[str],
    profile: LandingBackendCargoProfile | None,
    fingerprints: dict[str, dict],
) -> str:
    """The importer session's result key (tools/gate_result_cache.py)."""
    from tools.proof_plan import _normalized_arch, _normalized_os

    facts = {
        "argv": list(argv),
        "mode": "consumer",
        "backend_profile": profile,
        "toolchains": fingerprints,
        "admitted_importers": list(tests),
        "host": [_normalized_os(), _normalized_arch()],
    }
    inputs = gate_result_cache.declared_inputs(graph, tests, tree)
    return gate_result_cache.gate_key(facts, inputs)


def _farm_host_for(root: Path, tree: str) -> str | None:
    """The farm host for the importer run, when the checkout's HEAD is exactly
    the gated tree (the farm runs a commit, never a working tree)."""
    if _git(root, "rev-parse", "HEAD^{tree}") != tree:
        return None
    from tools.cross_run import FarmPurpose
    from tools.trunk_landing import farm_platform

    return farm_platform(root, FarmPurpose.EXEC)


def _run_importers_on_farm(
    root: Path,
    groups: Mapping[tuple[str, ...], tuple[str, ...]],
    host: str,
    prebuild_required: bool,
    config: GateConfig | None,
) -> tuple[RemoteRun, list[Path], list[str]]:
    """Run the presubmit importer sessions on ``host`` at HEAD with keep-going:
    one gate per toolchain group, so the farm defers only a group it cannot
    admit (``RemoteRun.deferred`` holds request indices, including any producer).

    Returns the farm result, each group's JUnit report and the requested
    command (one group's argv, or each group's joined argv). The farm's own
    interpreter runs it (``python``), so its paths are the farm's.
    """
    from tools.molt_dev_policy import GateConfig, SelectedGate, with_backend_prebuild
    from tools.cross_run import FarmPurpose
    from tools.driver_errors import DriverError
    from tools.trunk_landing import run_remote_keep_going

    config = config or GateConfig.load(root / "tools" / "proof_plan.toml")
    commands = [
        ["python", *presubmit_pytest_argv(files, config)[1:]]
        for files in groups.values()
    ]
    head = _git(root, "rev-parse", "HEAD^{commit}")
    print(f"consumer-gate: importer tests run on {host} at {head[:12]}", flush=True)
    gates = [
        SelectedGate(shlex.join(command), tools, pytest=True)
        for command, tools in zip(commands, groups, strict=True)
    ]
    if prebuild_required:
        gates = with_backend_prebuild(gates)
    run = run_remote_keep_going(
        root,
        head,
        gates,
        config=config,
        purpose=FarmPurpose.EXEC,
    )
    print(f"consumer-gate: {host} logs {run.logs}", flush=True)
    if prebuild_required and 0 not in run.deferred and 0 not in run.passed:
        raise DriverError(
            f"{host} importer backend prebuild failed: {run.failure}; see {run.logs}"
        )
    # Gate logs are numbered from 1 in the order sent; the sessions follow the
    # prebuild. An exec run groups gates by memory demand, so a session's
    # report can sit in a later group's directory (postsubmit-rest-1 on
    # 2026-12-08).
    from tools.molt_dev_gates import gate_evidence_directories

    def report(ordinal: int) -> Path:
        name = f"gate-{ordinal:03d}.junit.xml"
        return next(
            (
                directory / name
                for directory in gate_evidence_directories(run.logs)
                if (directory / name).is_file()
            ),
            run.logs / name,
        )

    reports = [
        report(ordinal) for ordinal in range(1 + int(prebuild_required), len(gates) + 1)
    ]
    command = commands[0] if len(commands) == 1 else [shlex.join(c) for c in commands]
    return run, reports, command


# More failures than this are a broken change, not load: no rerun.
RERUN_LIMIT = 10


# AGENTS.md: a test whose median is 60 s or more is marked `slow` and runs in
# postsubmit. Presubmit skips marked tests, so a case that reaches the limit
# here is unmarked. One run is not a median, so the gate names a case from
# SLOW_TEST_S and withholds its receipt only from SLOW_TEST_REFUSE_S, and only
# when the change touches that test's file: one run of another file's test on
# a loaded host says nothing about this change (2026-11-21: 3,039 importer
# tests passed and ten untouched ones, WASM link checks among them, ran
# 120-163 s at load average 10). A touched case past the refusal limit is
# rerun once alone (`_slow_alone`); only a second run past SLOW_TEST_S
# withholds the receipt.
SLOW_TEST_S = 60.0
SLOW_TEST_REFUSE_S = 2 * SLOW_TEST_S


def _case_in_paths(name: str, paths: Sequence[str]) -> bool:
    """Whether the JUnit case ``name`` (``classname::name``) lives in one of
    ``paths``: its class name is a changed test module or a class inside one."""
    classname = name.split("::", 1)[0]
    for path in paths:
        if not path.endswith(".py"):
            continue
        module = path[: -len(".py")].replace("/", ".")
        if classname == module or classname.startswith(f"{module}."):
            return True
    return False


def _slow_cases(report: Path) -> list[tuple[str, float]]:
    """Each test case in a JUnit report that ran at least SLOW_TEST_S, with its
    time, slowest first; an unreadable report names none."""
    return sorted(
        ((name, t) for name, t in _case_times(report).items() if t >= SLOW_TEST_S),
        key=lambda item: -item[1],
    )


def _case_times(report: Path) -> dict[str, float]:
    """Keep the longest recorded time per executed case."""
    import xml.etree.ElementTree as ElementTree

    try:
        cases = ElementTree.parse(report).getroot().iter("testcase")
    except (OSError, ElementTree.ParseError):
        return {}
    times: dict[str, float] = {}
    for case in cases:
        if case.find("skipped") is not None:
            continue
        try:
            seconds = float(case.get("time", ""))
        except ValueError:
            continue
        if seconds >= 0:
            name = f"{case.get('classname', '')}::{case.get('name', '')}"
            times[name] = max(times.get(name, 0.0), seconds)
    return times


def _failed_node_ids(root: Path, report: Path) -> list[str] | None:
    """Distinct pytest node ids by first failure in a JUnit report, or None
    when the report is missing or names a case no test file owns."""
    import xml.etree.ElementTree as ElementTree

    try:
        cases = ElementTree.parse(report).getroot().iter("testcase")
    except (OSError, ElementTree.ParseError):
        return None
    ids: dict[str, None] = {}
    for case in cases:
        if case.find("failure") is None and case.find("error") is None:
            continue
        node = _node_id(root, case.get("classname", ""), case.get("name", ""))
        if node is None:
            return None
        ids[node] = None
    return list(ids)


def _node_id(root: Path, classname: str, name: str) -> str | None:
    """The pytest node id of a JUnit case, or None when no test file owns it."""
    parts = classname.split(".")
    for split in range(len(parts), 0, -1):
        path = "/".join(parts[:split]) + ".py"
        if (root / path).is_file():
            return "::".join([path, *parts[split:], name])
    return None


def _slow_alone(root: Path, cases: list[str], env: Mapping[str, str]) -> list[str]:
    """The ``cases`` (JUnit ``classname::name``) that reach SLOW_TEST_S again
    when rerun once, alone and serially. A run beside the suite's load is not
    a median: on 2026-11-30 tests that take 7-33 s ran 150-165 s at load 17
    on a contended disk. Two runs at or past the limit are the evidence; an
    inconclusive rerun refuses the receipt without claiming a second timing.
    """
    from tools.driver_errors import DriverError

    if not cases:
        return []
    if len(cases) > RERUN_LIMIT:
        raise DriverError(
            f"{len(cases)} slow cases exceed the rerun limit of {RERUN_LIMIT}, "
            "no isolated times measured"
        )
    ids = [
        _node_id(root, classname, name)
        for classname, _, name in (case.partition("::") for case in cases)
    ]
    if None in ids:
        raise DriverError("slow rerun has an unresolved test ID")
    print(f"consumer-gate: rerunning {len(ids)} slow test(s) alone once", flush=True)
    with tempfile.TemporaryDirectory(prefix="consumer-gate-slow-") as scratch:
        report = Path(scratch) / "alone.junit.xml"
        rerun = [sys.executable, "-m", "pytest", "-q", *ids, f"--junitxml={report}"]
        try:
            if _COMMANDS.run(
                rerun, cwd=root, env=env, timeout=RERUN_TIMEOUT_S
            ).returncode:
                raise DriverError("isolated slow-test rerun failed")
        except subprocess.TimeoutExpired as exc:
            raise DriverError("isolated slow-test rerun timed out") from exc
        alone = _case_times(report)
        if not set(cases).issubset(alone):
            raise DriverError("isolated rerun lacks complete test timings")
    still = [case for case in cases if alone[case] >= SLOW_TEST_S]
    for case in cases:
        if case not in still:
            print(f"consumer-gate: slow only under load, fast alone: {case}")
    return still


def _rerun_failures_alone(
    root: Path, report: Path, env: Mapping[str, str]
) -> tuple[list[str] | None, list[str]]:
    """Rerun the failed tests once, alone and in order, as the landing reruns
    a failed gate alone (Chromium's retry rule). Return the tests that passed
    alone (None when any still fails) and the tests that still fail; an
    unreadable report or more failures than RERUN_LIMIT still fail as a whole
    (no ids, no base retry)."""
    ids = _failed_node_ids(root, report)
    if not ids or len(ids) > RERUN_LIMIT:
        return None, []
    print(f"consumer-gate: rerunning {len(ids)} failed test(s) alone once", flush=True)
    alone = report.with_suffix(".alone.xml")
    rerun = [sys.executable, "-m", "pytest", "-q", *ids, f"--junitxml={alone}"]
    try:
        passed = (
            _COMMANDS.run(rerun, cwd=root, env=env, timeout=RERUN_TIMEOUT_S).returncode
            == 0
        )
    except subprocess.TimeoutExpired:
        print(
            f"consumer-gate: the rerun alone ran past {RERUN_TIMEOUT_S} s and was "
            "stopped; every rerun test still fails",
            file=sys.stderr,
        )
        return None, ids
    if passed:
        for test in ids:
            print(f"consumer-gate: flaky under load, passed alone: {test}", flush=True)
        return ids, []
    still = _failed_node_ids(root, alone)
    return None, still if still is not None else ids


def _failures_on_base(
    root: Path, base: str, tests: list[str], env: Mapping[str, str]
) -> list[str]:
    """The ``tests`` that also fail on ``base`` (Chromium's "without patch"
    retry), in their given order. They run in a temporary detached worktree
    of ``base`` with its sources first on the import path, so the base's code,
    not this checkout's editable install, is under test. A test absent at the
    base is not a base failure."""
    scratch = Path(tempfile.mkdtemp(prefix="consumer-gate-base-"))
    tree = scratch / "base"
    try:
        _git(root, "worktree", "add", "--detach", "--quiet", str(tree), base)
        present = [test for test in tests if (tree / test.split("::")[0]).is_file()]
        if not present:
            return []
        report = scratch / "base.junit.xml"
        print(
            f"consumer-gate: rerunning {len(present)} failing test(s) on base "
            f"{base[:12]}",
            flush=True,
        )
        base_env = {
            **env,
            "PYTHONPATH": os.pathsep.join(
                [str(tree / "src"), str(tree), env.get("PYTHONPATH", "")]
            ).rstrip(os.pathsep),
        }
        try:
            result = _COMMANDS.run(
                [
                    sys.executable,
                    "-m",
                    "pytest",
                    "-q",
                    *present,
                    f"--junitxml={report}",
                ],
                cwd=tree,
                env=base_env,
                timeout=RERUN_TIMEOUT_S,
            )
        except subprocess.TimeoutExpired:
            # A hang proves nothing about the base: no failure is main's.
            print(
                f"consumer-gate: the base rerun ran past {RERUN_TIMEOUT_S} s and was "
                "stopped; no failure counts as main's defect",
                file=sys.stderr,
            )
            return []
        if result.returncode == 0:
            return []
        failed_on_base = set(_failed_node_ids(tree, report) or ())
        on_base = [test for test in tests if test in failed_on_base]
        for test in on_base:
            print(
                f"consumer-gate: fails on base too (main's defect): {test}", flush=True
            )
        return on_base
    finally:
        if tree.exists():
            _git(root, "worktree", "remove", "--force", str(tree))
        shutil.rmtree(scratch, ignore_errors=True)


def check(root: Path, paths: list[str]) -> int:
    tree = commit_tree(root, paths)
    changed = changed_paths(root, tree)
    if not _needs_receipt(root, changed):
        return 0
    if passing_receipt(root, tree) is not None:
        return 0
    shown = " ".join(paths) if paths else "<paths>"
    print(
        f"consumer-gate: no passing importer-test receipt for tree {tree[:12]} "
        f"({len(changed)} changed path(s)). Trace and run the tests that import "
        "the change first:\n"
        "  uv run --no-project python tools/venv_exec.py python tools/consumer_gate.py "
        f"run -- {shown}",
        file=sys.stderr,
    )
    return 1


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument("mode", choices=("run", "check"))
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument(
        "-v",
        "--verbose",
        action="store_true",
        help="run: show selected files and the local importer test command",
    )
    parser.add_argument(
        "--pytest-arg",
        action="append",
        default=None,
        help=(
            "pytest argument for run (repeatable); given, it replaces the "
            "presubmit options (-n auto, declared worker memory, --skip-slow)"
        ),
    )
    parser.add_argument(
        "--base",
        default="HEAD",
        help=(
            "run: measure from HEAD locally or the submitter's merge base on the "
            "farm. A farm override must equal the submitted full commit ID."
        ),
    )
    parser.add_argument(
        "--bypass-importers",
        metavar="REASON",
        default=None,
        help=(
            "run: the owner's bounded bypass for velocity work; run the static "
            "gates and the change's own tests, record REASON and the skipped "
            "importers; the landing and postsubmit run the rest"
        ),
    )
    parser.add_argument("paths", nargs="*", help="the paths the commit names")
    args = parser.parse_args(argv)
    root = args.root.resolve()
    if args.mode == "run":
        return run(
            root,
            args.paths,
            pytest_args=args.pytest_arg,
            base=args.base,
            bypass_importers=args.bypass_importers,
            verbose=args.verbose,
        )
    return check(root, args.paths)


if __name__ == "__main__":
    raise SystemExit(main())
