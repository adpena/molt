"""Observe exact, possibly huge range hash inputs through CPython iterators."""
import json
from pathlib import Path
import random
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "builtin.range_hash_geometry"


def observe(a, b):
    x, y = range(*a), range(*b)

    def signature(r):
        n = iter(r).__length_hint__()
        first = r[0] if n else None
        step = r[1] - first if n > 1 else None
        value = (n, first, step)
        assert hash(r) == hash(value), (r, value)
        return list(value)

    equal = x == y
    assert (x != y) is not equal
    assert (y in {x}) is equal and (y in {x: 0}) is equal
    return [signature(x), signature(y), equal]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_range_hash_geometry.py /path/to/python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    rng = random.Random(202612100730)
    big = 10**160
    edges = [[0, 0, 1], [20, 0, 2], [-1, 0, 1], [-1, 100, 200], [2, 1, -1],
             [2, -1, -7], [-big, big, 2], [-big, big-1, 2], [big, -big, -2],
             [big, -big+1, -2], [-(1<<63), (1<<63)-1, 1]]
    pairs = [(x, y) for x in edges for y in edges]
    for i in range(4096):
        first = rng.getrandbits(rng.randrange(0, 230)) * (-1 if i % 2 else 1)
        step = rng.randrange(2, 64) * (-1 if i % 3 else 1)
        count = 10**rng.randrange(1, 60) + i if i % 7 == 0 else rng.randrange(0, 120)
        stop = first + step * count
        near_equal = stop - (step - 1 if step > 0 else step + 1)
        b = [first, near_equal, step] if i % 2 else [first+1, stop, step]
        pairs.append(([first, stop, step], b))
    rows = [dict(left=a, right=b) for a, b in pairs]
    expected = [observe(a, b) for a, b in pairs]
    with tempfile.TemporaryDirectory(prefix="molt-range-hash-") as directory:
        source = Path(directory) / "request.json"

        def replay(cases):
            source.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}), encoding="utf-8")
            return subprocess.run([checker, source], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(rows), len(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for bad in ({}, dict(left=[0, 1, 0], right=[0, 1, 1]),
                    dict(left=[0, 1, 1], right=[0, 1]), dict(left=[0, "2", 1], right=[0, 1, 1])):
            result = replay([rows[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    formal = script.parents[1]
    fixture = script.parents[2] / "tests/differential/basic/range_hash_equivalence.py"
    record_reference_pass(checker, OP, rows, expected, actual, [script, fixture,
        script.with_name("conformance_evidence.py"), formal / "lean/MoltPython/Spec/Main.lean",
        formal / "lean/MoltPython/Spec/RangeProtocol.lean"])
    print(f"{len(rows)} range hash geometry observations matched CPython {sys.version.split()[0]}; four wire controls rejected")


if __name__ == "__main__":
    main()
