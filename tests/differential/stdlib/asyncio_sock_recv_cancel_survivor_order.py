# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1336 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20<module>%20in%20_socket.py%0AAttributeError:%20partially%20initialized%20module%20'socket'%20has%20no%20attribute%20'error'%20(most%20likely%20due%20to%20a%20circular%20import)
# MOLT_ENV: MOLT_CAPABILITIES=net,time
"""Purpose: surviving sock_recv waiters preserve FIFO order after cancellation."""

import asyncio
import socket
import sys


async def main() -> None:
    if sys.platform == "win32":
        print("unsupported")
        return
    if not hasattr(socket, "socketpair"):
        print("unsupported")
        return

    loop = asyncio.get_running_loop()
    left, right = socket.socketpair()
    left.setblocking(False)
    right.setblocking(False)
    # CPython's selector replaces the prior reader for a descriptor. Use
    # its fair lock to model FIFO admission. Exercise Molt's queue directly.
    lock = asyncio.Lock()

    async def receive():
        if sys.implementation.name == "molt":
            return await loop.sock_recv(right, 1)
        async with lock:
            return await loop.sock_recv(right, 1)

    try:
        first = asyncio.create_task(receive())
        cancelled_task = asyncio.create_task(receive())
        third = asyncio.create_task(receive())
        await asyncio.sleep(0)

        cancelled_task.cancel()
        try:
            await cancelled_task
        except asyncio.CancelledError:
            cancelled = True
        else:
            cancelled = False

        await loop.sock_sendall(left, b"ab")
        after_cancel = await asyncio.wait_for(
            asyncio.gather(first, third),
            1.0,
        )

        print("cancelled", cancelled, "after_cancel", after_cancel)
        assert cancelled is True
        assert after_cancel == [b"a", b"b"], after_cancel
    finally:
        left.close()
        right.close()


asyncio.run(main())
