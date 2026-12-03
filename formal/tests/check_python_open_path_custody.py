"""Compare Python path construction, opener and publication ordering with Lean."""

import io
import itertools
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_open_path_custody.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/stdlib/pathlib_joinpath_fspath.py"
    runpy.run_path(str(fixture), init_globals={"print": lambda *_: None})
    operation = "stdlib.open_path_custody"
    inputs, expected = [], []
    for constructor, flavor, path, closefd, opener in itertools.product(
        ("open", "FileIO"), ("str", "bytes"), ("direct", "wrapped", "path-raises"),
        (True, False), ("none", "raises", "wrong-type"),
    ):
        events = []
        path_error = RuntimeError("path")
        opener_error = RuntimeError("opener")
        resolved = os.devnull if flavor == "str" else os.fsencode(os.devnull)

        class PathOperand:
            def __fspath__(self):
                events.append("callback")
                if path == "path-raises":
                    raise path_error
                return resolved

        supplied = resolved if path == "direct" else PathOperand()

        def origin(x):
            if x is supplied:
                return "direct" if path == "direct" else "supplied"
            return "resolved" if x is resolved else "other"

        class Invalid:
            def __del__(self):
                events.append("retired")

        def callback(arg, flags):
            assert isinstance(flags, int)
            events.append("opener:" + origin(arg))
            if opener == "raises":
                raise opener_error
            return Invalid()

        api = open if constructor == "open" else io.FileIO
        kwargs = dict(closefd=closefd, opener=None if opener == "none" else callback)
        if constructor == "open":
            kwargs["buffering"] = 0
        try:
            with api(supplied, "rb", **kwargs) as stream:
                outcome = ["name", origin(stream.name)]
        except Exception as exc:
            if exc is path_error:
                detail = "path"
            elif exc is opener_error:
                detail = "opener"
            else:
                detail = str(exc)
            outcome = ["raise", type(exc).__name__, detail]
        inputs.append(dict(minor=sys.version_info.minor, constructor=constructor, value=flavor,
                           path=path, closefd=closefd, opener=opener))
        expected.append([events, outcome])

    with tempfile.TemporaryDirectory(prefix="molt-open-path-") as directory:
        request = Path(directory) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([executable, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(executable, operation, run(inputs), len(inputs))
        compare_rows(executable, operation, inputs, expected, reply)
        for field in ("minor", "constructor", "opener", "closefd"):
            row = dict(inputs[0], **{field: "invalid"})
            require_equal(executable, operation, row, 2, run([row]).returncode, kind="protocol_error")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(executable, operation, inputs, expected, reply, [
        script, fixture, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "PathProtocol.lean",
    ])
    print(f"{len(inputs)} open/FileIO custody traces matched CPython {sys.version.split()[0]}; "
          "4 invalid requests rejected")


if __name__ == "__main__":
    main()
