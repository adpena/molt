"""Pytest's JUnit boundary: each test's collected node ID and its outcome.

``molt.pytest_capacity_plugin`` records every collected item's node ID as the
``molt_nodeid`` property of its JUnit testcase. That ID, not the testcase's
``file`` and ``classname``, names the test: a definition's file can lie
outside the test tree (Hypothesis's inherited ``runTest``), and a generated
class has no module path. A landing reruns a failed test by this ID
(``tools/molt_dev_gates.py``), and postsubmit names failing tests by it.
A report that carries the property also proves the checkout's plugin
accepts the node-selection options (``--molt-run-nodes``,
``--molt-skip-nodes``), which ship with it.
"""

from __future__ import annotations

from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path
from xml.etree import ElementTree

NODE_ID_PROPERTY = "molt_nodeid"


class PytestOutcome(StrEnum):
    PASSED = "passed"
    FAILED = "failed"
    SKIPPED = "skipped"


def collected_nodeid(case: ElementTree.Element) -> str | None:
    """The node ID the plugin recorded on one testcase, if it recorded one."""
    values = [
        prop.get("value", "")
        for prop in case.findall("./properties/property")
        if prop.get("name") == NODE_ID_PROPERTY
    ]
    if not values:
        return None
    if len(set(values)) != 1 or not values[0]:
        raise ValueError(
            f"testcase records conflicting node IDs: {sorted(set(values))}"
        )
    return values[0]


@dataclass(frozen=True, slots=True)
class PytestFailure:
    """Pytest-authored call failure evidence from one collected node."""

    message: str
    traceback: str


@dataclass(frozen=True, slots=True)
class PytestResult:
    outcome: PytestOutcome
    failure: PytestFailure | None


def junit_results(
    path: Path, *, require_call_outcomes: bool = False
) -> dict[str, PytestResult]:
    """Every executed test of one report, by collected node ID.

    A testcase without the property is a collection error or a module-level
    skip, which names no executed test: a skip is dropped, and a failure
    raises, since no rerun can select it. Setup, call and teardown may each
    report; a later phase never erases an earlier failure. A strict report
    rejects setup and teardown errors, which cannot qualify an execution.
    """
    try:
        tree = ElementTree.parse(path)
    except (OSError, ElementTree.ParseError) as exc:
        raise ValueError(f"cannot read pytest JUnit {path}: {exc}") from exc
    outcomes: dict[str, PytestResult] = {}
    for case in tree.iter("testcase"):
        error = case.find("error") is not None
        if require_call_outcomes and error:
            raise ValueError(f"{path}: pytest reported an error outside the test body")
        failure = case.find("failure")
        failed = failure is not None or error
        node = collected_nodeid(case)
        if node is None:
            if failed:
                raise ValueError(
                    f"{path}: a failure names no collected test "
                    f"({case.get('classname', '')}::{case.get('name', '')})"
                )
            if case.find("skipped") is not None:
                continue
            raise ValueError(f"{path}: a test has no {NODE_ID_PROPERTY} property")
        outcome = (
            PytestOutcome.FAILED
            if failed
            else PytestOutcome.SKIPPED
            if case.find("skipped") is not None
            else PytestOutcome.PASSED
        )
        if require_call_outcomes and node in outcomes:
            raise ValueError(f"{path}: repeated testcase for {node}")
        earlier = outcomes.get(node)
        if earlier is None or earlier.outcome is not PytestOutcome.FAILED:
            outcomes[node] = PytestResult(
                outcome,
                PytestFailure(failure.get("message", ""), failure.text or "")
                if failure is not None and not error
                else None,
            )
    return outcomes


def junit_outcomes(path: Path) -> dict[str, PytestOutcome]:
    """Every executed node's outcome, independent of diagnostic text."""
    return {node: result.outcome for node, result in junit_results(path).items()}
