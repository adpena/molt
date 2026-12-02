"""Compare a deterministic Quint ownership trace with actual async generators."""

import json
from pathlib import Path
import sys


class Gate:
    def __await__(self):
        return (yield "parked")


def expect_error(callback, text):
    try:
        callback()
    except RuntimeError as exc:
        assert str(exc) == text
    else:
        raise AssertionError("expected RuntimeError")


def observe(make_rival, refusal_name, reuse_name):
    events = []

    async def body():
        try:
            yield await Gate()
        finally:
            events.append("cleanup")

    g = body()
    owner = g.__anext__()
    rival = make_rival(g)
    assert not g.ag_running
    custody = [(-1, set())]
    assert owner.send(None) == "parked" and g.ag_running
    custody.append((0, set()))
    expect_error(lambda: rival.send(None), f"{refusal_name}(): asynchronous generator is already running")
    expect_error(lambda: rival.send(None), f"cannot reuse already awaited {reuse_name}")
    assert g.ag_running and not events
    custody.append((0, {1}))
    try:
        owner.send(17)
    except StopIteration as exc:
        assert exc.value == 17
    else:
        raise AssertionError("owner did not complete")
    expect_error(lambda: owner.send(None), "cannot reuse already awaited __anext__()/asend()")
    assert not g.ag_running and not events
    custody.append((-1, {0, 1}))
    expect_error(lambda: rival.send(None), f"cannot reuse already awaited {reuse_name}")
    assert not g.ag_running and not events
    custody.append((-1, {0, 1}))
    try:
        g.aclose().send(None)
    except StopIteration as exc:
        assert exc.value is None
    else:
        raise AssertionError("cleanup did not complete")
    assert g.ag_frame is None and events == ["cleanup"]
    return custody


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_async_generator_custody.py TRACE.itf.json")
    states = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))["states"]
    schedule = [(int(s["owner"]["#bigint"]), {int(x["#bigint"]) for x in s["spent"]["#set"]})
                for s in states]
    cases = [
        (lambda g: g.__anext__(), "anext", "__anext__()/asend()"),
        (lambda g: g.asend(None), "anext", "__anext__()/asend()"),
        (lambda g: g.athrow(LookupError()), "athrow", "aclose()/athrow()"),
        (lambda g: g.aclose(), "aclose", "aclose()/athrow()"),
    ]
    for case in cases:
        assert observe(*case) == schedule
    print(f"{len(cases)} contended custody traces matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
