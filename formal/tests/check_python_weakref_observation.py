"""Compare retained weak reference observations with actual CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal
from weakref_observation_reference import cases, observe


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_weakref_observation.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "stdlib.weakref_observation"
    rows = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-weakref-observation-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, [observe(*row) for row in rows], reply)
        for invalid in (["hash", "same-ref"], ["hash", "unknown", "live", "none"],
                        ["eq", "same-ref", "live", True]):
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    print(f"{len(rows)} weak reference observations matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
