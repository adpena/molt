"""Bisection admits the sequence item slot, including for an empty search."""

from bisect import bisect_left, insort_right
from types import MappingProxyType


class ExplodingMapping(dict):
    def __len__(self):
        print("mapping length")
        raise RuntimeError("mapping length")

    def __getitem__(self, index):
        print("mapping item", index)
        raise RuntimeError("mapping item")


class PythonDict(dict):
    pass


class Readable:
    def __getitem__(self, index):
        print("sequence item", index)
        return index

    def insert(self, index, value):
        print("sequence insert", index, value)


class ExplodingSequence(Readable):
    def __len__(self):
        print("sequence length")
        raise RuntimeError("sequence length")


class LengthOnly:
    def __len__(self):
        print("length without item slot")
        return 0


class InstallsItem:
    def __len__(self):
        print("length installs item slot")
        InstallsItem.__getitem__ = Readable.__getitem__
        return 1


def observe(label, obj, hi):
    print(label, hi)
    try:
        print(bisect_left(obj, 1, hi=hi))
    except Exception as error:
        print(type(error).__name__, error)


proxy = MappingProxyType(ExplodingMapping({0: 1}))
for label, obj in (
    ("plain dict", {0: 1}),
    ("mapping proxy", proxy),
    ("Python dict subclass", PythonDict({0: 1})),
    ("length-only", LengthOnly()),
    ("item-only", Readable()),
    ("real sequence length failure", ExplodingSequence()),
    ("exact list", [1]),
    ("exact tuple", (1,)),
    ("range", range(1, 2)),
    ("bytes", b"\x01"),
    ("bytearray", bytearray(b"\x01")),
    ("memoryview", memoryview(b"\x01")),
):
    for hi in (None, -2, 0, 1):
        observe(label, obj, hi)

observe("length installs item", InstallsItem(), None)
print("str", bisect_left("abc", "b"), bisect_left("abc", "c", hi=2))


def trace_key(value):
    print("insort key", value)
    return value


for obj in (proxy, Readable()):
    try:
        print(insort_right(obj, 1, hi=0, key=trace_key))
    except Exception as error:
        print(type(error).__name__, error)
