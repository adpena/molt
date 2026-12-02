"""Compare versioned bisection admission and callback order with actual CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from bisect_protocol_reference import cases, observe
from conformance_evidence import compare_rows, read_reply, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_bisect_protocol.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "stdlib.bisect_protocol"
    rows = list(cases(sys.version_info.minor))
    with tempfile.TemporaryDirectory(prefix="molt-bisect-protocol-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, [observe(row) for row in rows], reply)
        for key, value in (("operation", "invalid"), ("minor", 16), ("hi", True)):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    print(f"{len(rows)} bisect protocol traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
