"""Observe math.prod's iterator and Python multiplication result boundary."""
from itertools import product
import json
import math
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "math.prod_lifecycle"
PULLS = ((), ("three",), ("incompatible", "raises"), ("three", "reflected"),
         ("wide", "three", "reflected", "three"), ("reflected", "reflected", "zero"),
         ("three", "zero", "wide"), ("three", "raises", "reflected"),
         ("reflected", "raises"), ("three", "reflected", "reflected"))

def observe(row):
    trace = []
    iter_error, pull_error, mul_error = (RuntimeError(x) for x in ("iter", "pull", "multiply"))

    def returned():
        if row["answer"] == "none":
            return None
        if row["answer"] == "raises":
            raise mul_error
        return custom

    def token(value):
        if value is right:
            return "right"
        if value is incompatible:
            return "incompatible"
        return str(value)

    class Custom:
        def __mul__(self, other):
            trace.append("mul:" + token(other))
            return returned()

    class Right:
        def __rmul__(self, other):
            trace.append("rmul:" + token(other))
            return returned()

    custom, right, incompatible = Custom(), Right(), object()
    choices = {"three": 3, "zero": 0, "wide": 2**95,
               "reflected": right, "incompatible": incompatible}
    pulls = iter(row["pulls"])

    class Iterator:
        def __next__(self):
            trace.append("next")
            operand = next(pulls)
            if operand == "raises":
                raise pull_error
            return choices[operand]

    class Iterable:
        def __iter__(self):
            trace.append("iter")
            if row["iterator"] == "raises":
                raise iter_error
            return 5 if row["iterator"] == "invalid" else Iterator()

    starts = {"small": -7, "wide": 2**100, "custom": custom, "none": None}
    args = {} if row["start"] == "omitted" else {"start": starts[row["start"]]}
    try:
        result = math.prod(Iterable(), **args)
    except Exception as exc:
        outcome = ("IteratorError" if exc is iter_error else "PullError" if exc is pull_error
                   else "MultiplyError" if exc is mul_error else type(exc).__name__)
    else:
        outcome = "original-custom" if result is custom else str(result)
    return {"trace": trace, "outcome": outcome}

def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_math_prod.py /path/to/python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    rows = [dict(minor=sys.version_info.minor, iterator=entry, start=start, answer=answer, pulls=list(pulls))
            for entry, start, answer, pulls in product(("ok", "invalid", "raises"),
                ("omitted", "small", "wide", "custom", "none"), ("keep", "none", "raises"), PULLS)]
    expected = [observe(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-math-prod-") as root:
        request = Path(root) / "request.json"
        def replay(data):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": data}), encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=15)
        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for k, v in (("minor", 16), ("iterator", "maybe"), ("start", "unknown"),
                     ("answer", "invalid"), ("pulls", ["unknown"])):
            case = {**rows[0], k: v}
            bad = replay([case])
            require_equal(checker, OP, case, 2, bad.returncode, kind="protocol_error")
            require_equal(checker, OP, case, "", bad.stdout, kind="protocol_output")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, actual, [script,
        script.with_name("conformance_evidence.py"), spec / "Main.lean",
        spec / "ProductLifecycle.lean", spec / "SumLifecycle.lean"])
    print(f"{len(rows)} product lifecycle cases matched CPython {sys.version.split()[0]}; five controls rejected")

if __name__ == "__main__":
    main()
