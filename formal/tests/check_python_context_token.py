"""Compare context token binding and ownership against real CPython Contexts."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal
from context_token_reference import cases, probe


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_context_token.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    operation = "state.context_token"
    rows = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-context-token-") as temp:
        request = Path(temp) / "request.json"

        def run(data):
            request.write_text(
                json.dumps({"version": 1, "operation": operation, "inputs": data}),
                encoding="utf-8",
            )
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, operation, run(rows), len(rows))
        compare_rows(checker, operation, rows, list(map(probe, rows)), actual)
        for invalid in (
            [["reset", 0, 0, 0]], [["set", 2, 0, 1]],
            [["set", 0, 0, True]], [["inspect", 0, 0, 0]],
            [["copy", 0, 0, 2], ["copy", 1, 0, 2]],
        ):
            require_equal(
                checker, operation, invalid, 2, run([invalid]).returncode,
                kind="protocol_error",
            )
    print(f"{len(rows)} context token traces matched CPython {sys.version.split()[0]}; "
          "5 invalid requests rejected")


if __name__ == "__main__":
    main()
