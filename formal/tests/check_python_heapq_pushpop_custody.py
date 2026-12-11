"""Check the bounded heappushpop rich-result and root-custody model."""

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

OP = "heapq.pushpop_custody"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_heapq_pushpop_custody.py python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = (
        script.parents[2] / "tests/differential/stdlib/heapq_pushpop_truth_release.py"
    )
    process = subprocess.run(
        [sys.executable, fixture],
        check=True,
        capture_output=True,
        text=True,
        timeout=15,
    )
    rows, expected = map(
        list,
        zip(*(json.loads(line) for line in process.stdout.splitlines()), strict=True),
    )
    require_equal(checker, OP, "observation axes", 15, len(rows))
    with tempfile.TemporaryDirectory(prefix="molt-heapq-pushpop-") as directory:
        request = Path(directory) / "request.json"

        def replay(cases):
            request.write_text(
                json.dumps({"version": 1, "operation": OP, "inputs": cases})
            )
            return subprocess.run(
                [checker, request], check=False, capture_output=True, text=True, timeout=30
            )

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in (
            ["direct", "true"],
            ["direct", "true", "result_clears"],
            ["proxy", "true", "neither"],
            ["rich", "bad", "neither"],
            ["rich", "true", "bad"],
        ):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    model = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(
        checker,
        OP,
        rows,
        expected,
        actual,
        [
            script,
            fixture,
            script.with_name("conformance_evidence.py"),
            model / "HeapPushPopCustody.lean",
            model / "Main.lean",
        ],
    )
    print(
        f"{len(rows)} heap root retirement traces matched CPython {sys.version.split()[0]}"
    )


if __name__ == "__main__":
    main()
