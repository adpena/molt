"""Check callback scope in the shared heap merge demand model."""

import json
import subprocess
import sys
import tempfile
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "heapq.merge_callback_admission"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_heapq_merge_callback_admission.py python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/stdlib/heapq_merge_callback_admission.py"
    completed = subprocess.run(
        [sys.executable, fixture], check=True, capture_output=True, text=True, timeout=15
    )
    source = [json.loads(line) for line in completed.stdout.splitlines()]
    rows, expected = map(list, zip(*source, strict=True))
    require_equal(checker, OP, "observation axes", 80, len(rows))
    with tempfile.TemporaryDirectory(prefix="molt-heapq-callback-") as directory:
        request = Path(directory) / "request.json"

        def replay(cases):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in (
            [[[[0], "stop", "unknown", []]], True, False, 1],
            [[[[0], "stop", "normal", [[1, "fail"]]]], True, False, 1],
            [[[[0], "stop", "normal", [[0, "stop"], [0, "fail"]]]], True, False, 1],
            [[[[0], "stop", "normal", [[0, "missing"]]]], True, False, 1],
        ):
            failed = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, failed.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", failed.stdout, kind="protocol_output")
    formal = script.parents[1]
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/HeapMergeDemand.lean",
    ])
    print(f"{len(rows)} heap merge callback traces matched CPython {sys.version.split()[0]}; four wire controls rejected")


if __name__ == "__main__":
    main()
