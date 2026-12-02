"""Compare parallel map consumption against CPython."""
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_parallel_map.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "builtin.parallel_map"
    script = Path(__file__).resolve()
    fixture = script.with_name("parallel_map_reference.py")
    witness = runpy.run_path(str(fixture))
    rows = witness["rows"]()
    observe = witness["observe"]
    with tempfile.TemporaryDirectory(prefix="molt-parallel-map-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = json.loads(json.dumps([observe(**row) for row in rows]))
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("keyword", 0), ("lengths", [1, 2]), ("minor", 11)):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, fixture,
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "ExpressionProtocol.lean",
    ])
    print(f"{len(rows)} parallel map consumption traces matched "
          f"CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
