"""`__class__` assignment makes an instance of another class a Box.

The object keeps the fields its own class stored, so a Box read of `_x` may
see a float no Box store wrote (field facts, call_anatomy 4.5a).
"""


class Box:
    def __init__(self, x: int) -> None:
        self._x = x


class Other:
    def __init__(self) -> None:
        self._x = 2.5


def total_of(box: Box, n: int) -> float:
    total = 0
    for _ in range(n):
        total += box._x
    return total


print(total_of(Box(1), 1000))
other = Other()
other.__class__ = Box
print(type(other).__name__, total_of(other, 1000))
