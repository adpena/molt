"""Observe successful and rejected ExitStack registration transfer."""

import contextlib
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def observe(mode, reentrant):
    trace = []
    should_fail = False
    marker = RuntimeError("subclass construction")
    token = object()

    class Result:
        def __bool__(self):
            raise AssertionError("callback return value was used")

    class Sub(contextlib.ExitStack):
        def __init__(self):
            trace.append("subclass/init")
            if should_fail:
                raise marker
            super().__init__()
            if mode == "subclass" and len(trace) > 1:
                self.callback(lambda: trace.append("replaced-initial-callback"))

    source = Sub() if mode.endswith("subclass") else contextlib.ExitStack()
    current = source

    def earlier(exc_type, exc, tb):
        trace.append("exit/no-exception" if exc_type is exc is tb is None else "exit/exception")
        return False

    def final(argument, *, saved):
        trace.append("plain/arguments" if argument is saved is token else "plain/wrong-arguments")
        if reentrant:
            current.callback(lambda: trace.append("reentrant"))
        return Result()

    trace.append("push/same" if source.push(earlier) is earlier else "push/wrong")
    trace.append("callback/same" if source.callback(final, token, saved=token) is final else "callback/wrong")
    target = None
    if mode == "no-pop":
        trace.append("no-transfer")
    else:
        should_fail = mode == "failing-subclass"
        try:
            target = source.pop_all()
        except RuntimeError as exc:
            trace.append("pop/same-exception" if exc is marker else "pop/wrong-exception")
        else:
            trace.append("pop/subclass" if type(target) is Sub else "pop/base"
                         if type(target) is contextlib.ExitStack else "pop/wrong-type")
            if target is source:
                trace.append("pop/aliased-source")
            current = target
    trace.append("close/source")
    source.close()
    if target is not None:
        trace.append("close/target")
        target.close()
    trace.append("close/again")
    source.close()
    if target is not None:
        target.close()
    return trace


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_exitstack_registration.py /path/to/python_spec")
    exe = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    operation = "context.exitstack_registration"
    rows = [dict(minor=sys.version_info.minor, mode=mode, reentrant=reentrant)
            for mode, reentrant in itertools.product(("no-pop", "base", "subclass", "failing-subclass"),
                                                       (False, True))]
    expected = [observe(r["mode"], r["reentrant"]) for r in rows]
    with tempfile.TemporaryDirectory(prefix="molt-exitstack-registration-") as tmp:
        request = Path(tmp) / "request.json"

        def run(inputs):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": inputs}), encoding="utf-8")
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(exe, operation, run(rows), len(rows))
        compare_rows(exe, operation, rows, expected, actual)
        for invalid in ({"minor": 16}, {"mode": "invalid"}, {"reentrant": "no"}):
            row = dict(rows[0], **invalid)
            require_equal(exe, operation, row, 2, run([row]).returncode, kind="protocol_error")
    record_reference_pass(exe, operation, rows, expected, actual,
                          [script, script.with_name("conformance_evidence.py"), spec / "Main.lean", spec / "ContextProtocol.lean"])
    print(f"{len(rows)} ExitStack registration observations matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
