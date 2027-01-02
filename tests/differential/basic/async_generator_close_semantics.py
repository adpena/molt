"""Purpose: differential coverage for async generator close semantics."""

import asyncio


async def agen():
    try:
        yield 1
    finally:
        yield "final"


async def main():
    it = agen()
    first = await it.__anext__()
    print("first", first)
    try:
        await it.aclose()
        print("closed", "ok")
    except BaseException as exc:
        print("closed", type(exc).__name__, exc)
    try:
        print("after_close", await it.__anext__())
    except BaseException as exc:
        # The generator still waits in its `finally`, whose end raises GeneratorExit again.
        print("after_close", type(exc).__name__)


asyncio.run(main())
