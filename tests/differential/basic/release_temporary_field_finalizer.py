"""A temporary's release releases what its fields hold: the field's
finalizer runs where the temporary dies and sees the frame's current
bindings, even when the temporary's class is exact (design 79, fact 1)."""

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


def main() -> None:
    total = 0
    i = 0
    while i < 3:
        total += Holder(Noisy(i)).item.tag
        i += 1
    print("total", total)


main()
