"""Bounded groupby/cursor witnesses independent of the Molt implementation."""
from itertools import groupby, product
import json
import sys
import subprocess
import tempfile
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "itertools.groupby_custody"


def observe(values, requests, shared_keys, boolean_mode):
    events = []
    ended = object()

    class Truth:
        def __init__(self, decision):
            self.decision = decision

        def __bool__(self):
            events.append(("truth", self.decision))
            if boolean_mode == "fail":
                raise ValueError("truth")
            return self.decision

    class Key:
        def __init__(self, i, label):
            self.i = i
            self.label = label

        def __eq__(self, other):
            events.append(("eq", self.i, other.i))
            same = self.label == other.label and self.i <= other.i
            return same if boolean_mode == "bool" else Truth(same)

    class Source:
        def __init__(self):
            self.input = iter(enumerate(values))

        def __iter__(self):
            return self

        def __next__(self):
            i, token = next(self.input, (-1, "stop"))
            events.append(("pull", i, token))
            if token == "stop":
                raise StopIteration("discarded by PyIter_Next")
            if token == "source_error":
                raise ValueError("source")
            return i, token

    key_cache = {}

    def key(item):
        i, token = item
        events.append(("key", i, token))
        if token == "key_error":
            raise ValueError("key")
        if shared_keys:
            if token not in key_cache:
                key_cache[token] = Key(i, token)
            return key_cache[token]
        return Key(i, token)

    outer = groupby(Source(), key)
    handles = []
    for request in requests:
        events.append(("ask", request))
        try:
            if request == "outer":
                answer = next(outer, ended)
                if answer is not ended:
                    k, grouper = answer
                    handles.append(grouper)
                    events.append(("group", k.label, len(handles) - 1))
            else:
                handle = handles[request] if request < len(handles) else None
                answer = "missing" if handle is None else next(handle, ended)
                if answer is not ended:
                    events.append(("value", answer))
            if answer is ended:
                events.append(("end",))
        except ValueError as err:
            events.append(("error", str(err)))
    return events


def tables():
    requests = [
        ("outer", 0, 0, 0, 0, "outer", 0, 1, "outer", "outer", 2),
        ("outer", "outer", 0, 1, 1, "outer", 1, 2, "outer", "outer", 3),
        ("outer", 0, "outer", 0, "outer", 1, "outer", 2, 2, 2, "outer"),
    ]
    values = product((0, 1, "stop", "source_error", "key_error"), repeat=3)
    for schedule in values:
        for r, s, b in product(requests, (False, True), ("bool", "truth", "fail")):
            yield (schedule, r, s, b)


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_itertools_groupby_custody.py python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/stdlib/itertools_groupby_custody.py"
    subprocess.run([sys.executable, fixture], check=True, capture_output=True, timeout=15)
    rows = list(tables())
    expected = json.loads(json.dumps([observe(*row) for row in rows]))
    with tempfile.TemporaryDirectory(prefix="molt-groupby-custody-") as directory:
        path = Path(directory) / "request.json"

        def replay(cases):
            path.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, path], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in ({}, [[], [], True, "bool"], [[0, 0, 2], [], True, "bool"],
                    [[0, 0, 1], [4], False, "bool"], [[0, 0, 1], ["outer"], False, "other"]):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    formal = script.parents[1]
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, fixture, script.with_name("conformance_evidence.py"),
        formal / "lean/MoltPython/Spec/Main.lean", formal / "lean/MoltPython/Spec/GroupBy.lean",
    ])
    print(f"{len(rows)} groupby traces matched CPython {sys.version.split()[0]}; five wire controls rejected")


if __name__ == "__main__":
    main()
