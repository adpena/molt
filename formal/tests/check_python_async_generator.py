"""Probe async generator awaitable construction, completion and reuse."""

import asyncio
from itertools import product
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal

OP = "generator.async_awaitable"


async def observe(case):
    events = []
    failure = LookupError("injected")

    def render(value):
        return "none" if value is None else str(value)

    async def task():
        events.append("enter")
        try:
            received = yield 11
            events.append("receive:" + render(received))
            yield received
            events.append("after_second")
        except GeneratorExit:
            events.append("caught_close")
            raise
        finally:
            events.append("finally")

    g = task()

    async def await_once(aw):
        try:
            return "return:" + render(await aw)
        except LookupError as exc:
            assert exc is failure
            return "same:LookupError"
        except (StopAsyncIteration, TypeError) as exc:
            return f"raise:{type(exc).__name__}"
        except RuntimeError as exc:
            return "raise:RuntimeError:" + str(exc)

    out = []
    for action in (*case["actions"], "next", "next", "next"):
        offset = len(events)
        if action == "close":
            aw = g.aclose()
        elif action == "throw":
            aw = g.athrow(failure)
        elif action.startswith("send_"):
            aw = g.asend(7 if action == "send_value" else None)
        else:
            aw = g.__anext__()
        creation = events[offset:]
        offset = len(events)
        result = await await_once(aw)
        activity = events[offset:]
        offset = len(events)
        reuse_result = await await_once(aw)
        out.append(dict(create=creation, events=activity, result=result,
                        reuse_events=events[offset:], reuse_result=reuse_result,
                        frame_closed=g.ag_frame is None))
    assert g.ag_frame is None and not g.ag_running
    return out


async def observe_all(inputs):
    return [await observe(case) for case in inputs]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_async_generator.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    actions = ("next", "send_none", "send_value", "throw", "close")
    inputs = [{"actions": actions} for actions in product(actions, repeat=3)]
    with tempfile.TemporaryDirectory(prefix="molt-async-generator-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, asyncio.run(observe_all(inputs)), actual)
        for invalid in ({"actions": []}, {"actions": ["next", "close", "reenter"]}):
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    print(f"{len(inputs)} async-generator awaitable traces matched CPython {sys.version.split()[0]}; "
          "2 invalid requests rejected")


if __name__ == "__main__":
    main()
