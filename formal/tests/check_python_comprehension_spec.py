"""Compare bounded materialized comprehension effects with real CPython."""

from __future__ import annotations

import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal


OP = "comprehension.materialized"


def observe(case):
    events = []
    size, shape = case["size"], case["shape"]
    failure = RuntimeError("callback")
    index = 0
    acquisitions = 0

    def effect(phase, value=None):
        events.append(phase if value is None else f"{phase}:{value}")
        if case["fail"] == phase and (value is None or value == case["index"]):
            raise failure
        return value

    class Iterator:
        def __iter__(self):
            nonlocal acquisitions
            acquisitions += 1
            events.append(f"iter:{acquisitions}")
            if case["fail"] == ("iter" if acquisitions == 1 else "iter_again"):
                raise failure
            return self

        def __next__(self):
            nonlocal index
            i = index
            effect("next", i)
            if i == size:
                raise StopIteration
            index += 1
            return i

    def outer(enclosing):
        events.append(f"outer:{enclosing}")
        if case["fail"] == "outer":
            raise failure
        return Iterator()

    def guard(item):
        effect("guard", item)
        return item != 0 or case["accept_zero"]

    def key(item):
        return effect("key", item)

    def value(item):
        return effect("value", item)

    x, saved = case["saved_home"], -1
    try:
        if shape == "list":
            result = [(saved := value(x)) for x in outer(x) if guard(x)]
        elif shape == "set":
            result = sorted({(saved := value(x)) for x in outer(x) if guard(x)})
        else:
            entries = {key(x): (saved := value(x)) for x in outer(x) if guard(x)}
            result = [list(pair) for pair in entries.items()]
    except RuntimeError as exc:
        outcome = {"raise": type(exc).__name__, "same": exc is failure}
    else:
        outcome = {"return": result}
    return {"events": events, "after": x, "walrus": saved, "outcome": outcome}


def cases():
    for shape in ("list", "set", "dict"):
        for size in range(5):
            for accept_zero in (False, True):
                phases = [("none", 0), ("outer", 0), ("iter", 0)]
                if sys.version_info.minor == 13:
                    phases.append(("iter_again", 0))
                phases.extend(("next", i) for i in range(size + 1))
                phases.extend(("guard", i) for i in range(size))
                reached = range(0 if accept_zero else 1, size)
                phases.extend(("value", i) for i in reached)
                if shape == "dict":
                    phases.extend(("key", i) for i in reached)
                for fail, index in phases:
                    yield dict(minor=sys.version_info.minor, shape=shape, size=size, accept_zero=accept_zero,
                               fail=fail, index=index, saved_home=99 if accept_zero else -4)


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_comprehension_spec.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-comprehension-spec-") as tmp:
        request = Path(tmp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, [observe(case) for case in inputs], actual)
        for changes in ({"shape": "generator"}, {"size": 5}, {"fail": "key"},
                        {"fail": "unknown"}, {"index": 1}, {"minor": 11}):
            invalid = dict(inputs[0], **changes)
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    print(f"{len(inputs)} materialized comprehension effect traces matched CPython "
          f"{sys.version.split()[0]}; 6 invalid requests rejected")


if __name__ == "__main__":
    main()
