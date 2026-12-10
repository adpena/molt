"""Validate bounded filterfalse and starmap proxies against real CPython."""
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "itertools.source_proxy"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_itertools_source_proxy.py /path/to/python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/stdlib/itertools_source_proxy_trace.py"
    spec = importlib.util.spec_from_file_location("predicate_iterator_reference", fixture)
    reference = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(reference)
    rows = [[sys.version_info.minor, mode, list(source), action] for mode, source, action in reference.cases()]
    # Wire arrays compare to JSON-decoded output, not Python tuples.
    expected = json.loads(json.dumps([reference.run(*row[1:]) for row in rows]))
    with tempfile.TemporaryDirectory(prefix="molt-predicate-iterator-") as directory:
        source = Path(directory) / "request.json"

        def replay(cases):
            source.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, source], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in ({}, [], [16, *rows[0][1:]], [rows[0][0], "unknown", rows[0][2], "accept"],
                    [rows[0][0], "bool", rows[0][2], "call_error"]):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    formal = script.parents[1]
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/PredicateIterator.lean",
        formal / "lean/MoltPython/Spec/PositionalExpansion.lean",
    ])
    print(f"{len(rows)} predicate iterator traces matched CPython {sys.version.split()[0]}; five wire controls rejected")


if __name__ == "__main__":
    main()
