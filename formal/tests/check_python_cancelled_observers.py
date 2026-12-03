"""Actual CPython scheduler oracle for completed cancellation observer ownership."""
import asyncio
import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "asyncio.cancelled_observers"
OBSERVERS = ("await", "result", "exception")
MESSAGES = {"none": None, "empty": "", "text": "distinct", "zero": 0}


async def observe(kind, message, order):
    original = None
    loop = asyncio.get_running_loop()
    if kind == "task":
        ready = asyncio.Event()
        finishing = asyncio.Event()
        captured = []

        async def worker():
            try:
                ready.set()
                await loop.create_future()
            except asyncio.CancelledError as error:
                captured.append(error)
                raise

        subject = asyncio.create_task(worker())
        subject.add_done_callback(lambda _: finishing.set())
        await asyncio.wait_for(ready.wait(), timeout=5)
        assert subject.cancel(message)
        await asyncio.wait_for(finishing.wait(), timeout=5)
        original, = captured
    else:
        subject = loop.create_future()
        assert subject.cancel(message)
    assert subject.cancelled()
    errors = []
    traces = []
    for operation in order:
        try:
            if operation == "await":
                await subject
            else:
                getattr(subject, operation)()
        except asyncio.CancelledError as error:
            traces.append([operation, error is original, any(error is prior for prior in errors),
                           list(error.args), error.__context__ is None])
            errors.append(error)
        else:
            raise AssertionError("cancelled observer returned normally")
    return traces


async def oracle(rows):
    return [await observe(row["kind"], MESSAGES[row["message"]], row["observers"]) for row in rows]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_cancelled_observers.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    rows = [
        dict(kind=kind, message=message, observers=list(order))
        for kind, message in itertools.product(("task", "future"), MESSAGES)
        for order in itertools.product(OBSERVERS, repeat=4)
    ]
    with tempfile.TemporaryDirectory(prefix="molt-cancelled-observers-") as temp:
        request = Path(temp) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(rows), len(rows))
        expected = asyncio.run(oracle(rows))
        compare_rows(checker, OP, rows, expected, actual)
        for key, value in (
            ("kind", "other"), ("message", "other"), ("observers", []), ("observers", ["other"]),
        ):
            wrong = dict(rows[0], **{key: value})
            require_equal(checker, OP, wrong, 2, run([wrong]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean" / "MoltPython" / "Spec"
    record_reference_pass(checker, OP, rows, expected, actual, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "TaskCancellation.lean",
    ])
    print(f"{len(rows)} cancellation-observer traces matched CPython {sys.version.split()[0]}; "
          "4 invalid requests rejected")


if __name__ == "__main__":
    main()
