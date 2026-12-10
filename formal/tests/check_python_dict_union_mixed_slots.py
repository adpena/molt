"""Check Python/native slot composition for bounded dictionary unions."""

import json
import subprocess
import sys
import tempfile
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "dict.union_mixed_slots"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_dict_union_mixed_slots.py python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/dict_union_mixed_slots.py"
    completed = subprocess.run([sys.executable, fixture], check=True, capture_output=True, text=True, timeout=15)
    observed = [json.loads(line) for line in completed.stdout.splitlines()]
    rows = [row[:2] for row in observed]
    modes = ["decline", "return", "error"]
    shapes = ["exact-derived", "ancestor-inherited", "same", "foreign", "forward-exact"]
    require_equal(checker, OP, "observation axes", [[shape, mode] for shape in shapes for mode in modes], rows)
    expected = [row[2] for row in observed]
    with tempfile.TemporaryDirectory(prefix="molt-dict-union-mixed-slots-") as directory:
        request = Path(directory) / "request.json"

        def replay(cases):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in (["foreign"], ["unsupported", "decline"], ["foreign", "observed-fallthrough"], ["foreign", True]):
            failed = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, failed.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", failed.stdout, kind="protocol_output")
    formal = script.parents[1]
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/DictUpdate.lean",
        formal / "lean/MoltPython/Spec/NumericDispatch.lean",
    ])
    print(f"{len(rows)} mixed dictionary union traces matched CPython {sys.version.split()[0]}; four wire controls rejected")


if __name__ == "__main__":
    main()
