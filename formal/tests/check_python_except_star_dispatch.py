"""Check the bounded virtual split protocol against its CPython witness."""
import itertools
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal

OP = "exception.group_split_dispatch"
FIXTURE = "exceptiongroup_except_star_split_override.py"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_except_star_dispatch.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    observe = runpy.run_path(str(Path(__file__).with_name(FIXTURE)))["observe"]
    inputs = [dict(mode=mode, selector=selector) for mode, selector in itertools.product(
        ("normal", "three", "one", "list", "tuple-subclass", "raise"),
        ("ValueError", "TypeError", "Exception", "BaseException"),
    )]
    with tempfile.TemporaryDirectory(prefix="molt-except-star-dispatch-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        expected = [observe(row["mode"], row["selector"]) for row in inputs]
        compare_rows(checker, OP, inputs, expected, actual)
        for changes in ({"mode": "other"}, {"selector": "ExceptionGroup"}, {"selector": "other"}):
            invalid = dict(inputs[0], **changes)
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    print(f"{len(inputs)} virtual split traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
