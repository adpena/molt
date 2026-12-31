"""-n auto sizes xdist workers from the host capacity authority."""

from __future__ import annotations

import os
import re
import signal
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

from molt import host_capacity, pytest_capacity_plugin
from tests.process_guard_common import (
    close_owned_test_process,
    run_guarded_test_process,
    start_owned_test_process,
)

ROOT = Path(__file__).resolve().parents[1]


def _workers(
    tmp_path: Path,
    *options: str,
    env: dict[str, str] | None = None,
    allocation: int | None = None,
) -> int:
    project = tmp_path / "project"
    project.mkdir(exist_ok=True)
    (project / "pyproject.toml").write_text(
        '[tool.pytest.ini_options]\naddopts = ""\n', encoding="utf-8"
    )
    record = tmp_path / "workers.txt"
    (project / "test_count.py").write_text(
        "import os, pathlib\n"
        "def test_count():\n"
        f"    pathlib.Path({str(record)!r}).write_text(\n"
        "        os.environ['PYTEST_XDIST_WORKER_COUNT'])\n",
        encoding="utf-8",
    )
    environment = dict(os.environ if env is None else env)
    environment["PYTHONPATH"] = os.pathsep.join([str(ROOT / "src"), str(ROOT)])
    environment.pop("PYTEST_XDIST_AUTO_NUM_WORKERS", None)
    if env is not None and "PYTEST_XDIST_AUTO_NUM_WORKERS" in env:
        environment["PYTEST_XDIST_AUTO_NUM_WORKERS"] = env[
            "PYTEST_XDIST_AUTO_NUM_WORKERS"
        ]
    command = [
        sys.executable,
        "-m",
        "pytest",
        "-q",
        "-p",
        "molt.pytest_capacity_plugin",
        "-p",
        "no:cacheprovider",
        "-n",
        "auto",
        *options,
        str(project / "test_count.py"),
    ]
    if allocation is not None:
        from tools.proof_command_argv import allocated_pytest_argv

        command, _count = allocated_pytest_argv(
            command, root=project, cpus=allocation, environment=environment
        )
    result = run_guarded_test_process(
        command,
        cwd=project,
        env=environment,
        timeout=180.0,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    return int(record.read_text(encoding="utf-8"))


def test_auto_workers_fit_the_declared_unit_in_memory(tmp_path: Path) -> None:
    # One worker's unit exceeds any machine: memory admits one.
    assert _workers(tmp_path, "--molt-worker-memory-gb=1000000") == 1


def test_auto_workers_are_bounded_by_the_cpus_the_process_may_use(monkeypatch) -> None:
    # Inspect the actual selection without launching one worker per host CPU.
    # The bounded-memory and explicit-count cases below exercise child wiring.
    monkeypatch.delenv("PYTEST_XDIST_AUTO_NUM_WORKERS", raising=False)
    config = SimpleNamespace(getoption=lambda name: 0.0001)
    assert (
        pytest_capacity_plugin.pytest_xdist_auto_num_workers(config)
        == host_capacity.cpu_count()
    )


def test_auto_workers_fill_the_slice_their_parent_exported(tmp_path: Path) -> None:
    # A proof executor's per-command share already holds the reserve, so three
    # 1 GiB workers fit a 3 GiB share; subtracting the reserve again gave two.
    if host_capacity.cpu_count() < 3:
        pytest.skip("needs three CPUs for the memory term to bind")
    if (host_capacity.memory_capacity().bounded_bytes[1] or 0) < 3 * 1024**3:
        pytest.skip("needs 3 GiB of live memory")
    env = dict(os.environ, **{host_capacity.MEMORY_SLICE_ENV: str(3 * 1024**3)})
    # This case owns the default sizing policy; the next case owns overrides.
    env.pop("PYTEST_XDIST_AUTO_NUM_WORKERS", None)
    assert _workers(tmp_path, "--molt-worker-memory-gb=1", env=env) == 3


def test_xdists_explicit_count_still_wins(tmp_path: Path) -> None:
    env = dict(os.environ, PYTEST_XDIST_AUTO_NUM_WORKERS="3")
    assert _workers(tmp_path, "--molt-worker-memory-gb=1000000", env=env) == 3


@pytest.mark.parametrize(("available", "expected"), [(40, 3), (2, 2), (None, 3)])
def test_auto_worker_sizing_uses_one_snapshot_and_its_delegated_headroom(
    monkeypatch, available, expected
):
    gib = 1024**3
    probes = []

    def observe():
        probes.append(None)
        assert len(probes) == 1
        return 64 * gib, None if available is None else available * gib

    monkeypatch.delenv("PYTEST_XDIST_AUTO_NUM_WORKERS", raising=False)
    monkeypatch.setenv(host_capacity.MEMORY_SLICE_ENV, str(3 * gib))
    monkeypatch.setattr(host_capacity, "_probe_memory_bytes", observe)
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 8)
    config = SimpleNamespace(getoption=lambda name: 1.0)
    assert pytest_capacity_plugin.pytest_xdist_auto_num_workers(config) == expected
    assert len(probes) == 1


@pytest.mark.parametrize("unit", [0, -1, float("nan"), float("inf"), 1e-100, 1e308])
def test_worker_memory_unit_requires_a_positive_finite_byte_count(unit):
    config = SimpleNamespace(getoption=lambda name: unit)
    with pytest.raises(pytest.UsageError, match="--molt-worker-memory-gb"):
        pytest_capacity_plugin._worker_bytes(config)


def _run_order(tmp_path: Path, *options: str) -> dict[str, list[str]]:
    """Run 40 short tests, then 4 marked long poles; return each worker's order."""
    project = tmp_path / "order-project"
    project.mkdir()
    (project / "pyproject.toml").write_text(
        '[tool.pytest.ini_options]\naddopts = ""\n', encoding="utf-8"
    )
    record = tmp_path / "order-record"
    record.mkdir()
    (project / "test_order.py").write_text(
        "import os, pathlib, pytest\n"
        "def _record(name):\n"
        "    worker = os.environ.get('PYTEST_XDIST_WORKER', 'serial')\n"
        f"    path = pathlib.Path({str(record)!r}) / worker\n"
        "    with path.open('a', encoding='utf-8') as handle:\n"
        "        handle.write(name + '\\n')\n"
        "@pytest.mark.parametrize('index', range(40))\n"
        "def test_short(index):\n"
        "    _record(f'short-{index}')\n"
        "@pytest.mark.long_pole\n"
        "@pytest.mark.parametrize('index', range(4))\n"
        "def test_long(index):\n"
        "    _record(f'long-{index}')\n",
        encoding="utf-8",
    )
    environment = dict(os.environ)
    environment["PYTHONPATH"] = os.pathsep.join([str(ROOT / "src"), str(ROOT)])
    # The child is its own session, not this run's xdist worker.
    for key in (
        "PYTEST_ADDOPTS",
        "PYTEST_XDIST_WORKER",
        "PYTEST_XDIST_WORKER_COUNT",
        "PYTEST_XDIST_TESTRUNUID",
    ):
        environment.pop(key, None)
    result = run_guarded_test_process(
        [
            sys.executable,
            "-m",
            "pytest",
            "-q",
            # The plugin registers the marker; strict markers prove it.
            "--strict-markers",
            "-p",
            "molt.pytest_capacity_plugin",
            "-p",
            "no:cacheprovider",
            *options,
            str(project / "test_order.py"),
        ],
        cwd=project,
        env=environment,
        timeout=180.0,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    return {
        path.name: path.read_text(encoding="utf-8").split()
        for path in sorted(record.iterdir())
    }


def test_long_poles_start_first_on_every_worker_two_tests_at_a_time(
    tmp_path: Path,
) -> None:
    runs = _run_order(tmp_path, "-n", "2")
    assert sorted(runs) == ["gw0", "gw1"]
    assert sorted(name for names in runs.values() for name in names) == sorted(
        [f"short-{index}" for index in range(40)]
        + [f"long-{index}" for index in range(4)]
    )
    for names in runs.values():
        # Each worker runs its share of the long poles before any short test.
        kinds = [name.split("-")[0] for name in names]
        assert kinds == sorted(kinds), names
    # xdist's default first step would hand all four poles to one worker.
    assert all(
        any(name.startswith("long-") for name in names) for names in runs.values()
    )


def test_an_explicit_schedule_chunk_still_wins(tmp_path: Path) -> None:
    runs = _run_order(tmp_path, "-n", "2", "--maxschedchunk=44")
    holders = [
        worker
        for worker, names in runs.items()
        if any(name.startswith("long-") for name in names)
    ]
    assert len(holders) == 1, runs


def test_a_serial_run_keeps_the_collection_order(tmp_path: Path) -> None:
    runs = _run_order(tmp_path)
    assert runs == {
        "serial": [f"short-{index}" for index in range(40)]
        + [f"long-{index}" for index in range(4)]
    }


@pytest.mark.parametrize(
    ("total", "expected"),
    [
        (None, host_capacity.RESERVE_MIN_BYTES),
        (8 * 1024**3, host_capacity.RESERVE_MIN_BYTES),
        (64 * 1024**3, int(64 * 1024**3 * host_capacity.RESERVE_FRACTION)),
        (1024 * 1024**3, host_capacity.RESERVE_MAX_BYTES),
    ],
)
def test_reserve_is_a_clamped_fraction_of_physical_memory(total, expected) -> None:
    assert host_capacity.reserve_bytes(total) == expected


@pytest.mark.parametrize(("slice_gib", "expected"), [(40, 2), (24, 1), (12, 1)])
def test_compiled_contract_worker_estimate_limits_actual_capacity_planner(
    monkeypatch, slice_gib: int, expected: int
) -> None:
    from tools.proof_plan import ProofPlan

    row = next(
        command
        for command in ProofPlan.load().commands
        if command.id == "python.unit.compiled-contracts.macos"
    )
    monkeypatch.delenv("PYTEST_XDIST_AUTO_NUM_WORKERS", raising=False)
    monkeypatch.setenv(host_capacity.MEMORY_SLICE_ENV, str(slice_gib * 1024**3))
    monkeypatch.setattr(
        host_capacity, "_probe_memory_bytes", lambda: (64 * 1024**3, 64 * 1024**3)
    )
    monkeypatch.setattr(host_capacity, "cpu_count", lambda: 32)
    config = SimpleNamespace(getoption=lambda name: row.data["pytest_worker_memory_gb"])
    assert pytest_capacity_plugin.pytest_xdist_auto_num_workers(config) == expected


@pytest.mark.parametrize(
    "options,expected",
    [
        (("-n", "auto"), 2),
        (("-n18",), 2),
        (("--numprocesses=8",), 2),
        (("-n", "0"), 0),
        (("-o", "example=-n18"), 2),
    ],
)
def test_executor_resolves_worker_options_with_pytests_parser(
    monkeypatch, options, expected
):
    from tools.proof_command_argv import allocated_pytest_argv, pytest_arguments
    from molt.pytest_memory_guard_bootstrap import _pytest_argument_parser

    gib = 1024**3
    monkeypatch.setattr(
        host_capacity,
        "memory_capacity",
        lambda env: host_capacity.MemoryCapacity(64 * gib, 40 * gib),
    )
    argv, workers = allocated_pytest_argv(
        (
            sys.executable,
            "-m",
            "pytest",
            *options,
            "tests/test_pytest_capacity_plugin.py",
        ),
        root=ROOT,
        cpus=2,
        environment=dict(os.environ),
    )
    namespace, _ = _pytest_argument_parser(True).parse_known_and_unknown_args(
        list(pytest_arguments(argv, root=ROOT))
    )
    assert namespace.numprocesses == expected == workers


def test_executor_memory_bound_and_positional_boundary_survive_worker_override(
    monkeypatch,
):
    from tools.proof_command_argv import allocated_pytest_argv

    gib = 1024**3
    monkeypatch.setattr(
        host_capacity,
        "memory_capacity",
        lambda env: host_capacity.MemoryCapacity(64 * gib, 1 * gib, 1 * gib),
    )
    argv, workers = allocated_pytest_argv(
        (
            sys.executable,
            "-m",
            "pytest",
            "-n",
            "8",
            "--molt-worker-memory-gb=1",
            "--",
            "tests/example.py",
        ),
        root=ROOT,
        cpus=6,
        environment=dict(os.environ, PYTEST_XDIST_AUTO_NUM_WORKERS="18"),
    )
    assert workers == 1
    assert argv[-4:] == ("-n", "1", "--", "tests/example.py")


def test_executor_count_reaches_actual_pytest_despite_operator_override(tmp_path):
    environment = dict(os.environ, PYTEST_XDIST_AUTO_NUM_WORKERS="18")
    assert _workers(tmp_path, "-n18", env=environment, allocation=2) == 2


def _select(
    tmp_path: Path,
    name: str,
    *options: str,
    extra_source: str = "",
    second_source: str | None = None,
) -> tuple[int, dict[str, object] | None, str]:
    """Run a small cohort with the plugin; return (exit code, outcomes by node).

    ``test_a`` and ``test_ab`` share a prefix: pytest's own --deselect drops
    both for ``test_a``, so only equality can exclude exactly one. With
    ``second_source`` the cohort has a second file, ``test_second.py``.
    """
    from molt.pytest_junit import junit_outcomes

    project = tmp_path / name
    project.mkdir()
    (project / "pyproject.toml").write_text(
        '[tool.pytest.ini_options]\naddopts = ""\n', encoding="utf-8"
    )
    (project / "test_sel.py").write_text(
        "import pytest\n"
        "def test_a():\n    pass\n"
        "def test_ab():\n    pass\n"
        "@pytest.mark.parametrize('value', ['x::y', 'z'])\n"
        "def test_param(value):\n    pass\n" + extra_source,
        encoding="utf-8",
    )
    files = [project / "test_sel.py"]
    if second_source is not None:
        files.append(project / "test_second.py")
        files[1].write_text(second_source, encoding="utf-8")
    environment = dict(os.environ)
    environment["PYTHONPATH"] = os.pathsep.join([str(ROOT / "src"), str(ROOT)])
    for key in (
        "PYTEST_ADDOPTS",
        "PYTEST_XDIST_WORKER",
        "PYTEST_XDIST_WORKER_COUNT",
        "PYTEST_XDIST_TESTRUNUID",
    ):
        environment.pop(key, None)
    report = tmp_path / f"{name}.junit.xml"
    result = run_guarded_test_process(
        [
            sys.executable,
            "-m",
            "pytest",
            "-q",
            "-p",
            "molt.pytest_capacity_plugin",
            "-p",
            "no:cacheprovider",
            "-o",
            "junit_family=xunit1",
            f"--junitxml={report}",
            *options,
            *map(str, files),
        ],
        cwd=project,
        env=environment,
        timeout=180.0,
    )
    outcomes = (
        junit_outcomes(report) if report.is_file() and second_source is None else None
    )
    return result.returncode, outcomes, result.stdout + result.stderr


def _nodes(tmp_path: Path, name: str, nodes: list[str]) -> str:
    import json

    path = tmp_path / f"{name}.json"
    path.write_text(json.dumps(nodes), encoding="utf-8")
    return str(path)


ALL_NODES = {
    "test_sel.py::test_a",
    "test_sel.py::test_ab",
    "test_sel.py::test_param[x::y]",
    "test_sel.py::test_param[z]",
}


@pytest.mark.parametrize("workers", [(), ("-n", "2")])
def test_junit_names_each_test_by_its_collected_node_id(
    tmp_path: Path, workers: tuple[str, ...]
) -> None:
    code, outcomes, output = _select(tmp_path, "all", *workers)
    assert code == 0, output
    assert outcomes is not None and set(outcomes) == ALL_NODES

    from molt.pytest_junit import PytestOutcome, junit_results

    code, _, output = _select(
        tmp_path,
        "setup",
        *workers,
        extra_source=(
            "@pytest.fixture\ndef unavailable(): raise ImportError('missing')\n"
            "def test_uncalled(unavailable): pass\n"
        ),
    )
    assert code == 1, output
    report = tmp_path / "setup.junit.xml"
    with pytest.raises(ValueError, match="outside the test body"):
        junit_results(report, require_complete=True)
    results = junit_results(report, require_complete=True, allow_setup_errors=True)
    uncalled = results["test_sel.py::test_uncalled"]
    assert uncalled.outcome is PytestOutcome.FAILED and uncalled.failure is None


@pytest.mark.parametrize("workers", [("-n", "0"), ("-n", "2")])
@pytest.mark.parametrize(
    "source", ["import a_module_that_does_not_exist\n", "an_undefined_name\n"]
)
def test_a_file_that_does_not_collect_is_a_failure_both_arms_can_state(
    tmp_path: Path, source: str, workers: tuple[str, ...]
) -> None:
    """Landing 215 was undecided: its gate and the base's gate each met a file
    that does not collect, and neither arm recorded anything."""
    import shutil
    from typing import cast

    from tools import landing_verdicts as verdicts
    from tools.molt_dev import Git
    from tools.molt_dev_gates import junit_path
    from tools.molt_dev_policy import LandingMode, SelectedGate

    broken = "test_second.py"
    gate = SelectedGate(("pytest", "test_sel.py", broken), ("python",), pytest=True)

    def arm(name: str, second_source: str) -> tuple[verdicts.Unit, ...]:
        code, _, output = _select(
            tmp_path,
            name,
            *workers,
            "--continue-on-collection-errors",
            second_source=second_source,
        )
        directory = tmp_path / f"{name}.gates"
        directory.mkdir()
        shutil.copyfile(tmp_path / f"{name}.junit.xml", junit_path(directory, 1))
        unobserved = verdicts.record_unit(
            gate,
            1,
            directory,
            repo=tmp_path,
            output=directory,
            commit=name,
            passed=code == 0,
            returncode=code,
            pytest=True,
            mode=LandingMode.PRESUBMIT,
        )
        assert unobserved is None, output
        return tuple(verdicts.recorded_units(directory, name))

    def judge(
        before: tuple[verdicts.Unit, ...], after: tuple[verdicts.Unit, ...]
    ) -> verdicts.Outcome:
        tree = SimpleNamespace(stdout=f"{broken}\0", returncode=0)
        git = cast(Git, SimpleNamespace(_run=lambda *_args, **_kwargs: tree))
        failed = [unit.gate for unit in after if unit.failures]
        return verdicts._compare_observations(
            git, "base", "head", {gate: gate}, before, after, failed
        ).outcome

    red = arm("red", source)
    green = arm("green", "def test_x():\n    pass\n")
    # The other file of the gate still has all its results.
    assert [set(unit.passed_tests) for unit in red] == [ALL_NODES]
    assert [f.subject for unit in red for f in unit.failures] == [broken]
    assert judge(red, red) is verdicts.Outcome.LANDED
    assert judge(red, green) is verdicts.Outcome.LANDED
    assert judge(green, red) is verdicts.Outcome.REFUSED


@pytest.mark.parametrize("workers", [(), ("-n", "2")])
def test_skip_nodes_drops_exactly_the_listed_ids(
    tmp_path: Path, workers: tuple[str, ...]
) -> None:
    listed = ["test_sel.py::test_a", "test_sel.py::test_param[x::y]"]
    code, outcomes, output = _select(
        tmp_path, "skip", *workers, "--molt-skip-nodes=" + _nodes(tmp_path, "s", listed)
    )
    assert code == 0, output
    assert outcomes is not None
    assert set(outcomes) == ALL_NODES - set(listed)


@pytest.mark.parametrize("workers", [(), ("-n", "2")])
def test_skip_selection_matches_function_and_parameter_boundaries(
    tmp_path: Path, workers: tuple[str, ...]
) -> None:
    code, outcomes, output = _select(
        tmp_path,
        "explicit",
        *workers,
        "--molt-skip-selection=test_sel.py::test_a",
        "--molt-skip-selection=test_sel.py::test_param[x::y]",
    )
    assert code == 0, output
    assert outcomes is not None
    assert set(outcomes) == {"test_sel.py::test_ab", "test_sel.py::test_param[z]"}

    code, outcomes, output = _select(
        tmp_path, "function", *workers, "--molt-skip-selection=test_sel.py::test_param"
    )
    assert code == 0, output
    assert outcomes is not None
    assert set(outcomes) == {"test_sel.py::test_a", "test_sel.py::test_ab"}


@pytest.mark.parametrize("workers", [(), ("-n", "2")])
def test_a_continuation_with_nothing_left_passes(
    tmp_path: Path, workers: tuple[str, ...]
) -> None:
    code, _outcomes, output = _select(
        tmp_path,
        "none",
        *workers,
        "--molt-skip-nodes=" + _nodes(tmp_path, "s", sorted(ALL_NODES)),
    )
    assert code == 0, output


def test_base_strides_cover_exactly_one_stable_collection(tmp_path: Path) -> None:
    inventory = tmp_path / "inventory"
    code, _, log = _select(
        tmp_path, "collect", "--collect-only", f"--molt-replay-inventory={inventory}"
    )
    assert code == 0, log
    digest = f"--molt-replay-digest={inventory.read_text(encoding='ascii')}"
    for attempt, index in enumerate((0, 1, 0)):
        code, results, log = _select(
            tmp_path,
            f"part-{attempt}",
            f"--molt-replay-part={index}/2",
            digest,
        )
        assert code == 0, log
        assert results and set(results) == set(sorted(ALL_NODES)[index::2])
    code, _, log = _select(
        tmp_path, "changed", "--molt-replay-part=0/2", digest, "-k", "test_param"
    )
    assert code != 0 and "base collection changed" in log


def test_a_base_lists_only_the_tests_it_could_still_pass(tmp_path: Path) -> None:
    """Land71's base replayed 936 tests its candidate had passed: 245 s of 569 s.

    A base result changes a green gate's verdict only as a lost pass: a test
    that can pass on the base and that the candidate did not pass. A ``skip``
    mark stops a test in every process, so it cannot pass. A ``skipif``
    condition is computed again by each process, and a skip in the body is
    decided as it runs: neither proves anything here.
    """
    import hashlib
    import json

    source = (
        "import os\n"
        "here, away = ('windows', 'non_windows') if os.name == 'nt' else ('non_windows', 'windows')\n"
        "@pytest.mark.parametrize('x', [pytest.param(1, marks=pytest.mark.host(here, 'yes')), pytest.param(2, marks=pytest.mark.host(away, 'no'))])\n"
        "def test_cell(x):\n    pass\n"
        "@pytest.mark.host(here, 'eligible but excluded by the fast plan')\n"
        "@pytest.mark.skip(reason='slow')\n"
        "def test_slow():\n    pass\n"
        "@pytest.mark.skip(reason='never')\n"
        "def test_marked():\n    pass\n"
        "@pytest.mark.skipif(reason='no condition')\n"
        "def test_bare():\n    pass\n"
        "@pytest.mark.skipif(True, reason='each process computes it')\n"
        "def test_computed():\n    pass\n"
        "@pytest.mark.skipif('True', reason='read at setup')\n"
        "def test_string():\n    pass\n"
        "@pytest.mark.skipif(False, reason='runs')\n"
        "def test_false():\n    pass\n"
        "def test_body():\n    pytest.skip('decided as it runs')\n"
        # pytest reads each skipif before skip: a condition that raises
        # fails the setup of a test that also carries a skip mark.
        "@pytest.mark.skip(reason='never')\n"
        "@pytest.mark.skipif('1/0', reason='raises at setup')\n"
        "def test_both():\n    pass\n"
        "@pytest.mark.skip('one', 'two')\n"
        "def test_refused():\n    pass\n"
        "@pytest.mark.xfail\n"
        "def test_expected():\n    assert False\n"
    )
    settled = ["test_sel.py::test_a", "test_sel.py::test_param[x::y]"]
    still_open = tmp_path / "open.json"
    code, _, log = _select(
        tmp_path,
        "collect",
        "--collect-only",
        f"--molt-replay-inventory={tmp_path / 'inventory'}",
        "--molt-settled-nodes=" + _nodes(tmp_path, "settled", settled),
        f"--molt-replay-open={still_open}",
        extra_source=source,
    )
    assert code == 0, log
    answer = json.loads(still_open.read_text(encoding="utf-8"))
    assert answer["open"] == sorted(
        f"test_sel.py::{name}"
        for name in (
            "test_ab",
            "test_param[z]",
            "test_cell[1]",
            "test_computed",
            "test_string",
            "test_false",
            "test_body",
            "test_both",
            "test_refused",
            "test_expected",
        )
    )
    # The whole collection goes with it: the driver compares it with what the
    # candidate reported, and this process cannot know that list.
    marked = [
        f"test_sel.py::{name}"
        for name in ("test_bare", "test_marked", "test_slow", "test_cell[2]")
    ]
    assert answer["collected"] == sorted({*answer["open"], *settled, *marked})

    from tools import molt_dev_gates as gates
    from tools.molt_dev_policy import SelectedGate

    def selection(known: list[str]) -> gates.OpenNodes | None:
        gate = SelectedGate(
            ("python", "-m", "pytest", "test_sel.py"),
            ("python",),
            pytest=True,
            settled=(*settled, "test_sel.py::test_new"),
            known=tuple(known),
        )
        return gates.OpenNodes.read(gate, answer)

    found = selection(answer["collected"])
    assert found is not None and list(found.nodes) == answer["open"]
    assert list(found.settled) == sorted({*settled, *marked})
    # A test the change added is no lost pass once the candidate passed it.
    assert selection([*answer["collected"], "test_sel.py::test_new"]) == found
    # One the candidate skipped can hide here behind a probe: the gate runs whole.
    assert selection([*answer["collected"], "test_sel.py::test_hidden"]) is None
    # A base replay runs exactly its open nodes, in a session that proves it.
    listed = [node for node in answer["open"] if "test_param" in node]
    options = (
        "--molt-replay-part=0/8",
        "--molt-run-nodes=" + _nodes(tmp_path, "listed", listed),
        "--molt-replay-part=0/1",
    )
    digest = hashlib.sha256(json.dumps(listed).encode()).hexdigest()
    code, results, log = _select(
        tmp_path, "part", *options, f"--molt-replay-digest={digest}"
    )
    assert code == 0 and results is not None and list(results) == listed, log
    code, _, log = _select(
        tmp_path,
        "whole-digest",
        *options,
        "--molt-replay-digest=" + (tmp_path / "inventory").read_text(encoding="ascii"),
    )
    assert code != 0 and "base collection changed" in log
    # The list belongs to one collection: without its inventory it is refused.
    code, _, log = _select(
        tmp_path, "lone", "--collect-only", f"--molt-replay-open={still_open}"
    )
    assert code != 0 and "requires the replay inventory" in log


@pytest.mark.parametrize("names", [("typo",), ("windows", "posix")])
def test_invalid_host_cannot_silently_exclude_a_test(
    tmp_path: Path, names: tuple[str, ...]
) -> None:
    marks = "".join(f"@pytest.mark.host({name!r}, 'reason')\n" for name in names)
    code, _, log = _select(
        tmp_path,
        "invalid",
        "--collect-only",
        extra_source=marks + "def test_bad(): pass\n",
    )
    assert code == pytest.ExitCode.USAGE_ERROR and "test_bad: expected one" in log


def test_run_nodes_keeps_only_the_listed_ids(tmp_path: Path) -> None:
    listed = ["test_sel.py::test_a", "test_sel.py::test_param[x::y]"]
    code, outcomes, output = _select(
        tmp_path, "run", "-n", "0", "--molt-run-nodes=" + _nodes(tmp_path, "r", listed)
    )
    assert code == 0, output
    assert outcomes is not None and set(outcomes) == set(listed)


def test_run_nodes_refuses_a_node_that_no_longer_collects(tmp_path: Path) -> None:
    # A retry that selects nothing would read as a pass; it must fail instead.
    listed = ["test_sel.py::test_gone"]
    code, _outcomes, output = _select(
        tmp_path, "gone", "--molt-run-nodes=" + _nodes(tmp_path, "r", listed)
    )
    assert code == pytest.ExitCode.USAGE_ERROR, output
    assert "test_gone" in output


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX signals")
def test_a_crashed_worker_report_records_how_its_process_ended(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A dead worker's crash report names its pid and signal, or why not."""
    monkeypatch.setattr(pytest_capacity_plugin, "_last_report", {})
    monkeypatch.setattr(pytest_capacity_plugin, "_exit_status", {})
    monkeypatch.setattr(pytest_capacity_plugin, "WORKER_EXIT_WAIT_S", 0.1)
    plugin = pytest_capacity_plugin
    child = start_owned_test_process(
        [sys.executable, "-c", "import time; time.sleep(60)"]
    )
    worker = SimpleNamespace(
        gateway=SimpleNamespace(id="gw4", _io=SimpleNamespace(popen=child))
    )
    crash = "worker 'gw4' crashed while running 't.py::t'"
    reports: list[str] = []
    try:
        plugin.pytest_runtest_logreport(SimpleNamespace(node=worker))
        for _ in range(2):
            plugin.pytest_testnodedown(worker, "Not properly terminated")
            report = SimpleNamespace(node=worker, longrepr=crash)
            plugin.pytest_handlecrashitem("t.py::t", report, None)
            reports.append(report.longrepr)
            # The guard's close signals the group (TERM, then KILL).
            close_owned_test_process(child)
    finally:
        close_owned_test_process(child)
    ended = signal.Signals(-child.returncode).name
    seconds = r", \d+ s since its last report\)"
    assert re.fullmatch(
        re.escape(f"{crash} (pid {child.pid}, exit status unknown: ")
        + r"wait timed out after 0\.1 s"
        + seconds,
        reports[0],
    )
    assert re.fullmatch(
        re.escape(f"{crash} (pid {child.pid}, {ended}") + seconds, reports[1]
    )
