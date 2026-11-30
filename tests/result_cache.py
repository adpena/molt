"""Record whole-file passes for the presubmit test result cache.

Loaded with ``-p tests.result_cache --molt-result-keys=PATH`` by the landing
controller (tools/test_result_cache.py). Under xdist the controller process
receives every report, so it alone records; a stopped session records nothing,
because a file it stopped inside may hold nodes that never ran.
"""

from __future__ import annotations

import json
from collections import defaultdict
from pathlib import Path

import pytest


class _Recorder:
    def __init__(self, keys: dict[str, str], directory: Path) -> None:
        self.keys = keys
        self.directory = directory
        self.passed: dict[str, set[str]] = defaultdict(set)
        self.failed: set[str] = set()
        self.seconds: dict[str, float] = defaultdict(float)

    def pytest_runtest_logreport(self, report: pytest.TestReport) -> None:
        test = report.nodeid.partition("::")[0]
        if test not in self.keys:
            return
        self.seconds[test] += report.duration
        if report.failed:
            self.failed.add(test)
        elif report.when == "call" and report.passed:
            self.passed[test].add(report.nodeid)

    def pytest_collectreport(self, report: pytest.CollectReport) -> None:
        if not report.passed:
            self.failed.add(report.nodeid.partition("::")[0])

    def pytest_sessionfinish(self, session: pytest.Session, exitstatus: int) -> None:
        if session.shouldfail or session.shouldstop or exitstatus not in (0, 1, 5):
            return
        from tools.test_result_cache import record_pass

        for test, nodes in self.passed.items():
            if test not in self.failed and nodes:
                record_pass(
                    self.keys[test],
                    test,
                    nodes,
                    self.seconds[test],
                    directory=self.directory,
                )


def pytest_addoption(parser: pytest.Parser) -> None:
    parser.addoption(
        "--molt-result-keys",
        default=None,
        help="JSON file naming each test file's result-cache key",
    )


def pytest_configure(config: pytest.Config) -> None:
    path = config.getoption("--molt-result-keys")
    if path is None or hasattr(config, "workerinput") or config.option.collectonly:
        return
    keys_path = Path(path)
    keys = json.loads(keys_path.read_text(encoding="utf-8"))
    # The key file sits in <cache>/keys/: records go to <cache>.
    config.pluginmanager.register(
        _Recorder(keys, keys_path.parent.parent), "molt-result-cache-recorder"
    )
