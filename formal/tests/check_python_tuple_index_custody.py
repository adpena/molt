"""Differentially validate the bounded tuple index custody model."""

import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "tuple.index_custody"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_tuple_index_custody.py /path/to/python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/tuple_index_custody.py"
    spec = importlib.util.spec_from_file_location("tuple_index_reference_fixture", fixture)
    reference = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(reference)
    rows = [list(case) for case in reference.cases()]
    expected = [reference.observe(*row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-tuple-index-") as directory:
        source = Path(directory) / "request.json"

        def replay(cases):
            source.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, source], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in ({}, [], [None, 0, "miss", False], [0, 1, "bad comparison", False], [0, None, "miss", 0]):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    formal = script.parents[1]
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/TupleIndex.lean",
    ])
    print(f"{len(rows)} tuple.index traces matched CPython {sys.version.split()[0]}; five wire controls rejected")


if __name__ == "__main__":
    main()
