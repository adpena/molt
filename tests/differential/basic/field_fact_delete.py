"""A deleted field raises AttributeError on its next read.

`del box._x` writes the field by name; a typed read must still raise rather
than return the missing sentinel (field facts, call_anatomy 4.5a).
"""


class Box:
    def __init__(self, x: int) -> None:
        self._x = x


def total_of(box: Box, n: int) -> int:
    total = 0
    for _ in range(n):
        total += box._x
    return total


box = Box(1)
print(total_of(box, 1000))
del box._x
try:
    total_of(box, 10)
except AttributeError as exc:
    print("AttributeError", exc)
box._x = 4
print(total_of(box, 10))
