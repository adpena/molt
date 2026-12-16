"""Execute the frontend's structured expression IR against Python callbacks.

This intentionally stops before the TIR backends: it makes truth-observation
regressions a seconds-scale test, not a substitute for native/WASM differential
execution of the sibling corpus.
"""

from __future__ import annotations

import operator
import sys
from collections.abc import Callable

import pytest

from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.frontend import SimpleTIRGenerator
from molt.frontend._types import SimpleIROp
from tests.namespace_summary_test_support import rust_own_namespace_writes

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


def _execute_expression_ops(ops: list[SimpleIROp], inputs: dict[str, _Probe]) -> object:
    missing = object()
    values: dict[str, object] = dict(inputs)
    variables: dict[str, object] = {}
    homes: dict[int, object] = {}
    frames: list[tuple[bool, bool]] = []
    active = True
    completed_branch = False
    comparisons = {
        "eq": operator.eq,
        "ne": operator.ne,
        "lt": operator.lt,
        "le": operator.le,
        "gt": operator.gt,
        "ge": operator.ge,
        "is": operator.is_,
        "contains": operator.contains,
    }

    def read(value: str) -> object:
        return values[value]

    for op in ops:
        kind = op["kind"]
        if kind == "if":
            branch = bool(read(op["args"][0])) if active else False
            frames.append((active, branch))
            active = active and branch
        elif kind == "else":
            parent, branch = frames[-1]
            active = parent and not branch
        elif kind == "end_if":
            active, completed_branch = frames.pop()
        elif not active:
            continue
        elif kind in {
            "line",
            "check_exception",
            "trace_enter_slot",
            "trace_exit",
            "frame_context_set",
            "frame_set_location",
        }:
            continue
        elif kind == "frame_home_store":
            # A frame home holds a local's binding; the result is the value.
            homes[op["value"]] = values[op["out"]] = read(op["args"][0])
        elif kind == "frame_home_load":
            values[op["out"]] = homes[op["value"]]
        elif kind == "store_var":
            variables[op["var"]] = read(op["args"][0])
        elif kind == "load_var":
            values[op["out"]] = variables[op["var"]]
        elif kind in {"identity_alias", "binding_alias"}:
            values[op["out"]] = read(op["args"][0])
        elif kind == "phi":
            values[op["out"]] = read(op["args"][0 if completed_branch else 1])
        elif kind == "missing":
            values[op["out"]] = missing
        elif kind == "const_none":
            values[op["out"]] = None
        elif kind in {"const", "const_bool"}:
            values[op["out"]] = op["value"]
        elif kind == "bool":
            values[op["out"]] = bool(read(op["args"][0]))
        elif kind == "not":
            values[op["out"]] = not read(op["args"][0])
        elif kind in comparisons:
            values[op["out"]] = comparisons[kind](
                read(op["args"][0]), read(op["args"][1])
            )
        elif kind == "ret":
            return read(op["args"][0])
        else:
            pytest.fail(f"unmodeled expression operation: {kind}")
    pytest.fail("expression IR did not return")


class _Probe:
    def __init__(self, name: str, events: list[str], first: bool, raises: bool):
        self.name = name
        self.events = events
        self.next_truth = first
        self.raises = raises

    def __bool__(self) -> bool:
        self.events.append(f"{self.name}:{self.next_truth}")
        if self.raises:
            raise ValueError(self.name)
        result = self.next_truth
        self.next_truth = not result
        return result

    def _compare(self, other: _Probe, symbol: str) -> _Probe:
        self.events.append(f"{self.name}{symbol}{other.name}")
        return self

    def __eq__(self, other: _Probe) -> _Probe:
        return self._compare(other, "==")

    def __ne__(self, other: _Probe) -> _Probe:
        return self._compare(other, "!=")

    def __lt__(self, other: _Probe) -> _Probe:
        return self._compare(other, "<")

    def __le__(self, other: _Probe) -> _Probe:
        return self._compare(other, "<=")

    def __gt__(self, other: _Probe) -> _Probe:
        return self._compare(other, ">")

    def __ge__(self, other: _Probe) -> _Probe:
        return self._compare(other, ">=")


def _observe(
    run: Callable[[dict[str, _Probe]], object], *, first: bool, raises: bool
) -> tuple[tuple[str, object], list[str]]:
    events: list[str] = []
    inputs = {name: _Probe(name, events, first, raises) for name in "abcd"}
    try:
        result = run(inputs)
        outcome = ("value", result.name if isinstance(result, _Probe) else result)
    except ValueError as error:
        outcome = ("error", str(error))
    return outcome, events


def _lower(source: str, open_graph: bool, version: tuple[int, int]) -> list[SimpleIROp]:
    generator = SimpleTIRGenerator(
        target_python=version,
        namespace_premise=None if open_graph else PythonNamespacePremise((), 0, 0, ()),
    )
    if not open_graph:
        generator.namespace_own_writes = rust_own_namespace_writes(
            source, target_python=version
        )
    generator.visit(generator.prepare_source(source))
    return next(
        function["ops"]
        for function in generator.to_json()["functions"]
        if function["name"].endswith(".probe")
    )


@pytest.mark.parametrize("open_graph", [False, True])
@pytest.mark.parametrize("condition", [False, True])
@pytest.mark.parametrize("first,raises", [(False, False), (True, False), (True, True)])
@pytest.mark.parametrize(
    "expression",
    [
        "a and b and c",
        "a or b or c",
        "(a and b) or c",
        "(a or b) and c",
        "a < b < c",
        "(a < b < c) and d",
        "(a and b if True else c) or d",
        "not (a and b)",
        "(not (a and b)) or d",
        "a if b and c else d",
    ]
    + [
        expression
        for symbol in ("==", "!=", "<", "<=", ">", ">=")
        for expression in (
            f"a {symbol} b",
            f"(a {symbol} b) and d",
            f"(a {symbol} b {symbol} c) or d",
        )
    ],
)
def test_expression_callback_trace_matches_running_cpython(
    open_graph: bool,
    condition: bool,
    first: bool,
    raises: bool,
    expression: str,
) -> None:
    body = (
        f"if {expression}:\n  return 1\n return 0"
        if condition
        else f"return {expression}"
    )
    source = f"def probe(a,b,c,d):\n {body}\n"
    namespace: dict[str, object] = {}
    exec(compile(source, "<truth-oracle>", "exec"), namespace)
    ops = _lower(source, open_graph, sys.version_info[:2])
    probe = namespace["probe"]
    assert callable(probe)
    expected = _observe(lambda inputs: probe(**inputs), first=first, raises=raises)
    actual = _observe(
        lambda inputs: _execute_expression_ops(ops, inputs), first=first, raises=raises
    )
    assert actual == expected


@pytest.mark.parametrize("open_graph", [False, True])
@pytest.mark.parametrize("version", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize(
    "expression,first,old_value",
    [
        ("(a and b) or c", False, "a"),
        ("(a or b) and c", True, "a"),
    ],
)
def test_nested_value_boolop_version_boundary(
    open_graph: bool,
    version: tuple[int, int],
    expression: str,
    first: bool,
    old_value: str,
) -> None:
    ops = _lower(f"def probe(a,b,c,d):\n return {expression}", open_graph, version)
    actual = _observe(
        lambda inputs: _execute_expression_ops(ops, inputs), first=first, raises=False
    )
    expected_events = [f"a:{first}"]
    if version < (3, 14):
        expected_events.append(f"a:{not first}")
    assert actual == (
        ("value", old_value if version < (3, 14) else "c"),
        expected_events,
    )
