"""Size and order pytest-xdist workers' work (docs/design/host_capacity.md).

``-n auto`` resolves through ``molt.host_capacity``: as many workers as the
process's CPUs and memory admit for a declared per-worker unit, the measured
peak of one worker and the builds its tests start. Each proof-plan command
declares its unit with ``--molt-worker-memory-gb``, from the ``worker_peaks``
its receipts record, so the same argv runs as many workers as each machine
holds. Memory is a parent's slice when one was exported (the guard's tree
cap, the proof executor's per-command share), which already holds the
machine reserve. Landing and proof executors resolve their own shared CPU
budget to explicit -n counts before launch; this hook sizes standalone runs.

Under xdist's load scheduling, a test marked ``long_pole`` starts before
every unmarked test, and the controller sends at most two tests at a time.
A long test that starts last otherwise bounds the whole run: in the CLI
suite one worker ran 529 s of tests while the mean was 474 s. Longest
first is the classic list-scheduling remedy (Graham's LPT rule); small
dispatch steps keep a queue of long tests from piling onto one worker,
which is what xdist's ``--maxschedchunk`` exists for. Unmarked tests keep
their collection order, so module fixtures still run once per worker.

A landing reruns a failed test alone, then the tests a ``--maxfail`` stop
left unrun (``tools/molt_dev_gates.py``), instead of the whole cohort. Each
item's node ID goes into its JUnit testcase (``molt.pytest_junit``), and
two options select work by node ID, compared for equality (pytest's
``--deselect`` matches prefixes): ``--molt-run-nodes FILE`` keeps only the
listed nodes and refuses one that no longer collects, and
``--molt-skip-nodes FILE`` drops the listed nodes; when it drops every
node, nothing remained and the run passes. FILE holds a JSON list, which
keeps a cohort of thousands of IDs off the command line.
Postsubmit cohorts can also omit a pytest selection supplied by another
gate in the same plan with ``--molt-skip-selection``.

When an xdist worker dies, the controller waits up to one second for its
process and adds how it ended to the crash report of the test it was
running: its pid, exit code or signal, and the seconds since it last
reported. The JUnit error message carries that text. A wait that times out
and a worker with no process handle each record why the status is unknown.
"""

from __future__ import annotations

import hashlib
import json
import math
import os
import signal
import subprocess
import sys
import time
from collections.abc import Generator
from pathlib import Path
from typing import TYPE_CHECKING, Any

import pytest

from molt import host_capacity
from molt.pytest_junit import COLLECTED_PROPERTY, ERROR_PHASE_PROPERTY, NODE_ID_PROPERTY

if TYPE_CHECKING:
    from xdist.scheduler.protocol import Scheduling
    from xdist.workermanage import WorkerController

_GIB = 1024**3

# Only facts fixed for the life of a proof cell. Runtime probes stay skipif.
_HOSTS = {
    "posix": os.name == "posix",
    "windows": os.name == "nt",
    "non_windows": os.name != "nt",
    "darwin": sys.platform == "darwin",
}

LONG_POLE_MARKER = "long_pole"
# xdist keeps two tests queued on each worker, the running one and the next.
LOAD_SCHEDULE_CHUNK = 2
_LONG_POLES_FIRST = "molt_long_poles_first"
# Controller side, by gateway ID: when each worker last reported, and how a
# worker that went down with an error ended.
_last_report: dict[str, float] = {}
_exit_status: dict[str, str] = {}
WORKER_EXIT_WAIT_S = 1.0


def pytest_addoption(parser: pytest.Parser) -> None:
    parser.getgroup("molt-capacity").addoption(
        "--molt-worker-memory-gb",
        type=float,
        default=host_capacity.DEFAULT_PYTEST_WORKER_MEMORY_GB,
        help=(
            "measured peak memory of one xdist worker and the processes its tests "
            "start, which -n auto divides into "
            f"(default {host_capacity.DEFAULT_PYTEST_WORKER_MEMORY_GB})"
        ),
    )
    group = parser.getgroup("molt-capacity")
    group.addoption("--molt-replay-part", metavar="INDEX/COUNT")
    group.addoption("--molt-replay-inventory", type=Path)
    group.addoption("--molt-replay-digest")
    group.addoption(
        "--molt-settled-nodes",
        default=None,
        metavar="FILE",
        help="the node IDs a landing's candidate passed, as a JSON list",
    )
    group.addoption(
        "--molt-replay-open",
        type=Path,
        metavar="FILE",
        help=(
            "with the replay inventory, write the collected node IDs, and "
            "those of them that are neither settled nor skipped by a mark: "
            "what this base could still pass"
        ),
    )
    group.addoption(
        "--molt-run-nodes",
        default=None,
        metavar="FILE",
        help="run only the node IDs in this JSON list (a landing's isolated retry)",
    )
    group.addoption(
        "--molt-skip-nodes",
        default=None,
        metavar="FILE",
        help="skip the node IDs in this JSON list (a landing's continuation)",
    )
    group.addoption(
        "--molt-skip-selection",
        action="append",
        default=[],
        metavar="NODE",
        help="omit a named pytest selection covered by another postsubmit gate",
    )


def _node_list(config: pytest.Config, option: str) -> frozenset[str] | None:
    path = config.getoption(option)
    if path is None:
        return None
    try:
        nodes = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise pytest.UsageError(
            f"cannot read {option.replace('_', '-')}: {exc}"
        ) from exc
    if not isinstance(nodes, list) or not all(
        isinstance(node, str) and node for node in nodes
    ):
        raise pytest.UsageError(f"{path} must hold a JSON list of node IDs")
    return frozenset(nodes)


def pytest_itemcollected(item: pytest.Item) -> None:
    # JUnit writes an item's user properties into its testcase.
    item.user_properties.append((NODE_ID_PROPERTY, item.nodeid))


@pytest.hookimpl(wrapper=True, tryfirst=True)
def pytest_runtest_makereport(
    item: pytest.Item,
) -> Generator[None, pytest.TestReport, pytest.TestReport]:
    report = yield
    if report.failed and report.when != "call":
        # JUnit finalizes from the teardown report, which copies the item's
        # properties. At teardown that copy has already been made.
        properties = (
            item.user_properties if report.when == "setup" else report.user_properties
        )
        properties.append((ERROR_PHASE_PROPERTY, report.when))
    return report


def _record_collected(config: pytest.Config, count: int) -> None:
    """Write the session's collected count into its JUnit report. Only the
    process that writes the report holds the writer: the controller under
    xdist, which collects nothing itself, or a plain session."""
    from _pytest.junitxml import xml_key

    xml = config.stash.get(xml_key, None)
    # Each xdist worker reports the count; the report keeps one copy, and
    # two different counts stay visible to the reader as two values.
    if (
        xml is not None
        and (COLLECTED_PROPERTY, str(count)) not in xml.global_properties
    ):
        xml.add_global_property(COLLECTED_PROPERTY, str(count))


def pytest_collection_finish(session: pytest.Session) -> None:
    _record_collected(session.config, len(session.items))


@pytest.hookimpl(optionalhook=True)
def pytest_xdist_node_collection_finished(node: WorkerController, ids: list) -> None:
    # Every worker collects the same selection; each reports the same count.
    _record_collected(node.config, len(ids))


@pytest.hookimpl(tryfirst=True)
def pytest_sessionfinish(session: pytest.Session) -> None:
    # A continuation whose skip list covers every node has nothing left.
    if (
        session.config.getoption("molt_skip_nodes") is not None
        and session.exitstatus == pytest.ExitCode.NO_TESTS_COLLECTED
    ):
        session.exitstatus = pytest.ExitCode.OK


def _select_nodes(config: pytest.Config, items: list[pytest.Item]) -> None:
    run = _node_list(config, "molt_run_nodes")
    skip = _node_list(config, "molt_skip_nodes")
    selections = frozenset(config.getoption("molt_skip_selection"))
    if run is None and skip is None and not selections:
        return
    if run is not None:
        missing = run - {item.nodeid for item in items}
        if missing:
            raise pytest.UsageError(
                "listed nodes no longer collect: " + ", ".join(sorted(missing))
            )
    kept: list[pytest.Item] = []
    dropped: list[pytest.Item] = []
    for item in items:
        keep = (
            (run is None or item.nodeid in run)
            and (skip is None or item.nodeid not in skip)
            and (not selections or not _covered_by_selection(item, selections))
        )
        (kept if keep else dropped).append(item)
    items[:] = kept
    if dropped:
        config.hook.pytest_deselected(items=dropped)


def _skipped_by_mark(item: pytest.Item) -> bool:
    """Whether a mark that every process reads the same way stops ``item``.

    pytest reads the marks at setup, before the body runs
    (``evaluate_skip_marks`` in ``_pytest.skipping``): each ``skipif``, then
    ``skip``. A ``skipif`` with no condition, or a ``skip`` with a reason,
    stops the item. A ``skipif`` condition is different. Each process that
    imports the test computes it again. A probe of the host (the network, a
    tool on the path) can answer one way in the collection and another way
    in the run, and a condition that raises fails the setup. An item that
    carries one decides nothing here, whatever its other marks. A ``skip``
    mark whose arguments pytest refuses fails the setup too.
    """
    if not item.config.pluginmanager.hasplugin("skipping"):
        return False
    unconditional = False
    for mark in item.iter_markers(name="skipif"):
        if mark.args or "condition" in mark.kwargs:
            return False
        unconditional = True
    if unconditional:
        return True
    mark = next(item.iter_markers(name="skip"), None)
    return (
        mark is not None
        and len(mark.args) + len(mark.kwargs) <= 1
        and mark.kwargs.keys() <= {"reason"}
    )


def _covered_by_selection(item: pytest.Item, selections: frozenset[str]) -> bool:
    parent = item.parent
    if (
        isinstance(item, pytest.Function)
        and item.originalname is not None
        and parent is not None
    ):
        if f"{parent.nodeid}::{item.originalname}" in selections:
            return True
    return any(node.nodeid in selections for node in item.iter_parents())


def _worker_bytes(config: pytest.Config) -> int:
    gigabytes = config.getoption("molt_worker_memory_gb")
    if gigabytes is None or not math.isfinite(gigabytes) or gigabytes <= 0:
        raise pytest.UsageError("--molt-worker-memory-gb must be positive and finite")
    size = gigabytes * _GIB
    if not math.isfinite(size) or size < 1:
        raise pytest.UsageError(
            "--molt-worker-memory-gb must describe a finite size of at least one byte"
        )
    return int(size)


@pytest.hookimpl(tryfirst=True, optionalhook=True)
def pytest_xdist_auto_num_workers(config: pytest.Config) -> int | None:
    # xdist's own override stays the explicit way to pin a count.
    if os.environ.get("PYTEST_XDIST_AUTO_NUM_WORKERS"):
        return None
    capacity = host_capacity.memory_capacity(os.environ)
    total, available = capacity.bounded_bytes
    return host_capacity.worker_count_from_samples(
        bytes_per_worker=_worker_bytes(config),
        headroom_bytes=host_capacity.headroom_bytes(capacity),
        total_memory_bytes=total,
        available_memory_bytes=available,
    )


def _load_scheduled(config: pytest.Config) -> bool:
    return getattr(config.option, "dist", "no") == "load"


def pytest_configure(config: pytest.Config) -> None:
    config.addinivalue_line(
        "markers", f"host(name, reason): requires one of {', '.join(_HOSTS)}"
    )
    config.addinivalue_line(
        "markers",
        f"{LONG_POLE_MARKER}: a test that takes far longer than most (measured "
        "10 s or more); xdist load scheduling starts it first",
    )
    if getattr(config, "workerinput", None) is not None or not _load_scheduled(config):
        return
    # An explicit --maxschedchunk still wins.
    if getattr(config.option, "maxschedchunk", None) is None:
        config.option.maxschedchunk = LOAD_SCHEDULE_CHUNK


@pytest.hookimpl(optionalhook=True)
def pytest_configure_node(node: Any) -> None:
    # Workers cannot tell how the controller schedules, so it tells them.
    node.workerinput[_LONG_POLES_FIRST] = _load_scheduled(node.config)


@pytest.hookimpl(trylast=True)
def pytest_collection_modifyitems(
    session: pytest.Session, config: pytest.Config, items: list[pytest.Item]
) -> None:
    _select_nodes(config, items)
    # Resolve before replay inventory, including on workers. Keep the literal
    # pytest mark so isolated body edits remain selectable by the test graph.
    for item in items:
        if "host" not in item.keywords:
            continue
        marks = list(item.iter_markers("host"))
        if not marks:
            continue
        mark = marks[0]
        if (
            len(marks) != 1
            or mark.kwargs
            or len(mark.args) != 2
            or not all(isinstance(arg, str) for arg in mark.args)
            or mark.args[0] not in _HOSTS
        ):
            raise pytest.UsageError(
                f"{item.nodeid}: expected one @pytest.mark.host(name, reason) with name in {tuple(_HOSTS)}"
            )
        name, reason = mark.args
        if not _HOSTS[name]:
            item.add_marker(pytest.mark.skip(reason=reason), append=False)
    inventory = config.getoption("molt_replay_inventory")
    part = config.getoption("molt_replay_part")
    still_open = config.getoption("molt_replay_open")
    if still_open is not None and inventory is None:
        raise pytest.UsageError("--molt-replay-open requires the replay inventory")
    if inventory is not None or part is not None:
        nodes = sorted(item.nodeid for item in items)
        # A file that does not collect is a result of its own, so a base whose
        # files all fail that way is a comparison with no node.
        if (not nodes and not session.testsfailed) or len(set(nodes)) != len(nodes):
            raise pytest.UsageError("base comparison requires distinct collected nodes")
        digest = hashlib.sha256(json.dumps(nodes).encode()).hexdigest()
        if inventory is not None:
            if not config.option.collectonly:
                raise pytest.UsageError("replay inventory requires collection")
            inventory.write_text(digest, encoding="ascii")
            if still_open is not None:
                # A pass the candidate lost is a node that can pass here and
                # that the candidate did not pass. With none, no result of
                # this base can change the landing's verdict. The driver runs
                # the base whole when the candidate reported, and did not pass,
                # a node outside ``collected``: this process cannot know that.
                settled = _node_list(config, "molt_settled_nodes") or frozenset()
                still_open.write_text(
                    json.dumps(
                        {
                            "collected": nodes,
                            "open": sorted(
                                item.nodeid
                                for item in items
                                if item.nodeid not in settled
                                and not _skipped_by_mark(item)
                            ),
                        }
                    ),
                    encoding="utf-8",
                )
        if part is not None:
            if config.getoption("molt_replay_digest") != digest:
                raise pytest.UsageError("base collection changed during replay")
            index, count = map(int, part.split("/"))
            if not 0 <= index < count <= max(1, len(nodes)):
                raise pytest.UsageError("invalid base comparison partition")
            chosen = set(nodes[index::count])
            dropped = [item for item in items if item.nodeid not in chosen]
            items[:] = [item for item in items if item.nodeid in chosen]
            config.hook.pytest_deselected(items=dropped)
    workerinput = getattr(config, "workerinput", None)
    if workerinput is None or not workerinput.get(_LONG_POLES_FIRST, False):
        return
    # Every worker collects the same items and applies the same stable
    # partition, so xdist still sees one identical collection.
    poles = [item for item in items if item.get_closest_marker(LONG_POLE_MARKER)]
    if poles:
        rest = [item for item in items if not item.get_closest_marker(LONG_POLE_MARKER)]
        items[:] = poles + rest


def pytest_runtest_logreport(report: pytest.TestReport) -> None:
    node = getattr(report, "node", None)
    if node is not None:
        _last_report[node.gateway.id] = time.monotonic()


def _exit_text(popen: subprocess.Popen[bytes] | None) -> str:
    if popen is None:
        return "exit status unknown: no process handle"
    try:
        code = popen.wait(timeout=WORKER_EXIT_WAIT_S)
    except subprocess.TimeoutExpired:
        return (
            f"pid {popen.pid}, exit status unknown: "
            f"wait timed out after {WORKER_EXIT_WAIT_S} s"
        )
    if code >= 0:
        return f"pid {popen.pid}, exit code {code}"
    try:
        return f"pid {popen.pid}, {signal.Signals(-code).name}"
    except ValueError:
        return f"pid {popen.pid}, signal {-code}"


@pytest.hookimpl(optionalhook=True)
def pytest_testnodedown(node: WorkerController, error: object | None) -> None:
    if error is None:
        return
    worker = node.gateway.id
    # execnet keeps the worker's Popen on its gateway's IO.
    status = _exit_text(getattr(getattr(node.gateway, "_io", None), "popen", None))
    last = _last_report.get(worker)
    if last is not None:
        status += f", {time.monotonic() - last:.0f} s since its last report"
    _exit_status[worker] = status


@pytest.hookimpl(optionalhook=True)
def pytest_handlecrashitem(
    crashitem: str, report: pytest.TestReport, sched: Scheduling
) -> None:
    status = _exit_status.get(report.node.gateway.id)  # type: ignore[attr-defined]
    if status is not None:
        report.longrepr = f"{report.longrepr} ({status})"
