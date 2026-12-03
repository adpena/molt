"""Use CPython to check zip's reduction tuple and strictness through callbacks."""

from itertools import product
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def observe(row):
    trace = []
    stop = StopIteration("original stop")
    fail = LookupError("state conversion")

    class Flag:
        def __bool__(self):
            trace.append(["truth"])
            if row["setter"] == "error":
                raise fail
            return row["setter"] == "true"

    class Source:
        def __init__(self, index):
            self.index, self.cursor = index, 0

        def __iter__(self):
            return self

        def __next__(self):
            trace.append(["pull", self.index])
            if self.index == row["stopping"]:
                updated = row["reentrant"]
                if updated is not None:
                    stream.__setstate__(updated)
                    trace.append(["setstate", updated])
                raise stop
            if self.cursor == 1:
                raise StopIteration
            self.cursor += 1
            return self.index

    inputs = (Source(0), Source(1))
    stream = zip(*inputs, strict=row["initial"])

    def describe(recipe):
        return [len(recipe), recipe[0] is zip,
                len(recipe[1]) == len(inputs) and
                all(a is b for a, b in zip(recipe[1], inputs, strict=True)),
                len(recipe) == 3 and recipe[2] is True]

    before = stream.__reduce__()
    result = "skipped"
    if row["setter"] != "skip":
        try:
            assert stream.__setstate__(Flag()) is None
            result = "none"
        except LookupError as error:
            result = "same-error" if error is fail else str(error)
    setup, trace[:] = trace[:], []
    poised = stream.__reduce__()
    try:
        value = next(stream, "default") if row["default"] else next(stream)
        outcome = ["return", value]
    except StopIteration as error:
        outcome = ["StopIteration", "same-stop" if error is stop else str(error)]
    except ValueError as error:
        outcome = ["ValueError", str(error)]
    after = stream.__reduce__()
    return [describe(before), setup, result, describe(poised), trace, outcome, describe(after),
            before[1] is poised[1] is after[1], inputs[1 - row["stopping"]].cursor]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_parallel_zip_state.py /path/to/python_spec")
    binary = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    operation = "builtin.parallel_zip_state"
    rows = [
        dict(minor=sys.version_info.minor, initial=initial, setter=setter, reentrant=reentrant,
             stopping=pos, default=default)
        for initial, setter, reentrant, pos, default in product(
            (False, True), ("skip", "false", "true", "error"), (None, False, True),
            (0, 1), (False, True)
        )
    ]
    expected = [observe(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-zip-state-") as tmp:
        request = Path(tmp) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([binary, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(binary, operation, run(rows), len(rows))
        compare_rows(binary, operation, rows, expected, actual)
        for invalid in ({"minor": 16}, {"stopping": 2}, {"setter": "invalid"}, {"reentrant": 1}):
            row = rows[0] | invalid
            require_equal(binary, operation, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(binary, operation, rows, expected, actual, [
        script, script.with_name("conformance_evidence.py"), spec / "Main.lean",
        spec / "ExpressionProtocol.lean",
    ])
    print(f"{len(rows)} zip state observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
