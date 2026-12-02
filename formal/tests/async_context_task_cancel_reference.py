import asyncio
import itertools
import json
import sys


async def observe(cancel_at, body_fault, exit_action):
    events = []
    original = ValueError("original")
    replacement = RuntimeError("exit")
    cancel = None
    loop = asyncio.get_running_loop()
    points = asyncio.Queue()

    def label(error):
        if error is None:
            return None
        if error is original:
            return "body"
        if error is replacement:
            return "exit"
        if cancel is not None and error is cancel:
            return "cancel"
        return "other"

    async def checkpoint(site):
        nonlocal cancel
        events.append(["await", site, label(sys.exception())])
        gate = loop.create_future()
        points.put_nowait((site, gate))
        try:
            await gate
        except asyncio.CancelledError as exc:
            cancel = exc
            events.append(["delivered", site, label(exc), label(exc.__context__), str(exc)])
            raise
        events.append(["resume", site, label(sys.exception())])

    class Flag:
        def __bool__(self):
            events.append(["truth", label(sys.exception())])
            if exit_action == "truth-raise":
                raise replacement
            return exit_action == "suppress"

    class Manager:
        async def __aenter__(self):
            events.append(["enter"])
            await checkpoint("enter")
            return self

        async def __aexit__(self, kind, error, trace):
            events.append(["exit", label(error), label(sys.exception()),
                           kind is (None if error is None else type(error)),
                           trace is (None if error is None else error.__traceback__)])
            await checkpoint("exit")
            if exit_action == "exit-raise":
                raise replacement
            return Flag()

    async def runner():
        try:
            async with Manager():
                events.append(["body"])
                await checkpoint("body")
                if body_fault:
                    raise original
            events.append(["after"])
        finally:
            points.put_nowait((None, None))

    task = asyncio.create_task(runner())
    while True:
        site, future = await asyncio.wait_for(points.get(), timeout=5)
        if site is None:
            break
        events.append(["suspend", site])
        if site == cancel_at:
            events.append(["request", site, task.cancel("cancel")])
        else:
            future.set_result(None)
    try:
        await task
        events.append(["done", task.cancelling(), task.cancelled()])
    except BaseException as error:
        events.append(["escape", label(error), label(error.__context__),
                       task.cancelling(), task.cancelled()])
    return events


async def main():
    for site, body, final in itertools.product(
        ("none", "enter", "body", "exit"), (False, True),
        ("propagate", "suppress", "truth-raise", "exit-raise"),
    ):
        output = await observe(site, body, final)
        print(json.dumps([site, body, final, output], separators=(",", ":")))


if __name__ == "__main__":
    asyncio.run(main())
