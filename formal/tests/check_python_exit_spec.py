#!/usr/bin/env python3
"""Observe shutdown from a parent process, including the bytes finally flushed."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass

GLOBAL = """
class Held:
    def __del__(self):
        print("global released")
held = Held()
print("main done")
"""

GENERATOR = """
def values():
    try:
        yield 1
    finally:
        print("generator closed")
held = values()
print(next(held))
print("main done")
"""

LATE = """
import atexit

class Held:
    def __del__(self):
        print("late released")

@atexit.register
def initialize_at_exit():
    global held
    held = Held()
    print("callback")

print("main done")
"""

BUFFER = """
sink = open(1, "w", encoding="utf-8", closefd=False)
sink.write("buffered tail\\n")
print("main done")
"""

IMMEDIATE = """
import atexit
import os

class Held:
    def __del__(self):
        print("global released")

held = Held()
sink = open(1, "w", encoding="utf-8", closefd=False)
sink.write("buffered tail\\n")
atexit.register(lambda: print("callback"))
print("main done", flush=True)
os._exit(7)
"""


def row(lines, pending=(), callbacks=(), mode="normal", status=0):
    return {"state": {"lines": lines, "pending": list(pending)}, "callbacks": list(callbacks),
            "mode": mode, "status": status}


def effect(kind, line):
    return {kind: {"line": line}}


def probes():
    yield GLOBAL, row(["main done"], [effect("finalizer", "global released")])
    yield GENERATOR, row(["1", "main done"], [effect("suspendedGenerator", "generator closed")])
    yield LATE, row(["main done"], callbacks=[{
        "line": "callback", "creates": [effect("finalizer", "late released")],
    }])
    yield BUFFER, row(["main done"], [effect("bufferedTail", "buffered tail")])
    yield IMMEDIATE, row(["main done"],
                         [effect("finalizer", "global released"), effect("bufferedTail", "buffered tail")],
                         [{"line": "callback", "creates": []}], mode="immediate", status=7)
    yield "print('main done')", row(["main done"])
    yield (
        "import atexit\natexit.register(print, 'first')\n"
        "atexit.register(print, 'second')\nprint('main done')",
        row(["main done"], callbacks=[{"line": "first", "creates": []},
                                      {"line": "second", "creates": []}]),
    )


EXIT_RESULT = r"""
import atexit
import os
import sys

def report(event):
    msg = "unraisable " + type(event.exc_value).__name__ + ": " + str(event.exc_value)
    os.write(2, (msg + "\n").encode())

sys.unraisablehook = report

def fail_callback():
    raise OSError("callback")

def fail_stdout():
    raise OSError("stdout")

def fail_stderr():
    raise OSError("stderr")

if {callback}:
    atexit.register(lambda: os.write(1, b"next callback\n"))
    atexit.register(fail_callback)
if {stdout}:
    sys.stdout.flush = fail_stdout
if {stderr}:
    sys.stderr.flush = fail_stderr
sys.exit({argument})
"""


def result_probes():
    requests = [
        (None, "noValue"),
        (4, {"code": {"status": 4}}),
        (7, {"code": {"status": 7}}),
        ("requested stop", {"message": {"text": "requested stop"}}),
    ]
    for argument, request in requests:
        for callback in (False, True):
            for stdout in (False, True):
                for stderr in (False, True):
                    yield (
                        EXIT_RESULT.format(argument=repr(argument), callback=callback,
                                           stdout=stdout, stderr=stderr),
                        {"request": request, "cleanup": {
                            "callbackFails": callback, "stdoutFlushFails": stdout,
                            "stderrFlushFails": stderr,
                        }},
                    )


def subprocess_result(code):
    # An inherited unbuffered setting would invalidate the negative control.
    env = {k: v for k, v in os.environ.items() if k != "PYTHONUNBUFFERED"}
    done = subprocess.run([sys.executable, "-I", "-B", "-c", code],
                          capture_output=True, encoding="utf-8", timeout=10, env=env)
    return {"stdout": done.stdout.splitlines(), "stderr": done.stderr.splitlines(),
            "status": done.returncode}


def check(executable, operation, cases):
    inputs = [row for _, row in cases]
    with tempfile.TemporaryDirectory(prefix="molt-exit-spec-") as tmp:
        request = Path(tmp) / "request.json"
        request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": inputs}),
                           encoding="utf-8")
        result = subprocess.run([executable, request], capture_output=True, text=True, timeout=20)
        actual = read_reply(executable, operation, result, len(inputs))
        expected = [subprocess_result(code) for code, _ in cases]
        compare_rows(executable, operation, inputs, expected, actual)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(executable, operation, inputs, expected, actual, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "ProcessExit.lean",
    ])
    print(f"{len(inputs)} {operation} traces matched CPython {sys.version.split()[0]}")


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_exit_spec.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    check(executable, "process.exit", list(probes()))
    check(executable, "process.exit_result", list(result_probes()))


if __name__ == "__main__":
    main()
