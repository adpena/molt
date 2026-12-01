#!/usr/bin/env python3
"""Compare generic starred-argument callback traces against real CPython calls."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply


def cpython(row):
    script = row["script"]
    events = []
    faults = {s: RuntimeError(s) for s in ("iter", "len", "hint", "next")}

    class Iterator:
        def __init__(self):
            self.index = 0

        def __iter__(self):
            events.append("iterator iter")
            return self

        def __length_hint__(self):
            events.append("iterator hint")
            return 8

        def __next__(self):
            events.append("next")
            if self.index < len(script["values"]):
                value = script["values"][self.index]
                self.index += 1
                return value
            if script["nextFails"]:
                raise faults["next"]
            raise StopIteration

    class Source:
        def __iter__(self):
            events.append("iter")
            if script["iterFails"]:
                raise faults["iter"]
            return Iterator()

    def length(self):
        events.append("len")
        if script["length"] == "raises":
            raise faults["len"]
        if script["length"] == "typeError":
            raise TypeError("ignored length")
        return 0  # A nonbinding estimate must not truncate iteration.

    def hint(self):
        events.append("hint")
        if script["hint"] == "raises":
            raise faults["hint"]
        if script["hint"] == "typeError":
            raise TypeError("ignored hint call")
        return {"valid": 1, "notImplemented": NotImplemented,
                "nonInteger": 1.5, "negative": -1}[script["hint"]]

    if script["length"] != "missing":
        Source.__len__ = length
    if script["hint"] != "missing":
        Source.__length_hint__ = hint

    def target(*args):
        events.append("target")
        return list(args)

    source = Source()
    try:
        if row["prefix"]:
            result = target(99, *source)
        else:
            result = target(*source)
    except Exception as err:
        identity = next((key for key, fault in faults.items() if err is fault), None)
        outcome = {"raise": type(err).__name__, "identity": identity}
    else:
        outcome = {"return": result}
    return {"events": events, "outcome": outcome}


def probes():
    hints = ("missing", "valid", "typeError", "notImplemented", "nonInteger", "negative", "raises")
    for prefix in ([], [99]):
        for length in ("missing", "valid", "typeError", "raises"):
            for hint in hints:
                for iter_fails, next_fails, values in (
                    (False, False, [1, 2]), (False, True, [1]), (True, False, [1]),
                    (False, False, []),
                ):
                    yield {"minor": sys.version_info.minor, "prefix": prefix, "script": {"length": length, "hint": hint,
                           "iterFails": iter_fails, "nextFails": next_fails, "values": values}}


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_positional_spec.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    operation = "call.expand_positionals"
    inputs = list(probes())
    with tempfile.TemporaryDirectory(prefix="molt-star-spec-") as tmp:
        request = Path(tmp) / "request.json"
        request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": inputs}),
                           encoding="utf-8")
        result = subprocess.run([executable, request], capture_output=True, text=True, timeout=20)
        observed = read_reply(executable, operation, result, len(inputs))
        compare_rows(executable, operation, inputs, [cpython(row) for row in inputs], observed)
    print(f"{len(inputs)} positional expansion traces matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
