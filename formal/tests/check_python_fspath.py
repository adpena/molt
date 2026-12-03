"""Trace PEP 519 type lookup, callback ownership and versioned failures."""
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_fspath.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    operation = "stdlib.fspath"
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/stdlib/pathlib_joinpath_fspath.py"
    ns = runpy.run_path(str(fixture), init_globals={"print": lambda *_: None})
    events, failure = ns["events"], ns["failure"]
    text, raw = "root/text", b"root/\xff"
    cases = []

    def capture(obj, result=None, exc=None, **row):
        events.clear()
        try:
            actual = os.fspath(obj)
        except Exception as actual:
            seen = ["raise", type(actual).__name__, "same" if actual is exc else str(actual)]
        else:
            flavor = "str" if isinstance(actual, str) else "bytes" if isinstance(actual, bytes) else "other"
            seen = ["return", flavor, "same" if actual is result else "different"]
        cases.append((dict(minor=sys.version_info.minor, **row), [events[:], seen]))

    class Text(str):
        def __fspath__(self):
            events.append("callback")
            return raw

    class PathOperand:
        def __init__(self, value):
            self.value = value

        def __fspath__(self):
            events.append("callback")
            return self.value

    class Binding:
        def __get__(self, obj, owner):
            events.append("descriptor")
            assert isinstance(obj, Bound) and owner is Bound
            return obj.resolved

    class Bound:
        __fspath__ = Binding()

        def __init__(self, fails):
            self.fails = fails

        def resolved(self):
            events.append("callback")
            if self.fails:
                raise failure
            return raw

    for obj, tag in ((text, "str"), (raw, "bytes"), (Text(text), "str")):
        capture(obj, obj, input="direct", value=tag)
    for cls, lookup in ((ns["InstanceOnly"], "missing"), (ns["NonCallablePath"], "none"),
                        (ns["DescriptorPath"], "failed-binding")):
        capture(cls(), input="object", type=cls.__name__, lookup=lookup)
    capture(ns["FailingPath"](), exc=failure, input="object", type="FailingPath",
            lookup="method", descriptor=False, action="raise", value="RuntimeError")
    for result, action, tag in ((text, "return", "str"), (raw, "return", "bytes"),
                                (Text(text), "return", "str"), (5, "wrong-type", "int"),
                                (ns["PathResult"](raw), "wrong-type", "PathResult")):
        capture(PathOperand(result), result, input="object", type="PathOperand", lookup="method",
                descriptor=False, action=action, value=tag)
    for fails in (False, True):
        capture(Bound(fails), raw, failure, input="object", type="Bound", lookup="method",
                descriptor=True, action="raise" if fails else "return",
                value="RuntimeError" if fails else "bytes")

    inputs, expected = map(list, zip(*cases))
    with tempfile.TemporaryDirectory(prefix="molt-fspath-") as directory:
        request = Path(directory) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([executable, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(executable, operation, run(inputs), len(inputs))
        compare_rows(executable, operation, inputs, expected, reply)
        for field, value in (("minor", 16), ("input", "other"), ("value", "int")):
            row = dict(inputs[0], **{field: value})
            require_equal(executable, operation, row, 2, run([row]).returncode, kind="protocol_error")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(executable, operation, inputs, expected, reply, [
        script, fixture, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "PathProtocol.lean",
    ])
    print(f"{len(inputs)} filesystem path protocol traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
