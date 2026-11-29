"""A field whose every store is an exact int types its reads.

Box's only construction enters `__init__` directly and stores an int, so a
read of `_x` on an exact Box is an exact int (field facts, call_anatomy
4.5a). The loop adds it with a raw checked add; a value past the machine
word must still overflow to a big int, and a float field keeps floats.
"""


class Box:
    def __init__(self, x: int) -> None:
        self._x = x

    @property
    def x(self) -> int:
        return self._x


class Weight:
    def __init__(self, w: float) -> None:
        self.w = w


def total_of(container: Box, n: int) -> int:
    total = 0
    i = 0
    while i < n:
        total += container.x
        i += 1
    return total


def big_total() -> int:
    box = Box(2**62)
    total = 0
    for _ in range(4):
        total += box.x
    return total


def weights() -> float:
    item = Weight(0.25)
    total = 0.0
    for _ in range(10):
        total += item.w
    return total


print(total_of(Box(1), 100_000))
print(total_of(Box(-7), 1000))
print(big_total())
print(weights())
