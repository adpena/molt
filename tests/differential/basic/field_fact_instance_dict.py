"""Writes through an instance's `__dict__` or `vars()` reach its fields.

Neither is an attribute store the backend sees (field facts, call_anatomy
4.5a), so a read of the field keeps the generic path and adds the float.
"""


class Box:
    def __init__(self, x: int) -> None:
        self._x = x


class Pair:
    def __init__(self, a: int) -> None:
        self.a = a


def total_of(box: Box, n: int) -> float:
    total = 0
    for _ in range(n):
        total += box._x
    return total


def pair_total(pair: Pair, n: int) -> float:
    total = 0
    for _ in range(n):
        total += pair.a
    return total


box = Box(1)
print(total_of(box, 1000))
box.__dict__["_x"] = 1.5
print(total_of(box, 1000))

pair = Pair(2)
print(pair_total(pair, 10))
vars(pair)["a"] = 0.75
print(pair_total(pair, 10))
vars(pair).update(a=4)
print(pair_total(pair, 10))
