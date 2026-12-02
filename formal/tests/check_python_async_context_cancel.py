"""Check manual cancellation injection at async context boundaries."""
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from async_context_cancel_reference import observe
from conformance_evidence import compare_rows, read_reply, require_equal

OP = "context.async_cancel"
SITES = ("none", "enter", "body", "exit")
MODES = ("propagate", "suppress", "truth-raise", "exit-raise")


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_async_context_cancel.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    cases = [dict(cancel_at=at, body_fault=fault, exit_action=action) for at, fault, action in
             itertools.product(SITES, (False, True), MODES)]
    with tempfile.TemporaryDirectory(prefix="molt-async-context-cancel-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(cases), len(cases))
        expected = [observe(r["cancel_at"], r["body_fault"], r["exit_action"]) for r in cases]
        compare_rows(checker, OP, cases, expected, actual)
        for key, value in (("cancel_at", "unknown"), ("body_fault", "false"), ("exit_action", "unknown")):
            invalid = dict(cases[0], **{key: value})
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    print(f"{len(cases)} async context cancellation traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
