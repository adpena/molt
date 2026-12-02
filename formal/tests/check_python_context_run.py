"""Observe nested Context.run on actual CPython, not a mocked Python runtime."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal
from context_run_reference import cases, observe


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_context_run.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "state.context_run"
    rows = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-context-run-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, [observe(row) for row in rows], reply)
        for key, value in (("outer", 3), ("inner", -1), ("ambient", None)):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    print(f"{len(rows)} nested Context.run traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
