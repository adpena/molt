"""Exercise repeated advances after partial rows, strict mismatches and errors."""

import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def observe(lengths, fault, when, keyword, callback):
    trace = []
    flag = LookupError("flag")
    input_error = LookupError("input")
    call_error = LookupError("callback")
    call_stop = StopIteration("callback completed")

    class Strict:
        def __bool__(self):
            trace.append(["strict-bool"])
            if keyword == "bool-error":
                raise flag
            return keyword == "true"

    class Input:
        def __init__(self, index, length):
            self.index, self.length, self.cursor = index, length, 0

        def __iter__(self):
            trace.append(["iter", str(self.index)])
            return self

        def __next__(self):
            trace.append(["next", str(self.index), str(self.cursor)])
            if (self.index, self.cursor) == (fault, when):
                raise input_error
            if self.cursor == self.length:
                raise StopIteration
            self.cursor += 1
            return self.cursor

    def func(*items):
        trace.append(["call"])
        if callback == "error":
            raise call_error
        if callback == "stop":
            raise call_stop
        return sum(items)

    def decode(error):
        for original, witness in ((flag, "same-flag"), (input_error, "same-input"),
                                  (call_error, "same-call"), (call_stop, "same-stop")):
            if error is original:
                return ["raise", type(error).__name__, witness]
        return ["raise", type(error).__name__, str(error)]

    inputs = [Input(i, length) for i, length in enumerate(lengths)]
    try:
        mapped = map(func, *inputs, **({} if keyword == "omitted" else {"strict": Strict()}))
    except Exception as e:
        return [trace, [], decode(e)]
    setup, trace[:] = trace[:], []
    attempts = []
    for _ in range(4):
        try:
            outcome = ["return", str(next(mapped))]
        except Exception as e:
            outcome = decode(e)
        attempts.append([trace[:], outcome])
        trace.clear()
    return [setup, attempts, None]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_parallel_map_resume.py /path/to/python_spec")
    binary = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    shapes = (
        ([0, 0, 2], 3, 3, "normal"), ([2, 1, 2], 3, 3, "normal"),
        ([2, 2, 1], 3, 3, "normal"), ([1, 1, 2], 3, 3, "normal"),
        ([2, 2, 2], 3, 3, "normal"), ([1, 2, 2], 1, 1, "normal"),
        ([2, 2, 2], 1, 1, "normal"), ([2, 2, 2], 3, 3, "error"),
        ([2, 2, 2], 3, 3, "stop"), ([0, 2, 2], 2, 0, "normal"),
    )
    rows = [
        dict(lengths=lengths, fault=fault, when=when, callback=callback, keyword=keyword,
             minor=sys.version_info.minor)
        for (lengths, fault, when, callback), keyword in itertools.product(
            shapes, ("omitted", "false", "true", "bool-error")
        )
    ]
    expected = [observe(**{k: v for k, v in row.items() if k != "minor"}) for row in rows]
    name = "builtin.parallel_map_resume"
    with tempfile.TemporaryDirectory(prefix="molt-map-resume-") as tmp:
        request = Path(tmp) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": name, "inputs": data}), encoding="utf-8")
            return subprocess.run([binary, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(binary, name, run(rows), len(rows))
        compare_rows(binary, name, rows, expected, actual)
        for invalid in ({"minor": 16}, {"lengths": [0, 1]}, {"callback": "invalid"}):
            row = rows[0] | invalid
            require_equal(binary, name, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(binary, name, rows, expected, actual, [
        script, script.with_name("conformance_evidence.py"), spec / "Main.lean", spec / "ExpressionProtocol.lean",
    ])
    print(f"{len(rows)} map continuation observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
