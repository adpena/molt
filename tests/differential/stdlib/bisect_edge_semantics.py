"""Purpose: differential coverage for bisect edge semantics and error paths."""

import _bisect
import bisect
import sys


class Seq:
    def __init__(self, values):
        self.values = list(values)

    def __len__(self):
        return len(self.values)

    def __getitem__(self, idx):
        return self.values[idx]

    def insert(self, idx, value):
        self.values.insert(idx, value)


class IndexTwo:
    def __index__(self):
        return 2


class IndexBad:
    def __index__(self):
        return 1.25


seq = Seq([1, 3, 5])
print(bisect.bisect_left(seq, 4))
print(bisect.bisect_right(seq, 4, 0, IndexTwo()))
print(bisect.bisect_left([1], 1, 5))
print(bisect.bisect_right([1, 2, 3], 2, 2, 1))

try:
    bisect.bisect_left([1, 2, 3], 2, 0, IndexBad())
except Exception as exc:
    print(type(exc).__name__, exc)

try:
    bisect.bisect_left([1, 2, 3], 2, 0, 4)
except Exception as exc:
    print(type(exc).__name__, exc)

try:
    bisect.bisect_left([{"v": 1}], 1, key=lambda item: item["missing"])
except Exception as exc:
    print(type(exc).__name__, exc)

seq2 = Seq([{"v": 1}, {"v": 3}])
bisect.insort_left(seq2, {"v": 2}, key=lambda item: item["v"])
print([item["v"] for item in seq2.values])

seq3 = Seq([{"v": 1}, {"v": 2}, {"v": 2}, {"v": 3}])
bisect.insort_right(seq3, {"v": 2}, key=lambda item: item["v"])
print([item["v"] for item in seq3.values])

print(bisect.bisect_left is _bisect.bisect_left)
print(bisect.bisect is _bisect.bisect_right)
print(bisect.insort_left is _bisect.insort_left)
print(bisect.insort is _bisect.insort_right)


class Readable:
    def __getitem__(self, index):
        print("get", index)
        return index

    def insert(self, index, value):
        print("insert", index, value)


class TracedSequence(Readable):
    def __len__(self):
        print("len")
        return 8


class TracedBound:
    def __index__(self):
        print("index")
        return 4


def traced_key(value):
    print("key", value)
    return value


print(bisect.bisect_left(Readable(), 3, hi=TracedBound()))
print(bisect.bisect_right(TracedSequence(), 3, hi=-1))
print(bisect.bisect_right(TracedSequence(), 3, hi=-2))
bisect.insort_right(TracedSequence(), 3, hi=None, key=traced_key)
try:
    bisect.insort_left(TracedSequence(), 3, lo=-1, hi=TracedBound(), key=traced_key)
except ValueError as exc:
    print(type(exc).__name__, exc)

class WideReadable:
    def __getitem__(self, index):
        print("native-width read", index == sys.maxsize - 1)
        return 1

    def insert(self, index, value):
        print("native-width insert", index == sys.maxsize - 1, value)


wide = WideReadable()
print(
    "native-width result",
    bisect.bisect_left(wide, 0, sys.maxsize - 1, sys.maxsize) == sys.maxsize - 1,
)
bisect.insort_left(wide, 0, sys.maxsize - 1, sys.maxsize)
try:
    bisect.bisect_right(wide, 0, hi=sys.maxsize + 1)
except OverflowError as exc:
    print(type(exc).__name__, exc)


class BadTruth:
    def __bool__(self):
        print("truth")
        raise RuntimeError("comparison truth failed")


class CustomComparison:
    def __lt__(self, other):
        print("compare", other)
        return BadTruth()


try:
    bisect.bisect_right(TracedSequence(), CustomComparison())
except RuntimeError as exc:
    print(type(exc).__name__, exc)
