"""CPython reference for acquired-manager-only reverse unwinding."""
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal
from nested_context_reference import observe

OP = "context.manager_stack"
STOPS = ("none", "outer-enter", "outer-bind", "inner-enter", "inner-bind", "body")
MODES = ("suppress", "propagate", "truth-raise", "exit-raise")


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_context_nesting.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    rows = [dict(stop=stop, inner=inner, outer=outer) for stop, inner, outer in
            itertools.product(STOPS, MODES, MODES)]
    with tempfile.TemporaryDirectory(prefix="molt-context-stack-") as temp:
        request = Path(temp) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(rows), len(rows))
        expected = [observe(row["stop"], row["inner"], row["outer"]) for row in rows]
        compare_rows(checker, OP, rows, expected, actual)
        for key in ("stop", "inner", "outer"):
            invalid = dict(rows[0], **{key: "unknown"})
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    print(f"{len(rows)} context-stack traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
