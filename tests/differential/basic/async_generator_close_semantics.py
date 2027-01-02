# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1336 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20<module>%20in%20_socket.py%0AAttributeError:%20partially%20initialized%20module%20'socket'%20has%20no%20attribute%20'error'%20(most%20likely%20due%20to%20a%20circular%20import)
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
