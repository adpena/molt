"""Validate sequential takewhile and dropwhile against real CPython."""
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "itertools.predicate_iterator"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_itertools_predicate_iterator.py /path/to/python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/stdlib/itertools_predicate_iterator_trace.py"
    spec = importlib.util.spec_from_file_location("predicate_iterator_reference", fixture)
    reference = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(reference)
    rows = [[mode, list(source), list(predicate)] for mode, source, predicate in reference.cases()]
    # Wire arrays compare to JSON-decoded output, not Python tuples.
    expected = json.loads(json.dumps([reference.observe(*row) for row in rows]))
    with tempfile.TemporaryDirectory(prefix="molt-predicate-iterator-") as directory:
        source = Path(directory) / "request.json"

        def replay(cases):
            source.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, source], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in ({}, [], ["filter", rows[0][1], rows[0][2]],
                    ["takewhile", ["end", "end"], rows[0][2]],
                    ["dropwhile", rows[0][1], ["keep", "keep", False]]):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    formal = script.parents[1]
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/PredicateIterator.lean",
    ])
    print(f"{len(rows)} predicate iterator traces matched CPython {sys.version.split()[0]}; five wire controls rejected")


if __name__ == "__main__":
    main()
