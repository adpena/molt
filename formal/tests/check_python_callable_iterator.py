"""Compare callable sentinel iterator against CPython."""
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def observe_reduction(row):
    from types import FunctionType

    phase, lookup = row["phase"], row["lookup"]
    trace = []
    producer_mode = phase

    def producer():
        trace.append("produce")
        if producer_mode in ("producer-stop", "retire"):
            raise StopIteration("producer")
        if producer_mode == "producer-fail":
            raise ValueError("producer")
        return 4

    class Sentinel:
        def __eq__(self, other):
            trace.append("sentinel-eq")
            if phase == "comparison-stop":
                raise StopIteration("comparison")
            if phase == "comparison-fail":
                raise ValueError("comparison")
            return phase == "equal"

    sentinel = None if phase == "none-sentinel" else Sentinel()
    iterator = iter(producer, sentinel)
    if phase not in ("fresh", "none-sentinel"):
        try:
            next(iterator)
        except (StopIteration, ValueError):
            pass
    trace.clear()
    marker = object()
    typed_error = ValueError("namespace")

    class BuiltinMapping:
        def __getitem__(self, name):
            assert name == "iter"
            trace.append("lookup")
            if lookup == "retire":
                assert next(iterator, "end") == "end"
            elif lookup == "missing":
                raise KeyError("iter")
            elif lookup == "raise":
                raise typed_error
            return marker

    def invoke(operand):
        return operand.__reduce__()

    if lookup == "retire":
        producer_mode = "retire"
    try:
        locator = invoke if lookup == "builtin" else FunctionType(
            invoke.__code__, {"__builtins__": BuiltinMapping()}
        )
        constructor, args = locator(iterator)
        assert constructor is (iter if lookup == "builtin" else marker)
        if len(args) == 2:
            assert args[0] is producer and args[1] is sentinel
            shape = "producer-sentinel"
        else:
            assert len(args) == 1 and type(args[0]) is tuple and not args[0]
            shape = "empty-tuple"
        result = ["iter" if lookup == "builtin" else "replacement", shape]
    except (AttributeError, ValueError) as error:
        if isinstance(error, ValueError):
            assert error is typed_error
        else:
            assert str(error) == "iter"
        result = type(error).__name__
    assert iterator.__reduce__()[0] is iter
    still_holds = len(iterator.__reduce__()[1]) == 2
    return [result, trace, still_holds, iterator.__reduce__.__text_signature__]


def verify_reduction(checker, script, sources):
    from itertools import product

    op = "builtin.callable_iterator_reduce"
    rows = [
        dict(minor=sys.version_info.minor, phase=phase, lookup=lookup)
        for phase, lookup in product(
            ("fresh", "none-sentinel", "item", "producer-stop", "producer-fail",
             "equal", "comparison-stop", "comparison-fail"),
            ("builtin", "replaced", "retire", "missing", "raise"))
    ]
    expected = [observe_reduction(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-call-iterator-reduce-") as folder:
        request = Path(folder) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, expected, actual)
        for key, value in (("minor", 16), ("phase", "unmodeled"), ("lookup", "fallback")):
            row = dict(rows[0], **{key: value})
            require_equal(checker, op, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(checker, op, rows, expected, actual, [
        script, script.with_name("conformance_evidence.py"), sources / "Main.lean",
        sources / "CallableIterator.lean",
    ])
    print(f"{len(rows)} callable sentinel iterator reducer observations matched CPython {sys.version.split()[0]}")


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_callable_iterator.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "builtin.callable_iterator"
    script = Path(__file__).resolve()
    fixture = script.with_name("callable_iterator_reference.py")
    witness = runpy.run_path(str(fixture))
    rows = witness["rows"]()
    observe = witness["observe"]
    with tempfile.TemporaryDirectory(prefix="molt-call-iterator-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = json.loads(json.dumps([observe(**row) for row in rows]))
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("callable", 0), ("producer", "other"), ("equality", "other")):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, fixture,
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "CallableIterator.lean",
    ])
    print(f"{len(rows)} callable sentinel iterator traces matched "
          f"CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")
    verify_reduction(checker, script, spec_sources)


if __name__ == "__main__":
    main()
