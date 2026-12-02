"""Actual _bisect argument admission and callback order."""
import bisect
import itertools
import sys
from types import MappingProxyType


class Failure(Exception):
    pass


def cases(minor):
    for operation, lo, hi, key, seq in itertools.product(
        ("left", "right", "insert-left", "insert-right"),
        ("plain", "negative", "bad"), ("default", "minus-one", "minus-two", "index", "overflow", "empty"),
        ("none", "log", "fail"),
        ("full", "noindex", "item-only", "mapping", "proxy", "python-dict",
         "installs-item", "removes-item", "failing-length")
    ):
        yield dict(minor=minor, operation=operation, lo=lo, hi=hi, key=key, seq=seq)


def observe(row):
    events = []
    failure = Failure("callback")

    class Bound:
        def __init__(self, label, result):
            self.label = label
            self.result = result

        def __index__(self):
            events.append(["index", self.label])
            return self.result

    class Length:
        def __len__(self):
            events.append(["len"])
            return 5

        def insert(self, index, item):
            events.append(["insert", index, item])
            return 999

    class Sequence(Length):
        def __getitem__(self, index):
            events.append(["get", index])
            return (1, 3, 3, 4, 7)[index]

    class ItemOnly:
        __getitem__ = Sequence.__getitem__
        insert = Length.insert

    class PythonDict(dict):
        __len__ = Length.__len__
        __getitem__ = Sequence.__getitem__
        insert = Length.insert

    class InstallsItem:
        insert = Length.insert

        def __len__(self):
            events.append(["len"])
            InstallsItem.__getitem__ = Sequence.__getitem__
            return 5

    class RemovesItem:
        __getitem__ = Sequence.__getitem__
        insert = Length.insert

        def __len__(self):
            events.append(["len"])
            del RemovesItem.__getitem__
            return 5

    class FailingLength(Sequence):
        def __len__(self):
            events.append(["len"])
            raise failure

    def key(value):
        events.append(["key", value])
        if row["key"] == "fail":
            raise failure
        return value

    lo = {"plain": 0, "negative": Bound("lo", -1), "bad": Bound("lo", "bad")}[row["lo"]]
    hi = {"default": None, "minus-one": -1, "minus-two": -2, "index": Bound("hi", 4),
          "overflow": Bound("hi", sys.maxsize + 1), "empty": 0}[row["hi"]]
    opts = {"key": None if row["key"] == "none" else key}
    constructor = {
        "full": Sequence, "noindex": Length, "item-only": ItemOnly,
        "mapping": dict, "proxy": lambda: MappingProxyType(PythonDict()),
        "python-dict": PythonDict, "installs-item": InstallsItem,
        "removes-item": RemovesItem, "failing-length": FailingLength,
    }[row["seq"]]
    seq = constructor()
    function = {"left": bisect.bisect_left, "right": bisect.bisect_right,
                "insert-left": bisect.insort_left, "insert-right": bisect.insort_right}[row["operation"]]
    try:
        got = function(seq, 3, lo, hi, **opts)
    except (Failure, ValueError, TypeError, IndexError, OverflowError) as exc:
        outcome = ["raise", type(exc).__name__, exc is failure]
    else:
        outcome = ["return", got]
    return [events, outcome]


if __name__ == "__main__":
    import json
    print(json.dumps([observe(x) for x in cases(sys.version_info.minor)]))
