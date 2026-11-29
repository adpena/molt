"""A computed-name write may make a field a float: reads keep the generic path.

`setattr` with a name the program computes, and `object.__setattr__`, write a
field the backend cannot attribute (field facts, call_anatomy 4.5a). The
loop must add what the field holds after the write.
"""


class Box:
    def __init__(self, x: int) -> None:
        self._x = x


class Cell:
    def __init__(self, v: int) -> None:
        self.v = v


def total_of(box: Box, n: int) -> float:
    total = 0
    for _ in range(n):
        total += box._x
    return total


def cell_total(cell: Cell, n: int) -> float:
    total = 0
    for _ in range(n):
        total += cell.v
    return total


name = "".join(["_", "x"])
box = Box(1)
print(total_of(box, 1000))
setattr(box, name, 2.5)
print(total_of(box, 1000))

cell = Cell(3)
print(cell_total(cell, 100))
object.__setattr__(cell, "v", 0.5)
print(cell_total(cell, 100))
