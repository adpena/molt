"""Check bounded accumulate observation order using pinned CPython."""
import json
import subprocess
import sys
import tempfile
from itertools import accumulate, product
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "itertools.accumulate_custody"


def observe(mode, seed):
    trace = []
    fault = ArithmeticError("combine failed")

    class Probe:
        def __del__(self):
            trace.append("finalizer")
            trace.append(["nested", next(acc)])

    class Source:
        i = 0

        def __iter__(self):
            return self

        def __next__(self):
            self.i += 1
            trace.append(["pull", self.i])
            if self.i == 1:
                return Probe() if mode == "displaced" else seed
            if self.i == 2:
                return 2 if mode == "displaced" else Probe()
            if self.i < 5:
                return self.i
            raise StopIteration

    def combine(a, b):
        if isinstance(b, Probe):
            trace.append(["combine-probe", a])
            if mode == "error":
                raise fault
            return a + 100
        if isinstance(a, Probe):
            trace.append(["combine-old", b])
            return seed + b
        trace.append(["combine", a, b])
        return a + b

    acc = accumulate(Source(), combine)
    first = next(acc)
    assert (isinstance(first, Probe) if mode == "displaced" else first == seed)
    del first
    try:
        outer = next(acc)
    except ArithmeticError as exc:
        assert exc is fault
        outer = "raised"
    tail = next(acc)
    snapshot = trace[:]
    # Make a captured failing operand collectible while the closure still has acc.
    fault.__traceback__ = None
    return [outer, tail, snapshot]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_itertools_accumulate_custody.py python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    formal = script.parents[1]
    fixture = script.parents[2] / "tests/differential/stdlib/itertools_accumulate_operand_retirement.py"
    subprocess.run([sys.executable, fixture], check=True, capture_output=True, timeout=15)
    rows = [list(r) for r in product(("operand", "displaced", "error"), (-1000, -104, -100, -4, -3, -2, 0, 1, 10, 1000))]
    expected = [observe(*row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-accumulate-custody-") as temp:
        path = Path(temp) / "request.json"

        def replay(inputs):
            path.write_text(json.dumps({"version": 1, "operation": OP, "inputs": inputs}), encoding="utf-8")
            return subprocess.run([checker, path], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in ({}, ["operand"], ["invalid", 0], ["error", 1001], ["displaced", False]):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/AccumulateCustody.lean",
    ])
    print(f"{len(rows)} accumulate custody traces matched CPython {sys.version.split()[0]}; five wire controls rejected")


if __name__ == "__main__":
    main()
