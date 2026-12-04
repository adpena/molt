"""Repeated explicit raise sees the resumed handler, not a sibling's context."""
import asyncio
import sys


def raises(exc):
    raise exc


async def worker(label, parked, wake, notices):
    active = KeyError(label)
    stale = LookupError("old context")
    chosen = ValueError(label)
    chosen.__context__ = stale
    try:
        raise active
    except KeyError:
        parked.set()
        await wake.wait()
        before = sys.exception() is active
        try:
            raises(chosen)
        except ValueError as caught:
            notices.append((label, before, caught is chosen, caught.__context__ is active))
        notices.append((label, "restored", sys.exception() is active))
    notices.append((label, "cleared", sys.exception() is None))


async def main():
    parked_a, parked_b, wake_a, wake_b = (asyncio.Event() for _ in range(4))
    notices = []
    first = asyncio.create_task(worker("A", parked_a, wake_a, notices))
    second = asyncio.create_task(worker("B", parked_b, wake_b, notices))
    await parked_a.wait()
    await parked_b.wait()
    caller = OSError("caller")
    try:
        raise caller
    except OSError:
        wake_b.set()
        await second
        print("caller", sys.exception() is caller)
        wake_a.set()
        await first
        print("caller", sys.exception() is caller)
    for notice in notices:
        print(*notice)
    print("outside", sys.exception() is None)


asyncio.run(main())
