"""Observe mapping admission, key acquisition and incremental dict mutations."""

import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def observe(method, shape):
    trace = []
    error = RuntimeError("boom")

    class Source:
        @property
        def keys(self):
            trace.append("lookup" + str(sum(step.startswith("lookup") for step in trace)))
            second = "lookup1" in trace
            if shape == "lookup-error" or (shape == "second-error" and second):
                raise error
            if shape in ("lookup-missing", "bad-pairs") or (shape == "second-missing" and second):
                raise AttributeError("missing")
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
            if key == "y" and shape == "item-error":
                raise error
            return 2

        def __iter__(self):
            trace.append("pair-x")
            yield "x", 2
            trace.append("pair-y")
            yield ("y",) if shape == "bad-pairs" else ("y", 3)

    class DictSource(dict):
        names = Source.names
        __getitem__ = Source.__getitem__

        @property
        def keys(self):
            trace.append("lookup" + str(sum(step.startswith("lookup") for step in trace)))
            if shape == "subclass-missing":
                raise AttributeError("missing")
            if shape == "subclass-error":
                raise error
            return self.names

    class DictWithIterator(DictSource):
        __iter__ = Source.__iter__

    source = Source()
    stored = {("x", 2): 5}
    if shape == "exact-dict":
        source = stored
    elif shape == "subclass-iterator":
        source = DictWithIterator(stored)
    elif shape.startswith("subclass-"):
        source = DictSource(stored)
    target = initial = {"x": 0}
    built = None
    try:
        if method == "update":
            result = target.update(source, z=3)
        elif method == "ior":
            target |= source
            result = target
        else:
            result = {**source} if method == "unpack" else dict(source, z=3)
            built = list(result.items())
    except (RuntimeError, AttributeError, ValueError) as exc:
        outcome = ["raise", type(exc).__name__, "same" if exc is error else str(exc)]
    else:
        outcome = ["return", "same" if result is initial else "none" if result is None else "new"]
    return [trace, list(initial.items()), outcome, built]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_dict_update.py /path/to/python_spec")
    exe = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    operation = "dict.update_admission"
    shapes = ("success", "keys-yield-fail", "lookup-error", "lookup-missing", "second-error",
              "second-missing", "item-error", "bad-pairs")
    storage = ("exact-dict", "subclass-storage", "subclass-missing", "subclass-error", "subclass-iterator")
    cases = list(itertools.product(("update", "ior", "ctor"), shapes + storage))
    cases.extend(("unpack", mode) for mode in storage)
    inputs = [dict(minor=sys.version_info.minor, method=method, source=mode) for method, mode in cases]
    expected = [observe(row["method"], row["source"]) for row in inputs]
    expected = json.loads(json.dumps(expected))  # tuple observations use JSON arrays
    with tempfile.TemporaryDirectory(prefix="molt-dict-update-") as folder:
        request = Path(folder) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": rows}), encoding="utf-8")
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(exe, operation, run(inputs), len(inputs))
        compare_rows(exe, operation, inputs, expected, actual)
        for invalid in ({"minor": 16}, {"source": "invalid"}, {"method": "invalid"}, {"method": "unpack"}):
            row = dict(inputs[0], **invalid)
            require_equal(exe, operation, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(exe, operation, inputs, expected, actual,
                          [script, script.with_name("conformance_evidence.py"), spec / "Main.lean", spec / "DictUpdate.lean"])
    print(f"{len(inputs)} dict update admission observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
