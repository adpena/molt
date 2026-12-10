"""Versioned CPython batched source-retirement and payload oracle."""
import json
import sys
from itertools import batched, product
from pathlib import Path
import subprocess
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "itertools.batched_custody"


def observe(schedule, width, strict):
    stop = StopIteration("upstream")
    fault = ValueError("upstream")
    trace = []

    class Source:
        def __init__(self):
            self.schedule = iter(enumerate(schedule))

        def __iter__(self):
            return self

        def __next__(self):
            i, action = next(self.schedule, (-1, "stop"))
            trace.append(("pull", i, action))
            if action == "stop":
                raise stop
            if action == "error":
                raise fault
            return i

    options = {} if strict is None else {"strict": strict}
    b = batched(Source(), width, **options)
    for _ in range(6):
        trace.append(("request",))
        try:
            result = next(b)
        except StopIteration as error:
            trace.append(("stop", error.args, error is stop))
        except ValueError as error:
            trace.append(("error", error.args, error is fault))
        else:
            trace.append(("batch", result))
    return trace


def cases(modern):
    for seq in product(("item", "stop", "error"), repeat=4):
        for n in range(1, 5):
            for strict in (None, False, True) if modern else (None,):
                yield seq, n, strict


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_itertools_batched_custody.py python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/stdlib/itertools_batched_custody.py"
    subprocess.run([sys.executable, fixture], check=True, capture_output=True, timeout=15)
    plans = list(cases(sys.version_info[:2] >= (3, 13)))
    rows = [[seq, width, bool(strict)] for seq, width, strict in plans]
    expected = json.loads(json.dumps([observe(*row) for row in plans]))
    with tempfile.TemporaryDirectory(prefix="molt-batched-custody-") as directory:
        path = Path(directory) / "request.json"

        def replay(cases):
            path.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, path], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        seq = ["item", "item", "stop", "error"]
        for bad in ({}, [[], 1, True], [seq, 0, False], [seq, 5, False],
                    [["item", "item", "unknown", "error"], 1, False]):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    formal = script.parents[1]
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/Batched.lean",
    ])
    print(f"{len(rows)} batched traces matched CPython {sys.version.split()[0]}; five wire controls rejected")


if __name__ == "__main__":
    main()
