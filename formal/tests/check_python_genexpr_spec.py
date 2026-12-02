"""Fresh CPython observations of a generator expression's lifecycle."""
from __future__ import annotations

from itertools import product
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal


OP = "comprehension.generator"


def observe(case):
    events = []
    failure = RuntimeError("callback")
    stop = StopIteration("filter callback")
    fail = case["fail"]

    class Iterator:
        index = 0
        acquisitions = 0

        def __iter__(self):
            self.acquisitions += 1
            events.append(f"iter:{self.acquisitions}")
            if fail == ("iter" if self.acquisitions == 1 else "iter_again"):
                raise failure
            return self

        def __next__(self):
            index = self.index
            events.append(f"next:{index}")
            if fail == "next":
                raise failure
            if case["empty"] or index:
                raise StopIteration
            self.index += 1
            return index

    def outer():
        events.append("outer")
        if fail == "outer":
            raise failure
        return Iterator()

    def guard():
        events.append("filter")
        if fail == "stop_filter":
            raise stop
        return case["accept"]

    def value(i):
        events.append("value")
        if fail == "value":
            raise failure
        return i

    def error(exc):
        kind = type(exc).__name__
        if exc is failure:
            return f"same:{kind}"
        if exc.__cause__ is stop:
            return f"cause:{kind}"
        return kind

    try:
        g = (value(i) for i in outer() if guard())
    except RuntimeError as exc:
        return {"events": events, "outcomes": [error(exc)]}
    events.append("created")
    outcomes = ["created"]
    for index in range(3):
        if index == case["close_at"]:
            events.append("close")
            g.close()
        events.append(f"resume:{index}")
        try:
            result = next(g)
        except StopIteration:
            outcomes.append("stop")
        except RuntimeError as exc:
            outcomes.append(error(exc))
        else:
            outcomes.append(f"yield:{result}")
    return {"events": events, "outcomes": outcomes}


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_genexpr_spec.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    minor = sys.version_info.minor
    failures = ["none", "outer", "iter", "next", "stop_filter", "value"]
    if minor == 13:
        failures.append("iter_again")
    inputs = [dict(minor=minor, empty=empty, accept=accept, fail=fail, close_at=close_at)
              for empty, accept, fail, close_at in product((False, True), (False, True),
                                                           failures, range(4))]
    with tempfile.TemporaryDirectory(prefix="molt-genexpr-spec-") as tmp:
        request = Path(tmp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        outputs = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, [observe(case) for case in inputs], outputs)
        for change in ({"minor": 11}, {"close_at": 4}, {"fail": "unknown"}):
            invalid = dict(inputs[0], **change)
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    print(f"{len(inputs)} generator expression lifecycle traces matched CPython "
          f"{sys.version.split()[0]}; 3 invalid requests rejected")


if __name__ == "__main__":
    main()
