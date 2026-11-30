"""Objects a loop never lets escape stay off the heap (design 79, V3), yet
every frame observer sees the binding CPython's frame holds: a callee that
reads its caller's locals, a traceback frame after a raise, the binding after
the loop, and identity within one observation point."""

import sys


class Point:
    def __init__(self, x: int = 0, y: int = 0) -> None:
        self.x = x
        self.y = y


SAVED: list = []


def observe(tag: str) -> None:
    caller = sys._getframe(1)
    p = caller.f_locals.get("p")
    same = p is caller.f_locals.get("p")
    SAVED.append(p)
    print(tag, "i =", caller.f_locals.get("i"), "p =", (p.x, p.y) if p is not None else None, same)


def mutate() -> None:
    caller = sys._getframe(1)
    p = caller.f_locals["p"]
    p.y + 0
    SAVED.append(p)


def report(tag: str) -> None:
    p = sys._getframe(1).f_locals["p"]
    print(tag, p.x, p.y, p is SAVED[-1])


def loop_with_mutating_observer(n: int) -> int:
    i = 0
    while i < n:
        p = Point(i, i)
        p.y = i * 3
        if i == n - 1:
            mutate()
        i += 1
    # The binding the observer mutated and kept is still `p`.
    report("after mutation")
    return i


def loop_with_observer(n: int) -> int:
    i = 0
    while i < n:
        p = Point(0, 0)
        p.x = i
        p.y = i + 1
        if i % 3 == 1:
            observe("seen")
        i += 1
    # The last observation kept the object `p` still names.
    report("after observation")
    return i


def loop_then_read(n: int) -> tuple:
    i = 0
    p = None
    while i < n:
        p = Point(i, i)
        p.y = i * 2
        i += 1
    return (i, p.x, p.y) if p is not None else (i, None, None)


def raise_inside(n: int) -> int:
    i = 0
    while i < n:
        p = Point(i, -i)
        p.x = i + 100
        if i == 2:
            raise ValueError(i)
        i += 1
    return i


def main() -> None:
    print("returned", loop_with_observer(5))
    print("mutated", loop_with_mutating_observer(3))
    print("after", loop_then_read(4))
    print("empty", loop_then_read(0))
    try:
        raise_inside(5)
    except ValueError as error:
        frame = error.__traceback__.tb_next.tb_frame
        p = frame.f_locals["p"]
        print("raised", error.args, frame.f_locals["i"], p.x, p.y)


main()
