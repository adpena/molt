"""Differential observer for binary percent coercion and buffer custody."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from bytes_percent_reference import cases, observe
from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_bytes_percent.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "expression.bytes_percent_payload"
    rows = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-bytes-percent-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = [observe(*row) for row in rows]
        compare_rows(checker, op, rows, expected, reply)
        for i, wrong in enumerate(("tuple", "text", "r", "3")):
            invalid = list(rows[0])
            invalid[i] = wrong
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    model = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, script.with_name("bytes_percent_reference.py"),
        script.with_name("conformance_evidence.py"), model / "Main.lean",
        model / "BytesPercent.lean",
    ])
    print(f"{len(rows)} binary percent traces matched CPython {sys.version.split()[0]}; "
          "4 invalid requests rejected")


if __name__ == "__main__":
    main()
