"""Reference cases for math.dist acquisition, dimension validation and conversion order."""
from itertools import product
import json
import math
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "math.dist_custody"


def observe(row):
    trace = []
    conversion = RuntimeError("conversion")
    iteration = LookupError("iteration")

    class Scalar:
        def __init__(self, name, value, fails):
            self.name, self.value, self.fails = name, value, fails

        def __float__(self):
            trace.append("float:" + self.name)
            if self.fails:
                raise conversion
            return float(self.value)

    class Sequence:
        def __init__(self, side, items):
            self.side, self.items = side, items

        def __iter__(self):
            trace.append("iter:" + self.side)
            if self.side == "q" and row["kind"] == "right-iter-fault":
                raise iteration
            return iter(self.items)

        def __len__(self):
            trace.append("len:" + self.side)
            return len(self.items)

    class TupleSubclass(tuple):
        def __iter__(self):
            trace.append("unexpected tuple iteration")
            return super().__iter__()

        def __len__(self):
            trace.append("unexpected tuple length")
            return super().__len__()

    p = [Scalar(f"p{i}", i, row["left_fault"] and i == 0) for i in range(row["left"])]
    q = [Scalar(f"q{i}", i + 1, row["right_fault"] and i == 0) for i in range(row["right"])]
    operands = (TupleSubclass(p), TupleSubclass(q)) if row["kind"] == "tuple-subclass" else (
        Sequence("p", p), Sequence("q", q))
    try:
        distance = math.dist(*operands)
    except Exception as exc:
        if exc is conversion:
            outcome = "same-float-error"
        elif exc is iteration:
            outcome = "same-iter-error"
        elif type(exc) is ValueError and str(exc) == "both points must have the same number of dimensions":
            outcome = "ValueError"
        else:
            raise
    else:
        # These are unit differences; identify the exact expected result only
        # for the bounded fixture. This is not the general floating norm.
        outcome = {0.0.hex(): "square:0", 1.0.hex(): "square:1",
                   "0x1.6a09e667f3bcdp+0": "square:2"}[distance.hex()]
    return {"events": trace, "outcome": outcome}


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_math_dist.py /path/to/python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    kinds = ("general", "tuple-subclass", "right-iter-fault")
    cases = [dict(minor=sys.version_info.minor, kind=kind, left=p, right=q, left_fault=lf, right_fault=rf)
             for kind, p, q, lf, rf in product(kinds, range(3), range(3), (False, True), (False, True))]
    expected = list(map(observe, cases))
    with tempfile.TemporaryDirectory(prefix="molt-dist-") as root:
        request = Path(root) / "request.json"

        def replay(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=15)

        actual = read_reply(checker, OP, replay(cases), len(cases))
        compare_rows(checker, OP, cases, expected, actual)
        for name, value in (("minor", 16), ("kind", "invalid"), ("left", 3), ("right_fault", None)):
            bad = {**cases[0], name: value}
            result = replay([bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, cases, expected, actual, [script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "DistCustody.lean"])
    print(f"{len(cases)} dist custody cases matched CPython {sys.version.split()[0]}; four controls rejected")


if __name__ == "__main__":
    main()
