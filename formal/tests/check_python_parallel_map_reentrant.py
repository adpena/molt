"""Check the map strictness actually observed after an iterator callback."""

from itertools import product
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def observe(row):
    has_setstate = hasattr(map, "__setstate__")
    if not has_setstate:
        return [False, [], None, None]
    trace = []
    stop = StopIteration("original")

    class Input:
        def __init__(self, index):
            self.index = index
            self.cursor = 0

        def __iter__(self):
            return self

        def __next__(self):
            trace.append(["pull", self.index])
            if self.index == row["stopping"]:
                mapped.__setstate__(row["updated"])
                trace.append(["setstate", row["updated"]])
                raise stop
            if self.cursor == 1:
                raise StopIteration
            self.cursor += 1
            return self.index

    inputs = [Input(0), Input(1)]
    mapped = map(tuple, *inputs, strict=row["initial"])
    try:
        value = next(mapped, "default") if row["default"] else next(mapped)
        outcome = ["return", value]
    except StopIteration as e:
        outcome = ["StopIteration", "same-stop" if e is stop else str(e)]
    except ValueError as e:
        outcome = ["ValueError", str(e)]
    return [has_setstate, trace, outcome, inputs[1 - row["stopping"]].cursor]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_parallel_map_reentrant.py /path/to/python_spec")
    binary = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    operation = "builtin.parallel_map_reentrant"
    minor = sys.version_info.minor
    cases = product([False, True], [False, True], [0, 1], [False, True])
    rows = [
        {"minor": minor, "initial": initial, "updated": updated, "stopping": stopping,
         "default": default}
        for initial, updated, stopping, default in cases
    ]
    if minor < 14:
        rows = rows[:1]
    expected = [observe(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-map-reentrant-") as tmp:
        request = Path(tmp) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([binary, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(binary, operation, run(rows), len(rows))
        compare_rows(binary, operation, rows, expected, actual)
        for invalid in ({"minor": 16}, {"stopping": 2}, {"updated": 1}):
            row = rows[0] | invalid
            require_equal(binary, operation, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(binary, operation, rows, expected, actual, [
        script, script.with_name("conformance_evidence.py"), spec / "Main.lean",
        spec / "ExpressionProtocol.lean",
    ])
    print(f"{len(rows)} reentrant map observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
