"""Compare the bounded pairwise pull, payload and terminal-state spec to CPython."""
import json
import subprocess
import sys
import tempfile
from itertools import pairwise, product
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "itertools.pairwise_custody"
VOCABULARY = ("none", "one", "two", "stop", "error")


def observe(schedule):
    trace = []
    fault = ValueError("upstream")
    stop = StopIteration("upstream")

    class Source:
        def __init__(self):
            self.events = iter(schedule)

        def __iter__(self):
            return self

        def __next__(self):
            event = next(self.events, "stop")
            trace.append(("pull", event))
            if event == "stop":
                raise stop
            if event == "error":
                raise fault
            return {"none": None, "one": 1, "two": 2}[event]

    subject = pairwise(Source())
    for _ in range(5):
        trace.append(("request",))
        try:
            left, right = next(subject)
        except StopIteration as exc:
            trace.append(("stop", exc.args, exc is stop))
        except ValueError as exc:
            trace.append(("error", exc.args, exc is fault))
        else:
            trace.append(("pair", left, right))
    return trace


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_itertools_pairwise_custody.py python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/stdlib/itertools_pairwise_terminal_source.py"
    subprocess.run([sys.executable, fixture], check=True, capture_output=True, timeout=15)
    rows = [list(row) for width in range(5) for row in product(VOCABULARY, repeat=width)]
    expected = json.loads(json.dumps([observe(row) for row in rows]))
    with tempfile.TemporaryDirectory(prefix="molt-pairwise-") as directory:
        path = Path(directory) / "request.json"

        def replay(cases):
            path.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, path], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in ("one", {}, ["unknown"], ["one"] * 5, [None]):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    formal = script.parents[1]
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/Pairwise.lean",
    ])
    print(f"{len(rows)} pairwise traces matched CPython {sys.version.split()[0]}; five wire controls rejected")


if __name__ == "__main__":
    main()
