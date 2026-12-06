"""Observe left copying versus right update admission in binary dict union."""

import ast
from hashlib import sha256
import itertools
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


SHAPES = (
    "exact-dict", "subclass-storage", "subclass-missing", "subclass-error",
    "subclass-iterator", "iterator-missing", "lookup-error", "second-error",
    "second-missing", "keys-yield-fail", "item-error",
)


def observe(side, shape):
    trace = []
    error = RuntimeError("boom")
    missing = AttributeError("missing")

    class Storage(dict):
        @property
        def keys(self):
            second = "lookup0" in trace
            trace.append("lookup1" if second else "lookup0")
            if shape in ("subclass-error", "lookup-error") or (second and shape == "second-error"):
                raise error
            if shape in ("iterator-missing", "subclass-missing") or (second and shape == "second-missing"):
                raise missing if shape != "second-missing" else AttributeError("missing")
            return self.names

        def names(self):
            trace.append("call")

            def generator():
                trace.append("key-x")
                yield "x"
                if shape == "keys-yield-fail":
                    raise error
                trace.append("key-y")
                yield "y"

            return generator()

        def __getitem__(self, key):
            trace.append("get-" + key)
            if shape == "item-error" and key == "y":
                raise error
            return 2

    class Iterating(Storage):
        def __iter__(self):
            trace.append("pair-x")
            yield "x", 2
            trace.append("pair-y")
            yield "y", 3

    stored = {("x", 2): 5}
    if shape == "exact-dict":
        source = stored
    elif shape in ("subclass-storage", "subclass-missing", "subclass-error"):
        source = Storage(stored)
    else:
        source = Iterating(stored)
    plain = {("x", 2): 1, "left": 0, "x": 0}
    new_rows = None
    try:
        result = source | plain if side == "left" else plain | source
    except (RuntimeError, AttributeError) as exc:
        outcome = ["raise", type(exc).__name__, "same" if exc is error or exc is missing else str(exc)]
    else:
        fresh = result is not source and result is not plain
        outcome = ["return", "new-exact-dict" if fresh and type(result) is dict else "other"]
        new_rows = list(result.items())
    return [trace, list(source.items()), list(plain.items()), outcome, new_rows]


def exact_projection(rows, lines):
    """Compare only the named fixture events and error identity, not fixture payloads."""
    contracts = (
        (4, r"True (\[.*\])", ["raise", "AttributeError", "same"]),
        (5, r"True \[.+\] (\[.*?\]) \[.+\]", ["return", "new-exact-dict"]),
        (7, r"\[.+\] (\[.*\])", ["return"]),
        (8, r"True (\[.*\])", ["raise", "RuntimeError", "same"]),
    )
    expected, modeled = [], []
    for row, (line, pattern, outcome) in zip(rows, contracts, strict=True):
        match = re.fullmatch(pattern, lines[line])
        if not match:
            raise RuntimeError("exact union fixture projection framing differs")
        trace = ast.literal_eval(match[1])
        if not isinstance(trace, list) or not all(x in ("keys lookup", "pair iterator") for x in trace):
            raise RuntimeError("unknown union fixture event")
        projection = []
        events = iter(row[0])
        for event in events:
            if event in ("lookup0", "lookup1"):
                projection.append("keys lookup")
            elif event == "pair-x" and next(events, None) == "pair-y":
                projection.append("pair iterator")
            else:
                raise RuntimeError(f"unprojected union event: {event}")
        expected.append([trace, outcome])
        modeled.append([projection, row[3][:len(outcome)]])
    return expected, modeled


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_dict_union.py /path/to/python_spec")
    exe = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    operation = "dict.union_admission"
    cases = list(itertools.product(("left", "right"), SHAPES))
    inputs = [dict(minor=sys.version_info.minor, side=side, source=mode) for side, mode in cases]
    expected = json.loads(json.dumps([observe(side, mode) for side, mode in cases]))
    with tempfile.TemporaryDirectory(prefix="molt-dict-union-") as folder:
        request = Path(folder) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": rows}), encoding="utf-8")
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(exe, operation, run(inputs), len(inputs))
        compare_rows(exe, operation, inputs, expected, actual)
        for invalid in ({"minor": 16}, {"source": "lookup-missing"}, {"side": "invalid"}):
            row = dict(inputs[0], **invalid)
            require_equal(exe, operation, row, 2, run([row]).returncode, kind="protocol_error")
        fixture_cases = [
            dict(minor=sys.version_info.minor, side=side, source=shape)
            for side, shape in (("left", "iterator-missing"), ("right", "iterator-missing"),
                                ("right", "subclass-storage"), ("right", "lookup-error"))
        ]
        fixture = script.parents[2] / "tests/differential/basic/pep584_dict_union.py"
        digest = sha256(fixture.read_bytes()).hexdigest()
        lines = subprocess.check_output([sys.executable, str(fixture)], text=True).splitlines()
        if digest != sha256(fixture.read_bytes()).hexdigest() or len(lines) != 12:
            raise RuntimeError("exact dict union fixture changed")
        fixture_raw = read_reply(exe, operation, run(fixture_cases), len(fixture_cases))
        observed, modeled = exact_projection(fixture_raw, lines)
        compare_rows(exe, operation, fixture_cases, observed, modeled)
    sources = [script, script.with_name("conformance_evidence.py"), spec / "Main.lean", spec / "DictUpdate.lean"]
    record_reference_pass(exe, operation, inputs, expected, actual, sources)
    record_reference_pass(exe, operation, fixture_cases, observed, modeled, [*sources, fixture],
                          executed_fixture=fixture, executed_fixture_sha256=digest,
                          fixture_observation_id="dict.binary-union-copy-update-admission")
    print(f"{len(inputs)} dict union admission observations and 4 exact fixture projections matched CPython {sys.version.split()[0]}; 3 invalid requests rejected")


if __name__ == "__main__":
    main()
