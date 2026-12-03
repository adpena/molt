"""Compare context token binding and ownership against real CPython Contexts."""

import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal
from context_token_reference import cases, observer_cases, probe


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_context_token.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    operation = "state.context_token"
    rows = list(itertools.chain(cases(), observer_cases()))
    with tempfile.TemporaryDirectory(prefix="molt-context-token-") as temp:
        request = Path(temp) / "request.json"

        def run(data):
            request.write_text(
                json.dumps({"version": 1, "operation": operation, "inputs": data}),
                encoding="utf-8",
            )
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, operation, run(rows), len(rows))
        expected = list(map(probe, rows))
        compare_rows(checker, operation, rows, expected, actual)
        for invalid in (
            [["reset", 0, 0, 0]], [["set", 2, 0, 1]],
            [["set", 0, 0, True]], [["inspect", 0, 0, 0]],
            [["copy", 0, 0, 2], ["copy", 1, 0, 2]],
            [["watch-items", 0, 0, 1]], [["drain", 0, 0, 0]],
        ):
            require_equal(
                checker, operation, invalid, 2, run([invalid]).returncode,
                kind="protocol_error",
            )
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, operation, rows, expected, actual, [
        script, script.with_name("conformance_evidence.py"),
        script.with_name("context_token_reference.py"),
        spec / "Main.lean", spec / "ContextToken.lean",
    ])
    print(f"{len(rows)} context token traces matched CPython {sys.version.split()[0]}; "
          "7 invalid requests rejected")


if __name__ == "__main__":
    main()
