"""Pinned CPython oracle for pairwise accumulation and effect order."""
from ctypes import c_long, sizeof
from itertools import product
import json
import math
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "math.sumprod_lifecycle"
LEFT = ((), ("small",), ("wide",), ("pull-error",), ("small", "pull-error"),
        ("multiply-error", "small"), ("addition-error", "small"), ("small", "wide", "small"))
RIGHT = ((), ("small",), ("wide",), ("pull-error",), ("small", "pull-error"),
         ("small", "wide"), ("small", "wide", "small"))

def observe_slot(row):
    """Exercise cached native advance and a late-resolving Python slot separately."""
    mode, right = row["mode"], row["map_side"] == "right"
    trace = []

    class Map(map):
        pass

    def identify(value):
        trace.append(f"map:{value}")
        return value

    def old(self):
        trace.append("old")
        return map.__next__(self)

    def new(self):
        trace.append("new")
        return map.__next__(self)

    if mode == "python":
        Map.__next__ = old

    class Other:
        def __iter__(self):
            self.position = 0
            if mode == "during-acquisition":
                Map.__next__ = new
            return self

        def __next__(self):
            self.position += 1
            trace.append(f"other:{self.position}")
            if self.position == 1 and mode != "during-acquisition":
                Map.__next__ = new
            if self.position > 2:
                raise StopIteration
            return self.position

    mapped, peer = Map(identify, [3, 5]), Other()
    result = math.sumprod(peer, mapped) if right else math.sumprod(mapped, peer)
    return {"trace": trace, "outcome": str(result)}


def observe(row):
    if row.get("scenario") == "slot-snapshot":
        return observe_slot(row)
    if row.get("scenario") == "integer-admission":
        p, q = zip(*row["pairs"], (1e16, 1.), (1., 1.), (-1e16, 1.))
        return {"outcome": math.sumprod(p, q).hex()}
    trace = []
    errors = {s: RuntimeError(s) for s in ("LeftIteratorError", "RightIteratorError",
         "LeftPullError", "RightPullError", "MultiplyError", "AdditionError")}

    class Term:
        def __radd__(self, total):
            trace.append("add")
            raise errors["AdditionError"]

    class LeftOperand:
        def __init__(self, tag):
            self.tag = tag

        def __mul__(self, rhs):
            trace.append("mul")
            if self.tag == "multiply-error":
                raise errors["MultiplyError"]
            return Term()

    class Iterator:
        def __init__(self, side, label):
            self.side, self.label = side, label
            self.terms = iter(row[side])

        def __next__(self):
            trace.append("next:" + self.side)
            term = next(self.terms)
            if term == "pull-error":
                raise errors[self.label + "PullError"]
            if term == "small":
                return -2 if self.side == "p" else 3
            if term == "wide":
                return 2**147 if self.side == "p" else 2**173
            return LeftOperand(term)

    class Input:
        def __init__(self, side, label):
            self.side, self.label = side, label

        def __iter__(self):
            trace.append("iter:" + self.side)
            behavior = row[self.side + "_entry"]
            if behavior == "raises":
                raise errors[self.label + "IteratorError"]
            return 0 if behavior == "invalid" else Iterator(self.side, self.label)

        def __len__(self):
            trace.append("unexpected-length:" + self.side)
            return len(row[self.side])

    try:
        result = math.sumprod(Input("p", "Left"), Input("q", "Right"))
    except Exception as exc:
        outcome = next((name for name, e in errors.items() if exc is e), None)
        if outcome is None:
            outcome = "UnequalLengths" if type(exc) is ValueError and str(exc)=="Inputs are not the same length" else type(exc).__name__
    else:
        outcome = str(result)
    return {"trace": trace, "outcome": outcome}

def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_math_sumprod.py /path/to/python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    admission = ("ok", "raises", "invalid")
    rows = [dict(minor=sys.version_info.minor, p_entry=pe, q_entry=qe, p=list(p), q=list(q))
            for pe, qe, p, q in product(admission, admission, LEFT, RIGHT)]
    slots = [dict(minor=sys.version_info.minor, scenario="slot-snapshot", mode=mode, map_side=side)
             for mode, side in product(("native", "python", "during-acquisition"), ("left", "right"))]
    rows.extend(slots)
    abi_rows = []
    if sizeof(c_long) == 8:
        lo, hi = -(2**63), 2**63 - 1
        digit = 2**sys.int_info.bits_per_digit
        prefixes = [[], [(digit, 1), (-digit, 1)], [(hi, 1), (-hi, 1)],
                    [(lo, 1), (hi, 1), (1, 1)], [(hi+1, 0)], [(lo-1, 0)],
                    [(-lo//2, 2), (lo, 1)], [(lo, -1), (lo, 1)],
                    [(hi, 1), (1, 1), (lo, 1)],
                    [(lo, 1), (-1, 1), (hi, 1), (2, 1)]]
        abi_rows = [dict(minor=sys.version_info.minor, scenario="integer-admission",
                         long_bits=64, pairs=pairs) for pairs in prefixes]
        rows.extend(abi_rows)
    expected = list(map(observe, rows))
    with tempfile.TemporaryDirectory(prefix="molt-sumprod-") as root:
        request = Path(root) / "request.json"
        def replay(data):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": data}), encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=15)
        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        invalid = [{**rows[0], key: value} for key, value in
                   (("minor", 16), ("p_entry", "sometimes"), ("q", ["multiply-error"]),
                    ("p", ["unrecognized"]), ("p", ["small"]*13))]
        invalid += [{**slots[0], key: value} for key, value in
                    (("minor", 16), ("scenario", True), ("mode", "invalid"), ("map_side", "top"))]
        if abi_rows:
            invalid += [{**abi_rows[0], key: value} for key, value in
                        (("long_bits", 32), ("pairs", [[1, 1]]),
                         ("pairs", [[0, 0]] * 13), ("pairs", [["0", 0]]))]
        for case in invalid:
            bad = replay([case])
            require_equal(checker, OP, case, 2, bad.returncode, kind="protocol_error")
            require_equal(checker, OP, case, "", bad.stdout, kind="protocol_output")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, actual, [script,
        script.with_name("conformance_evidence.py"), spec / "Main.lean",
        spec / "SumProdLifecycle.lean", spec / "SumLifecycle.lean"])
    print(f"{len(rows)} sumprod lifecycle cases matched CPython {sys.version.split()[0]}; {len(invalid)} controls rejected")

if __name__ == "__main__":
    main()
