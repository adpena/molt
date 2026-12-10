"""Replay exact pairwise GC-edge observations against the bounded Lean oracle."""

import json
import subprocess
import sys
import tempfile
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "itertools.pairwise_cache_gc"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_itertools_pairwise_gc.py python_spec")
    if hasattr(sys, "_is_gil_enabled") and not sys._is_gil_enabled():
        raise SystemExit("pairwise GC witness requires GIL CPython")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/stdlib/itertools_pairwise_cache_gc.py"
    run = subprocess.run([sys.executable, fixture], check=True, capture_output=True, text=True, timeout=15)
    observed = [json.loads(line) for line in run.stdout.splitlines()]
    modern = sys.version_info[:2] >= (3, 13)
    axes = [[False, False], [False, True], [True, False], [True, True]]
    require_equal(checker, OP, "observation axes", axes, [row[:2] for row in observed])
    rows = [[modern, *axis] for axis in axes]
    expected = [row[2] for row in observed]
    with tempfile.TemporaryDirectory(prefix="molt-pairwise-cache-gc-") as directory:
        path = Path(directory) / "request.json"

        def replay(cases):
            path.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, path], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in ([modern, False], [modern, False, False, False], [modern, True, 0], ["modern", False, True]):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
        wrong_version = [not modern, True, False]
        counterexample = read_reply(checker, OP, replay([wrong_version]), 1)
        require_equal(checker, OP, wrong_version, True, counterexample[0] != expected[2], kind="wrong_version_detected")
    formal = script.parents[1]
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/Pairwise.lean",
    ])
    print(f"{len(rows)} pairwise GC-edge traces matched CPython {sys.version.split()[0]}; four wire controls rejected")


if __name__ == "__main__":
    main()
