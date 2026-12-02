"""Check the versioned ContextVar Token context-manager, on actual CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal
from context_token_manager_reference import probe, test_cases


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_context_token_manager.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "state.context_token_manager"
    rows = [row for row in test_cases() if row["minor"] == sys.version_info.minor]
    if not rows:
        raise SystemExit("unmodeled CPython minor")
    with tempfile.TemporaryDirectory(prefix="molt-context-token-manager-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, [probe(row) for row in rows], reply)
        for key, value in (("minor", 16), ("used", "true"), ("foreign", 2)):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    print(f"{len(rows)} context token manager traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
