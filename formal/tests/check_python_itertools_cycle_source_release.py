"""Check bounded cycle source and finalizer reentry against actual GIL CPython."""
from itertools import cycle, product
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "itertools.cycle_source_release"


def observe(schedule, callbacks, steps):
    trace = []
    stop = object()

    class Source:
        def __init__(self):
            self.source = iter(schedule)

        def __iter__(self):
            return self

        def __next__(self):
            token = next(self.source, "stop")
            code = f"v{token}" if isinstance(token, int) else token
            trace.append(["source", code])
            if token == "stop":
                raise StopIteration("discard source payload")
            if token == "error":
                raise ValueError("resume source")
            return token

        def __del__(self):
            trace.append(["release"])
            for _ in range(callbacks):
                value = next(subject, stop)
                trace.append(["inner", "stop" if value is stop else value])

    subject = cycle(Source())
    for _ in range(steps):
        try:
            value = next(subject, stop)
        except ValueError:
            value = "error"
        trace.append(["outer", "stop" if value is stop else value])
    return trace


def main():
    gil_enabled = getattr(sys, "_is_gil_enabled", lambda: True)
    if len(sys.argv) != 2 or sys.implementation.name != "cpython" or not gil_enabled():
        raise SystemExit("usage: GIL CPython check_python_itertools_cycle_source_release.py python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/itertools_cycle_source_finalizer.py"
    subprocess.run([sys.executable, fixture], check=True, capture_output=True, timeout=15)
    rows, expected = [], []
    for size, callbacks in product(range(5), repeat=2):
        for error_at in range(size + 2):
            schedule = [*range(size), "stop"]
            if error_at <= size:
                schedule.insert(error_at, "error")
            steps = size + 5
            rows.append([sys.version_info[:2] >= (3, 14), callbacks, steps, schedule])
            expected.append(observe(schedule, callbacks, steps))
    with tempfile.TemporaryDirectory(prefix="molt-cycle-source-release-") as directory:
        source = Path(directory) / "request.json"

        def replay(cases):
            source.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, source], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in ({}, [False, 5, 5, []], [True, 0, 10, []],
                    [False, 0, 1, ["unknown"]], [True, 0, 1, [5]]):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    formal = script.parents[1]
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/Cycle.lean",
    ])
    print(f"{len(rows)} cycle traces matched CPython {sys.version.split()[0]}; five wire controls rejected")


if __name__ == "__main__":
    main()
