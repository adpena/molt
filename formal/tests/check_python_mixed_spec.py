#!/usr/bin/env python3
"""Exercise competing failures in actual mixed star calls on CPython."""
from itertools import product
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply


def observe(prefixed, pos_fails, kw_fails):
    events = []
    star_failure = RuntimeError("star fault")
    keyword_failure = AttributeError("keyword fault")

    class Star:
        def __init__(self):
            self.done = False

        def __iter__(self):
            events.append("star.iter")
            if pos_fails:
                raise star_failure
            return self

        def __next__(self):
            events.append("star.next")
            if self.done:
                raise StopIteration
            self.done = True
            return 11

    class Mapping:
        @property
        def keys(self):
            events.append("keyword.keys")
            return self.enumerate

        def enumerate(self):
            events.append("keyword.enumerate")
            return ("x",)

        def __getitem__(self, name):
            events.append("keyword.item")
            if kw_fails:
                raise keyword_failure
            return 22

    def source():
        events.append("star.expression")
        return Star()

    def mapping():
        events.append("keyword.expression")
        return Mapping()

    def callee(*args, **kwargs):
        events.append("target")
        return [list(args), [list(item) for item in kwargs.items()]]

    try:
        if prefixed:
            result = callee(99, *source(), **mapping())
        else:
            result = callee(*source(), **mapping())
    except Exception as e:
        outcome = {"raise": type(e).__name__, "star": e is star_failure,
                   "keyword": e is keyword_failure}
    else:
        outcome = {"return": result}
    return {"events": events, "outcome": outcome}



def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_mixed_spec.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    operation = "call.expand_mixed"
    choices = list(product((False, True), repeat=3))
    inputs = [{"minor": sys.version_info.minor, "prefixed": prefixed,
               "pos_fails": pos, "kw_fails": kw} for prefixed, pos, kw in choices]
    with tempfile.TemporaryDirectory(prefix="molt-mixed-spec-") as tmp:
        request = Path(tmp) / "request.json"
        request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": inputs}),
                           encoding="utf-8")
        result = subprocess.run([executable, request], capture_output=True, text=True, timeout=20)
        actual = read_reply(executable, operation, result, len(inputs))
        compare_rows(executable, operation, inputs, [observe(*choice) for choice in choices], actual)
    print(f"{len(inputs)} mixed expansion traces matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
