"""Compare the executable tuple failure custody model against CPython."""
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "tuple.failure_custody"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_tuple_failure_custody.py /path/to/python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/tuple_materialization_failure_finalizers.py"
    observe = runpy.run_path(str(fixture))["observe"]
    cases = [dict(minor=sys.version_info.minor, count=count, consumer=consumer)
             for consumer in ("tuple", "dist-left", "dist-right") for count in range(33)]
    expected = [observe(row["count"], row["consumer"]) for row in cases]
    with tempfile.TemporaryDirectory(prefix="molt-tuple-custody-") as directory:
        request = Path(directory) / "request.json"

        def replay(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=15)

        actual = read_reply(checker, OP, replay(cases), len(cases))
        compare_rows(checker, OP, cases, expected, actual)
        for field, value in (("minor", 16), ("count", 33), ("count", -1), ("consumer", "list")):
            bad = {**cases[0], field: value}
            result = replay([cases[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, cases, expected, actual, [script, fixture,
        script.with_name("conformance_evidence.py"), spec / "Main.lean", spec / "TupleFailureCustody.lean"])
    print(f"{len(cases)} tuple custody observations matched CPython {sys.version.split()[0]}; four controls rejected")


if __name__ == "__main__":
    main()
