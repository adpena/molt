"""`copy` and `pickle` make instances whose state no `__init__` stored.

A reduce tuple can name Box and hand `copy` a state dict with a float field;
a pickle stream can name Box and restore a float field (field facts,
call_anatomy 4.5a). Reads of those instances must add what the field holds.
"""

import copy
import pickle


class Box:
    def __init__(self, x: int) -> None:
        self._x = x


class Maker:
    def __reduce__(self):
        return (object.__new__, (Box,), {"_x": 2.5})


def total_of(box: Box, n: int) -> float:
    total = 0
    for _ in range(n):
        total += box._x
    return total


print(total_of(Box(1), 1000))

made = copy.copy(Maker())
print(type(made).__name__, total_of(made, 1000))
deep = copy.deepcopy(Maker())
print(type(deep).__name__, total_of(deep, 10))

# Protocol 2: NEWOBJ makes a Box without `__init__`; BUILD sets `_x` = 0.25.
stream = (
    b"\x80\x02c__main__\nBox\nq\x00)\x81q\x01}q\x02X\x02\x00\x00\x00_xq\x03"
    b"G?\xd0\x00\x00\x00\x00\x00\x00sb."
)
restored = pickle.loads(stream)
print(type(restored).__name__, total_of(restored, 100))

round_trip = pickle.loads(pickle.dumps(Box(5)))
print(total_of(round_trip, 10))
