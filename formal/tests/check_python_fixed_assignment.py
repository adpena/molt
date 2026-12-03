"""Observe the two-target fixed iterator path before any target store."""

import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "syntax.fixed_assignment"


def observe(row):
    events = []
    published = []
    marker = LookupError("assignment callback")
    length, phase = row["length"], row["phase"]

    class Source:
        def __iter__(self):
            events.append("iter")
            if phase == "iter":
                raise marker
            return Cursor()

    class Cursor:
        index = 0

        def __iter__(self):
            raise AssertionError("fixed unpack should not reacquire this cursor")

        def __next__(self):
            index = self.index
            self.index += 1
            events.append(["next", index])
            if phase == "next" and index == 1:
                raise marker
            if index >= length:
                raise StopIteration
            return index + 1

    class Target:
        def __setattr__(self, name, value):
            events.append(["store", name, value])
            if name == phase:
                raise marker
            published.append([name, value])

    target = Target()
    try:
        target.x, target.y = Source()
    except LookupError as error:
        outcome = ["raised", error is marker]
    except ValueError as error:
        outcome = ["arity", str(error).startswith("too many")]
    else:
        outcome = ["returned"]
    return [events, published, outcome]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_fixed_assignment.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    rows = [dict(length=n, phase=phase) for n, phase in itertools.product(
        range(5), ("none", "iter", "next", "x", "y"),
    )]
    with tempfile.TemporaryDirectory(prefix="molt-fixed-assign-") as d:
        path = Path(d) / "request.json"

        def run(inputs):
            path.write_text(json.dumps({"version": 1, "operation": OP, "inputs": inputs}))
            return subprocess.run([checker, path], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(rows), len(rows))
        expected = [observe(row) for row in rows]
        compare_rows(checker, OP, rows, expected, reply)
        for bad in ({"length": -1}, {"length": 5}, {"phase": "z"}):
            invalid = dict(rows[0], **bad)
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    specs = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, reply, [
        script, script.with_name("conformance_evidence.py"),
        specs / "Main.lean", specs / "ControlProtocol.lean",
    ])
    print(f"{len(rows)} fixed assignment traces matched CPython {sys.version.split()[0]}; "
          "3 malformed inputs rejected")


if __name__ == "__main__":
    main()
