"""Real CPython oracle for cancellation through an async generator's child await."""

import asyncio
import json
from itertools import product
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal

OP = "generator.async_cancellation"


async def observe(case):
    events = []
    started = asyncio.Event()
    original = None
    replacement = LookupError("converted")
    child_future = asyncio.get_running_loop().create_future()

    async def child():
        events.append("child_enter")
        started.set()
        try:
            await child_future
        finally:
            events.append("child_finally")

    async def subject():
        nonlocal original
        events.append("generator_enter")
        try:
            await child()
            raise AssertionError("child returned instead of being cancelled")
        except asyncio.CancelledError as exc:
            original = exc
            events.append("cancel_caught")
            if case["mode"] == "recover":
                yield "recovered"
            elif case["mode"] == "replace":
                raise replacement
            else:
                raise
        finally:
            events.append("generator_finally")

    iterator = subject()
    task = asyncio.create_task(iterator.__anext__())
    await started.wait()
    assert iterator.ag_running and not child_future.done()
    message = case["message"]
    assert task.cancel(message)
    try:
        result = {"yield": await task}
    except asyncio.CancelledError as exc:
        assert exc is original
        result = {"raise": "CancelledError", "same": True}
    except LookupError as exc:
        assert exc is replacement and exc.__context__ is original
        result = {"raise": "LookupError", "context_same": True}

    assert original is not None
    observed = dict(events=events.copy(), result=result, args=list(original.args),
                    task_cancelled=task.cancelled(), child_cancelled=child_future.cancelled(),
                    frame_closed=iterator.ag_frame is None)
    assert not iterator.ag_running
    previous = len(events)
    await iterator.aclose()
    observed["close_events"] = events[previous:]
    assert iterator.ag_frame is None
    return observed


async def observe_all(inputs):
    return [await observe(row) for row in inputs]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_async_cancellation.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = [dict(mode=m, message=s) for m, s in product(
        ("propagate", "recover", "replace"), (None, "", "requested", "nón-ASCII"))]
    with tempfile.TemporaryDirectory(prefix="molt-async-cancellation-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, asyncio.run(observe_all(inputs)), actual)
        for invalid in ({"mode": "ignore", "message": None}, {"mode": "recover", "message": 42}):
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    print(f"{len(inputs)} suspended cancellation traces matched CPython {sys.version.split()[0]}; "
          "2 invalid requests rejected")


if __name__ == "__main__":
    main()
