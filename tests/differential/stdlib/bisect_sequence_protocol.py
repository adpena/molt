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


# Which class shapes have the sequence slots. `ExceptionGroup` asks
# `PySequence_Check`, `bisect` with `hi` reads an item, without it the length.
import bisect
import contextvars
import types
from collections import OrderedDict, defaultdict, deque
from collections.abc import MutableSequence


def one_item(self, index):
    return (7,)[index]


class Reads:
    __getitem__ = one_item


class Wrapped:
    __getitem__ = tuple.__getitem__


def shape(name, *bases, **namespace):
    return type(name, bases, namespace)


SHAPES = [
    deque,
    shape("DequeSubclass", deque),
    shape("DequeMixin", deque, MutableSequence),
    shape("DequeOwn", deque, __getitem__=one_item),
    shape("DequeTuple", deque, __getitem__=tuple.__getitem__),
    shape("DictSubclass", dict),
    shape("DictReads", dict, Reads),
    shape("DictWrapped", dict, Wrapped),
    shape("WrappedDict", Wrapped, dict),
    shape("DictCopy", dict, __getitem__=tuple.__getitem__),
    Wrapped,
    shape("WrappedSubclass", Wrapped),
    shape("WrappedReads", Wrapped, Reads),
    shape("ReadsWrapped", Reads, Wrapped),
    shape("ReadsCopy", Reads, __getitem__=tuple.__getitem__),
    shape("DictMethod", __getitem__=dict.__getitem__),
    shape("DequeWrapper", __getitem__=deque.__getitem__),
    shape("ListCopy", list, __getitem__=tuple.__getitem__),
    shape("ListWrapped", list, Wrapped),
    shape("NoneItem", __getitem__=None),
    shape("ListNone", list, __getitem__=None),
    OrderedDict,
    shape("OrderedSubclass", OrderedDict),
    defaultdict,
    shape("DefaultSubclass", defaultdict),
    set,
    shape("SetReads", set, Reads),
    object,
    Reads,
    shape("Attributes", __getitem__=object.__getattribute__),
    shape("TupleSubclass", tuple),
    contextvars.Context,
]


def show(name, label, read):
    try:
        value = read()
    except Exception as error:
        value = f"{type(error).__name__}: {error}"
    print(name, label, value)


def protocols(name, value):
    show(name, "group", lambda: ExceptionGroup("g", value))
    show(name, "item", lambda: bisect.bisect_left(value, 7, 0, 1))
    show(name, "length", lambda: bisect.bisect_left(value, 7))


for cls in SHAPES:
    protocols(cls.__name__, cls())
    show(cls.__name__, "iter", lambda: type(iter(cls())).__name__)
print(bisect.bisect(deque([1, 2, 3]), 2), bisect.bisect(shape("Sub", deque)([1, 2, 3]), 2))
print(ExceptionGroup("g", shape("Mixed", deque, MutableSequence)([ValueError(1)])))


class Alias(types.GenericAlias, Reads):
    pass


class PlainAlias(types.GenericAlias):
    pass


for value in (types.GenericAlias(list, (int,)), PlainAlias(list, (int,)), int | str):
    protocols(type(value).__name__, value)
show("Alias", "item", lambda: bisect.bisect_left(Alias(list, (int,)), 7, 0, 1))
# A wrapper of another name is a method here. This one never ends an iteration.
Times = shape("Times", int, __getitem__=int.__mul__)
show("Times", "item", lambda: bisect.bisect_left(Times(3), 7, 0, 1))
print(6 in Times(3))
