#!/usr/bin/env python3
"""Compare the existing Lean source evaluator with CPython by behavior family."""

import json
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def expression_evidence_sources():
    script = Path(__file__).resolve()
    molt_python = script.parents[1] / "lean/MoltPython"
    return [
        script, script.with_name("conformance_evidence.py"),
        molt_python / "Spec/Main.lean", molt_python / "Spec/ExpressionProtocol.lean",
        molt_python / "Semantics/EvalExpr.lean", molt_python / "Env.lean",
        molt_python / "Values.lean", molt_python / "Syntax.lean",
        molt_python / "Spec/IntDivMod.lean",
    ]


def node(tag, **fields):
    return {"tag": tag, **fields}


def literal(value):
    tag = {int: "int", bool: "bool", str: "str", list: "list", tuple: "tuple",
           type(None): "none"}[type(value)]
    if tag == "none":
        return node("none")
    if tag in {"list", "tuple"}:
        return node(tag, items=[literal(x) for x in value])
    return node(tag, value=value)


def binary(op, a, b):
    return node("binary", op=op, left=literal(a), right=literal(b))


def cases():
    values = [0, 1, -7, 1 << 100, False, True, None, "", "é🦊", [], [0], (), (0,)]
    for v in values:
        yield "literals", literal(v), repr(v)
        yield "truthiness", node("not", value=literal(v)), f"not ({v!r})"
    for a, b in ((7, -3), (-7, 3), (6, -3), (1 << 100, -1), (0, 4)):
        for op in ("+", "-", "*", "//", "%"):
            yield "integer arithmetic", binary(op, a, b), f"({a!r}) {op} ({b!r})"
        yield "integer arithmetic", node("neg", value=literal(a)), f"-({a!r})"
    for op in ("==", "!=", "<", "<=", ">", ">="):
        for a, b in ((-7, 3), (4, 4), (7, -3), ("é", "🦊"), (False, True)):
            yield "scalar comparison", node("compare", left=literal(a), ops=[op],
                                             rights=[literal(b)]), f"{a!r} {op} {b!r}"
    for a, b in ((True, 1), (False, 0), (None, 0)):
        yield "scalar comparison", node("compare", left=literal(a), ops=["=="],
                                         rights=[literal(b)]), f"{a!r} == {b!r}"
    stop = binary("//", 1, 0)
    yield "comparison chains", node("compare", left=literal(1), ops=["<", "<="],
                                     rights=[literal(2), literal(2)]), "1 < 2 <= 2"
    yield "comparison chains", node("compare", left=literal(2), ops=["<", "<"],
                                     rights=[literal(1), stop]), "2 < 1 < (1 // 0)"
    for v in values:
        for op in ("and", "or"):
            yield "operand-returning boolean control", node(op, left=literal(v),
                                                            right=literal("right")), f"{v!r} {op} 'right'"
        yield "conditional expression", node("if", test=literal(v), **{
            "then": literal("yes"), "else": literal("no"),
        }), f"'yes' if {v!r} else 'no'"
    yield "operand-returning boolean control", node("and", left=literal(0), right=stop), "0 and 1 // 0"
    yield "operand-returning boolean control", node("or", left=literal(7), right=stop), "7 or 1 // 0"
    yield "conditional expression", node("if", test=literal(True), **{
        "then": literal(7), "else": stop,
    }), "7 if True else 1 // 0"
    for op, a, b in (("+", "é", "🦊"), ("*", "é", -2), ("*", 2, "🦊"),
                     ("+", [1, True], [None]), ("+", (1,), (False, None))):
        yield "sequence operations", binary(op, a, b), f"{a!r} {op} {b!r}"
    for seq in ([3, False, "끝"], (3, False, "끝")):
        for idx in (-3, -1, 0, 2):
            yield "sequence subscription", node("subscript", value=literal(seq),
                                                 index=literal(idx)), f"{seq!r}[{idx}]"


def comparison_trace_cases():
    # The expressions are real CPython operands. The adapter logs entry even
    # if evaluation fails; the current model intentionally leaves errors unclassified.
    stop = (binary("//", 1, 0), "1 // 0")

    def val(v):
        return literal(v), repr(v)

    yield ["<", "<="], [val(1), val(2), val(2)]
    yield ["<", "<"], [val(1), val(2), val(3)]
    yield ["<", "<"], [val(10), val(2), val(3)]
    yield ["<", "<"], [val(2), val(1), stop]
    yield ["<", "<", "<"], [val(1), val(2), val(0), stop]
    yield ["<", "<"], [val(1), val(2), stop]
    yield ["<", "<"], [stop, val(2), val(3)]
    yield ["<", "<"], [val(1), val("incompatible"), stop]
    yield ["==", "!="], [val(True), val(1), val(0)]


def cpython_chain(ops, operands, labels):
    observed = []

    def on_operand(i):
        observed.append(labels[i])
        return eval(operands[i][1], {"__builtins__": {}})

    expr = "on_operand(0)" + "".join(
        f" {op} on_operand({i})" for i, op in enumerate(ops, 1)
    )
    try:
        outcome = {"return": eval(expr, {"__builtins__": {}, "on_operand": on_operand})}
    except (TypeError, ZeroDivisionError):
        outcome = {"status": "unclassified"}
    return {"outcome": outcome, "effects": observed}


def boolean_trace_cases():
    def val(v, truth_fails=False):
        return literal(v), repr(v), truth_fails

    stop = (binary("//", 1, 0), "1 // 0", False)
    yield "and", [val(False), val(True)]
    yield "or", [val(True), val(False)]
    yield "and", [val("left"), val(0), stop]
    yield "or", [val(""), val([0]), stop]
    yield "and", [val(True), val([0]), val([], truth_fails=True)]
    yield "or", [val(0), val(None), val([], truth_fails=True)]
    yield "and", [val(1, truth_fails=True), stop]
    yield "or", [val(0), val(None, truth_fails=True), stop]
    yield "and", [stop, val(1)]
    yield "or", [val(None), stop]
    yield "and", [val(1), val(1), val(1)]
    yield "or", [val(0), val(0), val(0)]


def cpython_boolean(op, operands, labels):
    effects = []
    seen = {}

    class ObservedOperand:
        def __init__(self, i, value, truth_fails):
            self.i = i
            self.value = value
            self.truth_fails = truth_fails

        def __bool__(self):
            effects.append(f"truth:{labels[self.i]}")
            if self.truth_fails:
                raise RuntimeError("truth hook interrupted")
            return bool(self.value)

    def on_operand(i):
        effects.append(f"eval:{labels[i]}")
        _, source, truth_fails = operands[i]
        value = eval(source, {"__builtins__": {}})
        seen[i] = ObservedOperand(i, value, truth_fails)
        return seen[i]

    source = f" {op} ".join(f"on_operand({i})" for i in range(len(operands)))
    try:
        result = eval(source, {"__builtins__": {}, "on_operand": on_operand})
    except (ZeroDivisionError, RuntimeError):
        outcome = {"status": "unclassified"}
    else:
        if result is not seen[result.i]:
            raise AssertionError("CPython did not return the selected object")
        outcome = {"return": literal(result.value), "selected": labels[result.i]}
    return {"outcome": outcome, "effects": effects}


def nested_boolean_cases():
    yield ("or", ("and", 0, 1), 2), [(False, True), (True,), (False,)]
    yield ("and", ("or", 0, 1), 2), [(True, False), (False,), (True,)]
    yield ("and", ("and", 0, 1), 2), [(False, True), (True,), (True,)]
    yield ("or", ("or", 0, 1), 2), [(True, False), (False,), (False,)]
    yield ("and", 0, ("or", 1, 2)), [(True,), (False,), (True,)]
    yield ("or", 0, ("and", 1, 2)), [(False,), (True,), (False,)]
    yield ("or", ("and", 0, 1), 2), [(False, None), (True,), (False,)]
    yield ("or", ("and", 0, 1), 2), [(None,), (True,), (False,)]
    yield ("and", 0, 1, ("or", 2, 3)), [(True,), (True,), (False,), (True,)]


def flow_expression(tree):
    if isinstance(tree, int):
        return node("probe", index=tree), f"operand({tree})"
    tag, *children = tree
    items, operands = zip(*(flow_expression(child) for child in children), strict=True)
    return node(tag, items=items), "(" + f" {tag} ".join(operands) + ")"


def cpython_boolean_flow(syntax, mode, scripts, labels):
    effects = []
    seen = {}

    class Probe:
        def __init__(self, index):
            self.index = index
            self.remaining = iter(scripts[index])

        def __bool__(self):
            effects.append(f"truth:{labels[self.index]}")
            verdict = next(self.remaining, None)
            if verdict is None:
                raise RuntimeError("scripted truth did not return")
            return verdict

    def operand(index):
        effects.append(f"eval:{labels[index]}")
        seen[index] = Probe(index)
        return seen[index]

    if mode == "condition":
        syntax = f"True if {syntax} else False"
    try:
        selected = eval(syntax, {"__builtins__": {}, "operand": operand})
    except RuntimeError:
        outcome = {"status": "unclassified"}
    else:
        if mode == "condition":
            outcome = {"return": selected}
        else:
            if selected is not seen[selected.index]:
                raise AssertionError("CPython did not return the selected object")
            outcome = {"selected": labels[selected.index], "return": literal(selected.index)}
    return {"outcome": outcome, "effects": effects}


def rich_comparison_cases():
    # Each pair describes whether __bool__ returns, and whether comparison fails.
    yield ["<"], [(None, False)], None
    yield ["<", "<="], [(True, False), (None, False)], None
    yield ["<", "<="], [(False, False), (None, True)], 2
    yield ["<", "<="], [(None, False), (True, False)], None
    yield ["<", "<="], [(True, False), (True, True)], None
    yield ["<", "<="], [(True, True), (True, False)], 2
    yield ["<", "<="], [(True, False), (True, False)], 0
    yield ["<", "<="], [(True, False), (True, False)], 2
    yield ["==", "!=", ">"], [(True, False), (False, False), (None, True)], None
    yield ["==", "!=", ">="], [(True, False), (True, False), (False, False)], None


def cpython_rich_comparison(ops, results, fail_operand):
    effects = []
    produced = {}

    class Result:
        def __init__(self, label, truth):
            self.label = label
            self.truth = truth

        def __bool__(self):
            effects.append(f"truth:{self.label}")
            if self.truth is None:
                raise RuntimeError("comparison result truth failed")
            return self.truth

    class Operand:
        def __init__(self, i):
            self.i = i

        def compare(self, other, op):
            effects.append(f"compare:operand-{self.i}:operand-{other.i}")
            if self.i + 1 != other.i or ops[self.i] != op:
                raise AssertionError("comparison used the wrong operand or operator")
            truth, failed = results[self.i]
            if failed:
                raise RuntimeError("comparison failed")
            label = f"result-{self.i}"
            produced[label] = Result(label, truth)
            return produced[label]

        def __lt__(self, other):
            return self.compare(other, "<")

        def __le__(self, other):
            return self.compare(other, "<=")

        def __gt__(self, other):
            return self.compare(other, ">")

        def __ge__(self, other):
            return self.compare(other, ">=")

        def __eq__(self, other):
            return self.compare(other, "==")

        def __ne__(self, other):
            return self.compare(other, "!=")

    def operand(i):
        effects.append(f"eval:operand-{i}")
        if i == fail_operand:
            raise ZeroDivisionError
        return Operand(i)

    syntax = "operand(0)" + "".join(
        f" {op} operand({i})" for i, op in enumerate(ops, 1)
    )
    try:
        selected = eval(syntax, {"__builtins__": {}, "operand": operand})
    except (RuntimeError, ZeroDivisionError):
        outcome = {"status": "unclassified"}
    else:
        if selected is not produced[selected.label]:
            raise AssertionError("CPython did not return the original comparison object")
        outcome = {"selected": selected.label}
    return {"outcome": outcome, "effects": effects}


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_expr_spec.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    records = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-expression-spec-") as tmp:
        path = Path(tmp) / "request.json"

        def run(inputs, operation="expression.eval"):
            path.write_text(json.dumps({
                "version": 1, "operation": operation, "inputs": inputs,
            }), encoding="utf-8")
            return subprocess.run([executable, path], capture_output=True, text=True, timeout=20)

        asts = [ast for _, ast, _ in records]
        outcomes = read_reply(executable, "expression.eval", run(asts), len(asts))
        counts = Counter()
        for index, ((family, ast, source), output) in enumerate(zip(records, outcomes, strict=True)):
            expected = {"return": literal(eval(source, {"__builtins__": {}}))}
            require_equal(
                executable, "expression.eval",
                {"ast": ast, "source": source, "family": family}, expected, output,
                index=index,
            )
            counts[family] += 1
        unknown = run([binary("//", 1, 0)])
        outcome = read_reply(executable, "expression.eval", unknown, 1)
        compare_rows(executable, "expression.eval", [binary("//", 1, 0)],
                     [{"status": "unclassified"}], outcome)
        malformed = node("call")
        require_equal(executable, "expression.eval", malformed, 2,
                      run([malformed]).returncode, kind="protocol_error")
        trace_inputs, trace_expected = [], []
        for ops, operands in comparison_trace_cases():
            labels = [f"operand-{i}" for i in range(len(operands))]
            trace_inputs.append({"ops": ops, "operands": [
                {"label": label, "value": value}
                for label, (value, _) in zip(labels, operands, strict=True)
            ]})
            trace_expected.append(cpython_chain(ops, operands, labels))
        outcomes = read_reply(executable, "expression.compare_trace",
                              run(trace_inputs, "expression.compare_trace"), len(trace_inputs))
        compare_rows(executable, "expression.compare_trace", trace_inputs, trace_expected, outcomes)
        trace_outcomes = outcomes
        malformed = {"ops": ["<"], "operands": []}
        require_equal(executable, "expression.compare_trace", malformed, 2,
                      run([malformed], "expression.compare_trace").returncode, kind="protocol_error")
        expression_sources = expression_evidence_sources()
        record_reference_pass(executable, "expression.compare_trace", trace_inputs,
                              trace_expected, trace_outcomes, expression_sources)
        bool_inputs, bool_expected = [], []
        for op, operands in boolean_trace_cases():
            labels = [f"operand-{i}" for i in range(len(operands))]
            bool_inputs.append({"op": op, "operands": [
                {"label": label, "value": ast, "truth_fails": truth_fails}
                for label, (ast, _, truth_fails) in zip(labels, operands, strict=True)
            ]})
            bool_expected.append(cpython_boolean(op, operands, labels))
        outcomes = read_reply(executable, "expression.bool_trace",
                              run(bool_inputs, "expression.bool_trace"), len(bool_inputs))
        compare_rows(executable, "expression.bool_trace", bool_inputs, bool_expected, outcomes)
        malformed = {"op": "and", "operands": []}
        require_equal(executable, "expression.bool_trace", malformed, 2,
                      run([malformed], "expression.bool_trace").returncode, kind="protocol_error")
        record_reference_pass(executable, "expression.bool_trace", bool_inputs,
                              bool_expected, outcomes, expression_sources)
        flow_inputs, flow_expected = [], []
        for tree, scripts in nested_boolean_cases():
            control, syntax = flow_expression(tree)
            labels = [f"operand-{i}" for i in range(len(scripts))]
            for mode in ("value", "condition"):
                flow_inputs.append({
                    "tree": control, "python_minor": sys.version_info.minor, "mode": mode,
                    "operands": [
                        {"label": label, "value": literal(i), "truth_script": script}
                        for i, (label, script) in enumerate(zip(labels, scripts, strict=True))
                    ],
                })
                flow_expected.append(cpython_boolean_flow(syntax, mode, scripts, labels))
        outcomes = read_reply(executable, "expression.bool_flow",
                              run(flow_inputs, "expression.bool_flow"), len(flow_inputs))
        compare_rows(executable, "expression.bool_flow", flow_inputs, flow_expected, outcomes)
        unknown_minor = dict(flow_inputs[0], python_minor=16)
        malformed = unknown_minor
        require_equal(executable, "expression.bool_flow", malformed, 2,
                      run([malformed], "expression.bool_flow").returncode, kind="protocol_error")
        rich_inputs, rich_expected = [], []
        for ops, results, fail_operand in rich_comparison_cases():
            rich_inputs.append({
                "ops": ops,
                "operands": [
                    {"label": f"operand-{i}", "value": (
                        binary("//", 1, 0) if i == fail_operand else literal(i)
                    )}
                    for i in range(len(ops) + 1)
                ],
                "results": [
                    {"label": f"result-{i}", "truth": truth, "compare_fails": failed}
                    for i, (truth, failed) in enumerate(results)
                ],
            })
            rich_expected.append(cpython_rich_comparison(ops, results, fail_operand))
        outcomes = read_reply(executable, "expression.rich_compare",
                              run(rich_inputs, "expression.rich_compare"), len(rich_inputs))
        compare_rows(executable, "expression.rich_compare", rich_inputs, rich_expected, outcomes)
        malformed = dict(rich_inputs[0], results=[])
        require_equal(executable, "expression.rich_compare", malformed, 2,
                      run([malformed], "expression.rich_compare").returncode, kind="protocol_error")
        record_reference_pass(executable, "expression.rich_compare", rich_inputs,
                              rich_expected, outcomes, expression_sources)
    print(f"CPython {sys.version.split()[0]}: {len(rich_expected)} rich comparison traces")
    print(f"CPython {sys.version.split()[0]}: {len(flow_expected)} nested Boolean traces")
    print(f"CPython {sys.version.split()[0]}: {len(bool_expected)} Boolean evaluation and truth traces")
    print(f"CPython {sys.version.split()[0]}: {len(trace_expected)} comparison operand traces")
    print(f"CPython {sys.version.split()[0]}: {len(records)} modeled observations across {len(counts)} families")
    for family, count in sorted(counts.items()):
        print(f"  {family}: {count}")


if __name__ == "__main__":
    main()
