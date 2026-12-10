"""Check tee's shared buffer frontier, failures and reentrant source behavior."""
import json
import runpy
import subprocess
import sys
import tempfile
from itertools import product
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "itertools.tee_frontier"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_itertools_tee_frontier.py python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    formal = script.parents[1]
    fixture = script.parents[2] / "tests/differential/stdlib/itertools_tee_shared_frontier.py"
    observe = runpy.run_path(str(fixture))["observe"]
    rows = [list(r) for r in product(range(1, 177), (False, True))]
    expected = json.loads(json.dumps([observe(*row) for row in rows]))
    with tempfile.TemporaryDirectory(prefix="molt-tee-frontier-") as temp:
        path = Path(temp) / "request.json"

        def replay(inputs):
            path.write_text(json.dumps({"version": 1, "operation": OP, "inputs": inputs}), encoding="utf-8")
            return subprocess.run([checker, path], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in ({}, [4], [0, False], [177, True], [1, "true"]):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/TeeFrontier.lean",
    ])
    print(f"{len(rows)} tee source-frontier traces matched CPython {sys.version.split()[0]}; five wire controls rejected")


if __name__ == "__main__":
    main()
