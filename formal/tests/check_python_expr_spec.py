#!/usr/bin/env python3
"""Compare the existing Lean source evaluator with CPython by behavior family."""

import json
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path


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


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_expr_spec.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    records = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-expression-spec-") as tmp:
        path = Path(tmp) / "request.json"

        def run(inputs):
            path.write_text(json.dumps({
                "version": 1, "operation": "expression.eval", "inputs": inputs,
            }), encoding="utf-8")
            return subprocess.run([executable, path], capture_output=True, text=True, timeout=20)

        got = run([ast for _, ast, _ in records])
        got.check_returncode()
        reply = json.loads(got.stdout)
        if reply["version"] != 1:
            raise AssertionError("wrong expression protocol version")
        counts = Counter()
        for (family, _, source), output in zip(records, reply["outputs"], strict=True):
            expected = {"return": literal(eval(source, {"__builtins__": {}}))}
            if output != expected:
                raise AssertionError((family, source, output, expected))
            counts[family] += 1
        unknown = run([binary("//", 1, 0)])
        unknown.check_returncode()
        if json.loads(unknown.stdout)["outputs"] != [{"status": "unclassified"}]:
            raise AssertionError("legacy model failures may not claim an exception class")
        if run([node("call")]).returncode != 2:
            raise AssertionError("unmodeled syntax did not fail closed")
    print(f"CPython {sys.version.split()[0]}: {len(records)} modeled observations across {len(counts)} families")
    for family, count in sorted(counts.items()):
        print(f"  {family}: {count}")


if __name__ == "__main__":
    main()
