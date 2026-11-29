"""A function reads its captured cells through the tuple's physical storage."""

from types import FunctionType


class ClosureTuple(tuple):
    def __getitem__(self, index):
        raise AssertionError("closure lookup ran user indexing")


def make(value):
    def read():
        return value

    return read


original = make(37)
cells = original.__closure__
selected = FunctionType(
    original.__code__, original.__globals__, closure=ClosureTuple(cells)
)
print(selected())
cells[0].cell_contents = 41
print(selected(), original())
