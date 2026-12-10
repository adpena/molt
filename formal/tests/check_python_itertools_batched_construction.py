"""Validate the batched constructor callback and error order against CPython."""
import json
import runpy
import subprocess
import sys
import tempfile
from itertools import product
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "itertools.batched_construction"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_itertools_batched_construction.py python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    formal = script.parents[1]
    fixture = script.parents[2] / "tests/differential/stdlib/itertools_batched_constructor_order.py"
    run = runpy.run_path(str(fixture))["run"]
    modern = sys.version_info[:2] >= (3, 13)
    widths = {"valid": 2, "zero": 0, "negative": -1, "overflow": 1 << 80, "failure": None}
    strict_modes = {"omitted": None, "true": True, "false": False, "failure": None}
    rows = [[modern, w, t, ok] for w, t, ok in product(widths, strict_modes, (False, True))]
    expected = [
        list(run(widths[w], strict_modes[t], ok, t != "omitted"))
        for _, w, t, ok in rows
    ]
    with tempfile.TemporaryDirectory(prefix="molt-batched-construction-") as directory:
        path = Path(directory) / "request.json"

        def replay(inputs):
            request = {"version": 1, "operation": OP, "inputs": inputs}
            path.write_text(json.dumps(request), encoding="utf-8")
            return subprocess.run([checker, path], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in ({}, [modern, "valid", "omitted"], [modern, "huge", "true", True],
                    [modern, "zero", "unknown", True], [modern, "zero", "true", 1]):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/Batched.lean",
    ])
    print(f"{len(rows)} batched constructor traces matched CPython {sys.version.split()[0]}; five wire controls rejected")


if __name__ == "__main__":
    main()
