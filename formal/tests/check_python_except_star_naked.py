"""Real CPython oracle for except-star against an unwrapped exception."""

import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal

OP = "exception.group_naked"


def observe(kind, matches, action):
    leaf = (ValueError if kind == "ordinary" else KeyboardInterrupt)("leaf")
    replacement = RuntimeError("new")
    selector = type(leaf) if matches == "hit" else (TypeError if matches == "miss" else BaseExceptionGroup)
    incoming = None

    def shape(exc):
        if isinstance(exc, BaseExceptionGroup):
            return [type(exc).__name__, exc.message, [shape(e) for e in exc.exceptions], exc is incoming]
        return [type(exc).__name__, str(exc), exc is leaf, exc is replacement,
                ("original" if exc.__context__ is leaf else "handler" if incoming is not None and exc.__context__ is incoming else None)]

    result = None
    try:
        try:
            raise leaf
        except* selector as group:
            incoming = group
            if action == "bare":
                raise
            if action == "explicit":
                raise group
            if action == "new":
                raise replacement
    except BaseException as exc:
        result = shape(exc)
    return [None if incoming is None else shape(incoming), result]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_except_star_naked.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = [dict(kind=k, selector=s, action=a) for k, s, a in itertools.product(
        ("ordinary", "base"), ("hit", "miss", "reject"), ("handle", "bare", "explicit", "new"))]
    with tempfile.TemporaryDirectory(prefix="molt-except-star-naked-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        expected = [observe(row["kind"], row["selector"], row["action"]) for row in inputs]
        compare_rows(checker, OP, inputs, expected, actual)
        for changes in ({"kind": "other"}, {"selector": "other"}, {"action": "other"}):
            invalid = dict(inputs[0], **changes)
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    print(f"{len(inputs)} naked except-star traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
