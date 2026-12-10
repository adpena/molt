"""Check keyed heap selection against pinned CPython callback observations."""

import json
import subprocess
import sys
import tempfile
from pathlib import Path

from conformance_evidence import (
    compare_rows,
    read_reply,
    record_reference_pass,
    require_equal,
)


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_heapq_selection_custody.py python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/stdlib/heapq_selection_custody.py"
    operation = (
        "heapq.selection_unclipped"
        if sys.version_info >= (3, 15)
        else "heapq.selection_clipped"
    )
    assert (3, 12) <= sys.version_info[:2] <= (3, 15)
    run = subprocess.run(
        [sys.executable, fixture],
        check=True,
        capture_output=True,
        text=True,
        timeout=15,
    )
    rows, expected = map(
        list, zip(*(json.loads(line) for line in run.stdout.splitlines()), strict=True)
    )
    require_equal(checker, operation, "observation axes", 160, len(rows))
    with tempfile.TemporaryDirectory(prefix="molt-heap-selection-") as directory:
        request = Path(directory) / "request.json"

        def replay(cases):
            request.write_text(
                json.dumps({"version": 1, "operation": operation, "inputs": cases})
            )
            return subprocess.run(
                [checker, request], capture_output=True, text=True, timeout=30
            )

        actual = read_reply(checker, operation, replay(rows), len(rows))
        compare_rows(checker, operation, rows, expected, actual)
        for bad in (
            ["nsmallest"],
            ["min", "stream", 2, 0, 0, 0],
            ["nlargest", "stream", 2, 4, 0, 0],
            ["nlargest", "sized", 6, 4, 0, 0],
        ):
            result = replay([rows[0], bad])
            require_equal(
                checker, operation, bad, 2, result.returncode, kind="protocol_error"
            )
            require_equal(
                checker, operation, bad, "", result.stdout, kind="protocol_output"
            )
    model = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(
        checker,
        operation,
        rows,
        expected,
        actual,
        [
            script,
            fixture,
            script.with_name("conformance_evidence.py"),
            model / "HeapSelection.lean",
            model / "Main.lean",
        ],
    )
    print(f"{len(rows)} heap selection traces matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
