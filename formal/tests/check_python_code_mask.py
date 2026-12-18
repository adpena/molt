#!/usr/bin/env python3
"""Replay the exact CPython code-kind warning-as-error publication boundary."""
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from types import FunctionType
import warnings

from conformance_evidence import compare_rows, read_reply, require_equal

FLAGS = [3, 515, 131, 643, 35, 547, 163, 675]
OPERATION = "state.function_code_mask"


def reference(row):
    def empty():
        return None

    base = empty.__code__
    original = base.replace(co_flags=row["old_flags"])
    proposed = base.replace(co_flags=row["new_flags"])
    fn = FunctionType(original, globals())
    with warnings.catch_warnings():
        warnings.simplefilter("error", DeprecationWarning)
        try:
            fn.__code__ = proposed
        except DeprecationWarning:
            assert fn.__code__ is original
            return {"published": False, "raise": "DeprecationWarning"}
    assert fn.__code__ is proposed
    return {"published": True}


def main():
    if (len(sys.argv) != 2 or sys.implementation.name != "cpython"
            or sys.version_info[:2] not in [(3, minor) for minor in (12, 13, 14, 15)]):
        raise SystemExit("usage (CPython 3.12–3.15): check_python_code_mask.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = [
        {"python_minor": sys.version_info.minor, "old_flags": old, "new_flags": new}
        for old, new in itertools.chain(itertools.product(FLAGS, repeat=2), [(3, 0x43)])
    ]
    with tempfile.TemporaryDirectory(prefix="molt-code-mask-") as tmp:
        request = Path(tmp) / "request.json"

        def run(cases):
            request.write_text(json.dumps({"version": 1, "operation": OPERATION, "inputs": cases}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OPERATION, run(inputs), len(inputs))
        compare_rows(checker, OPERATION, inputs, [reference(x) for x in inputs], actual)
        for patch in ({"python_minor": 11}, {"python_minor": 16}, {"old_flags": -1},
                      {"new_flags": 1 << 31}, {"old_flags": "32"}):
            invalid = [dict(inputs[0], **patch)]
            require_equal(checker, OPERATION, invalid, 2, run(invalid).returncode, kind="protocol_error")
    print(f"{len(inputs)} code publication rows matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
