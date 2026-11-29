"""A slot descriptor's `__set__` and a subclass's `super().__init__` write
fields that a Box construction never stored.

The slot descriptor writes the field through `type(obj).__dict__`; the
subclass enters Box's initializer with a float (field facts, call_anatomy
4.5a). Reads of each instance must add what its field holds.
"""


class Slotted:
    __slots__ = ("_x",)

    def __init__(self, x: int) -> None:
        self._x = x


class Box:
    def __init__(self, x: int) -> None:
        self._x = x


class Sub(Box):
    def __init__(self) -> None:
        super().__init__(2.5)


def slotted_total(item: Slotted, n: int) -> float:
    total = 0
    for _ in range(n):
        total += item._x
    return total


def total_of(box: Box, n: int) -> float:
    total = 0
    for _ in range(n):
        total += box._x
    return total


item = Slotted(1)
print(slotted_total(item, 100))
type(item).__dict__["_x"].__set__(item, 0.5)
print(slotted_total(item, 100))

print(total_of(Box(3), 100))
print(total_of(Sub(), 100))
