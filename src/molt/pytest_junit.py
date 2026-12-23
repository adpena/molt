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
ERROR_PHASE_PROPERTY = "molt_error_phase"
COLLECTED_PROPERTY = "molt_collected"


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


def crashed_nodeid(case: ElementTree.Element) -> str | None:
    """The node ID of a test whose xdist worker crashed, or None.

    xdist reports the crash from the controller, so the item's properties
    never reach the testcase (JUnit writes them on teardown). The report's
    location is the node ID's file, and JUnit derives ``classname`` and
    ``name`` from the node ID itself, so the three name it exactly.
    """
    file, classname, name = (case.get(key, "") for key in ("file", "classname", "name"))
    module = file.removesuffix(".py").replace("/", ".")
    if not name or not file.endswith(".py"):
        return None
    if classname == module:
        classes: list[str] = []
    elif classname.startswith(f"{module}."):
        classes = classname[len(module) + 1 :].split(".")
    else:
        return None
    return "::".join((file, *classes, name))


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
    path: Path,
    *,
    require_call_outcomes: bool = False,
    require_complete: bool = False,
    allow_setup_errors: bool = False,
) -> dict[str, PytestResult]:
    """Every executed test of one report, by collected node ID.

    A failed testcase without the property is a crashed worker's test
    (``crashed_nodeid``) or a collection error, which names no executed test
    and raises, since no rerun can select it; a module-level skip is dropped. Setup, call and teardown may each
    report; a later phase never erases an earlier failure. A strict report
    rejects errors outside the call. A complete retirement inventory may
    include named setup failures without a call diagnostic. Teardown errors
    could conceal a passing call and remain inadmissible.
    """
    try:
        tree = ElementTree.parse(path)
    except (OSError, ElementTree.ParseError) as exc:
        raise ValueError(f"cannot read pytest JUnit {path}: {exc}") from exc
    require_call_outcomes = require_call_outcomes or require_complete
    outcomes: dict[str, PytestResult] = {}
    for case in tree.iter("testcase"):
        errors = case.findall("error")
        error = bool(errors)
        phases = [
            prop.get("value")
            for prop in case.findall("./properties/property")
            if prop.get("name") == ERROR_PHASE_PROPERTY
        ]
        if (
            require_call_outcomes
            and (error or phases)
            and not (
                allow_setup_errors
                and require_complete
                and len(errors) == 1
                and phases == ["setup"]
                and case.find("failure") is None
                and case.find("skipped") is None
            )
        ):
            raise ValueError(f"{path}: pytest reported an error outside the test body")
        failure = case.find("failure")
        failed = failure is not None or error
        node = collected_nodeid(case)
        if node is None and failed and not require_complete:
            node = crashed_nodeid(case)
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
    if require_complete:
        recorded = {
            prop.get("value", "")
            for prop in tree.findall(".//testsuite/properties/property")
            if prop.get("name") == COLLECTED_PROPERTY
        }
        # The count the session recorded is the proof, zero included: a skip
        # list that covers every node leaves a complete session with no test.
        if recorded != {str(len(outcomes))}:
            raise ValueError(f"{path}: incomplete pytest session")
    return outcomes


def junit_outcomes(path: Path) -> dict[str, PytestOutcome]:
    """Every executed node's outcome, independent of diagnostic text."""
    return {node: result.outcome for node, result in junit_results(path).items()}
