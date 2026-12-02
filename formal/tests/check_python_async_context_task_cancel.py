"""Actual CPython Task.cancel at gated async context boundaries."""
import asyncio
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from async_context_task_cancel_reference import observe
from conformance_evidence import compare_rows, read_reply, require_equal

OP = "context.async_task_cancel"
STAGES = ("none", "enter", "body", "exit")
ACTIONS = ("propagate", "suppress", "truth-raise", "exit-raise")


async def oracle(rows):
    return [await observe(x["cancel_at"], x["body_fault"], x["exit_action"]) for x in rows]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_async_context_task_cancel.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    rows = [dict(cancel_at=at, body_fault=body, exit_action=action) for at, body, action
            in itertools.product(STAGES, (False, True), ACTIONS)]
    with tempfile.TemporaryDirectory(prefix="molt-async-task-cancel-") as temp:
        request = Path(temp) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(rows), len(rows))
        compare_rows(checker, OP, rows, asyncio.run(oracle(rows)), actual)
        for key, value in (("cancel_at", "unknown"), ("body_fault", "true"), ("exit_action", "unknown")):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    print(f"{len(rows)} gated async Task.cancel traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
