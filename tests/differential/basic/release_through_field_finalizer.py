"""Releasing an instance releases what its fields hold: a field's finalizer
runs at the rebinding and sees the frame's current bindings (design 79,
fact 1: a class is quiet only when its fields hold quiet values)."""

import sys


class Noisy:
    def __init__(self, tag: int) -> None:
        self.tag = tag

    def __del__(self) -> None:
        caller = sys._getframe(1)
        print("del", self.tag, "i =", caller.f_locals.get("i"), "line", caller.f_lineno)


class Holder:
    def __init__(self, item: Noisy) -> None:
        self.item = item


class Plain:
    def __init__(self, x: int) -> None:
        self.x = x


def main() -> None:
    i = 0
    while i < 3:
        h = Holder(Noisy(i))
        p = Plain(i)
        p.x = i + 1
        i += 1
    tag = h.item.tag
    del h
    print("end", p.x, tag)


main()
