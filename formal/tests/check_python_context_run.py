"""Observe nested Context.run on actual CPython, not a mocked Python runtime."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal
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
        expected = [observe(row) for row in rows]
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("outer", 3), ("inner", -1), ("ambient", None)):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, script.with_name("context_run_reference.py"),
        script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "ContextRun.lean",
    ])
    print(f"{len(rows)} nested Context.run traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
