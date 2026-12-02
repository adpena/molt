"""Check nested iterator identity, ordering and failures against pinned CPython."""

import asyncio
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal

OP = "comprehension.chain"


def observe(case):
    events, values = [], []
    failure = LookupError("iterator acquisition")

    def effect(name):
        events.append(name)
        if case["fail"] == name:
            raise failure

    class Iterator:
        def __init__(self, name, size, replacement=False):
            self.name, self.size, self.replacement = name, size, replacement
            self.pos = 0

        def __iter__(self):
            effect(self.name + ":again")
            if case["replace"]:
                return Iterator(self.name, self.size, replacement=True)
            return self

        def __next__(self):
            suffix = ":replacement:next" if self.replacement else ":next"
            effect(self.name + suffix)
            if self.pos == self.size:
                raise StopIteration
            self.pos += 1
            return self.pos - 1

    class Source:
        def __init__(self, name, size):
            self.name, self.size = name, size

        def __iter__(self):
            effect(self.name + ":first")
            return Iterator(self.name, self.size)

    class AsyncSource:
        pos = 0

        def __aiter__(self):
            effect("outer:aiter")
            return self

        async def __anext__(self):
            effect("outer:anext")
            if self.pos == case["outer_size"]:
                raise StopAsyncIteration
            self.pos += 1
            return self.pos - 1

    def inner(a):
        return Source(f"inner{a}", case["inner_size"])

    async def mixed():
        g = ([a, b] async for a in AsyncSource() for b in inner(a))
        events.append("created")
        async for value in g:
            values.append(value)

    failed = False
    try:
        outer = Source("outer", case["outer_size"])
        if case["mode"] == "list":
            values = [[a, b] for a in outer for b in inner(a)]
        elif case["mode"] == "generator":
            g = ([a, b] for a in outer for b in inner(a))
            events.append("created")
            for value in g:
                values.append(value)
        else:
            asyncio.run(mixed())
    except LookupError as exc:
        if exc is not failure:
            raise
        failed = True
    return {"events": events, "values": values, "same_failure": failed}


def cases():
    minor = sys.version_info.minor
    for mode, outer, inner, replace in itertools.product(
            ("list", "generator", "mixed_async"), range(3), range(3), (False, True)):
        faults = ["none", *(f"inner{i}:first" for i in range(outer))]
        if mode != "mixed_async":
            faults.append("outer:first")
        if minor == 13:
            faults += [f"inner{i}:again" for i in range(outer)]
            if mode != "mixed_async":
                faults.append("outer:again")
        for fail in faults:
            yield dict(minor=minor, mode=mode, outer_size=outer, inner_size=inner,
                       replace=replace, fail=fail)


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_comprehension_chain.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-comprehension-chain-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, [observe(case) for case in inputs], actual)
        for changes in ({"mode": "unmodeled"}, {"outer_size": 3},
                        {"mode": "mixed_async", "fail": "outer:first"},
                        {"minor": 14, "fail": "inner0:again"}):
            invalid = dict(inputs[0], **changes)
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    print(f"{len(inputs)} nested iterator traces matched CPython {sys.version.split()[0]}; "
          "4 invalid requests rejected")


if __name__ == "__main__":
    main()
