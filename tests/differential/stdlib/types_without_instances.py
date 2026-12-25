"""A builtin type with no `__new__` refuses instances, with CPython's text.

CPython derives the flag when it readies a static type: the base is `object`
and the type has no `tp_new`. Each row gives the flag, whether the type has its
own `__new__`, and the texts of `object.__new__(cls)` and of `cls()` where the
type or a base has the flag.
"""

import _io
import codecs
import collections
import contextvars
import functools
import io
import itertools
import operator
import sys
import types
import typing
import weakref

DISALLOW_INSTANTIATION = 1 << 7


class Slotted:
    __slots__ = ("field",)


class Plain:
    def method(self):
        return self

    def __call__(self):
        return None


class Sequence:
    def __getitem__(self, index):
        raise IndexError


def generate():
    yield


async def generate_async():
    yield


async def suspend():
    return None


def frame_locals():
    local = sys._getframe()
    return local.f_locals


def raised():
    try:
        raise ValueError
    except ValueError as error:
        return error.__traceback__


def variadic(*values: int):
    return values


plain = Plain()
coroutine = suspend()
wrapper = coroutine.__await__()
agen = generate_async()
asend = agen.asend(None)
athrow = agen.athrow(ValueError)
context = contextvars.Context()
variable = contextvars.ContextVar("variable")
token = context.run(variable.set, 1)
ordered = collections.OrderedDict(a=1)
mapping = {"a": 1}
trace = raised()

VALUES = [
    # Constants and values.
    None,
    NotImplemented,
    Ellipsis,
    object(),
    1,
    1.0,
    1j,
    True,
    "a",
    b"a",
    bytearray(),
    memoryview(b"a"),
    [],
    (),
    mapping,
    set(),
    frozenset(),
    range(1),
    slice(1),
    # Views and iterators.
    mapping.keys(),
    mapping.values(),
    mapping.items(),
    iter(mapping),
    iter(mapping.values()),
    iter(mapping.items()),
    reversed(mapping),
    reversed(mapping.values()),
    reversed(mapping.items()),
    iter([]),
    reversed([]),
    iter(()),
    iter("a"),
    iter("\u4e00"),
    iter(b"a"),
    iter(bytearray()),
    iter(range(1)),
    iter(range(1 << 70)),
    iter(set()),
    iter(Sequence()),
    iter(plain, None),
    enumerate([]),
    reversed(()),
    zip(),
    map(str, []),
    filter(None, []),
    ordered,
    ordered.keys(),
    ordered.values(),
    ordered.items(),
    iter(ordered),
    collections.deque(),
    iter(collections.deque()),
    reversed(collections.deque()),
    collections.defaultdict(),
    # Functions, descriptors and frames.
    generate,
    generate(),
    coroutine,
    wrapper,
    agen,
    asend,
    athrow,
    len,
    [].append,
    plain.method,
    str.join,
    str.__add__,
    "a".__add__,
    dict.__dict__["fromkeys"],
    Plain.__dict__,
    Slotted.field,
    types.FunctionType.__code__,
    types.FunctionType.__closure__,
    generate.__code__,
    trace,
    trace.tb_frame,
    frame_locals(),
    types.CellType(),
    types,
    types.SimpleNamespace(),
    super(Plain, plain),
    classmethod(generate),
    staticmethod(generate),
    property(),
    list[int],
    int | str,
    weakref.ref(Plain),
    weakref.proxy(Slotted),
    weakref.proxy(io.BytesIO()),
    codecs.charmap_build("".join(map(chr, range(256)))),
    # Library types that the runtime makes.
    context,
    variable,
    token,
    token.old_value,
    iter(context),
    iter(context.values()),
    iter(context.items()),
    functools.cmp_to_key(generate),
    functools.cmp_to_key(generate)(1),
    functools.partial(generate),
    functools.lru_cache(generate),
    operator.itemgetter(0),
    operator.attrgetter("a"),
    operator.methodcaller("a"),
    itertools.count(),
    itertools.chain(),
    itertools.repeat(1),
    typing.TypeVar("T"),
    typing.ParamSpec("P"),
    typing.TypeVarTuple("Ts"),
    getattr(typing, "NoDefault", None),
    sys.flags,
    sys.version_info,
    sys.float_info,
]

TYPES = [
    type,
    _io._IOBase,
    _io._RawIOBase,
    _io._BufferedIOBase,
    _io._TextIOBase,
    io.FileIO,
    io.BufferedReader,
    io.BufferedWriter,
    io.BufferedRandom,
    io.TextIOWrapper,
    io.BytesIO,
    io.StringIO,
    BaseException,
    Exception,
    BaseExceptionGroup,
    ExceptionGroup,
    ValueError,
    OSError,
    StopIteration,
    typing.TypeAliasType,
    getattr(types, "CapsuleType", None),
    getattr(types, "LazyImportType", None),
    getattr(types, "FrameLocalsProxyType", None),
]


def outcome(call, *args):
    try:
        return "made " + type(call(*args)).__name__
    except Exception as error:
        return f"{type(error).__name__}: {error}"


seen = []
for cls in [type(value) for value in VALUES] + TYPES:
    if cls is None or cls in seen:
        continue
    seen.append(cls)
    refuses = any(base.__flags__ & DISALLOW_INSTANTIATION for base in cls.__mro__)
    print(
        f"{cls.__module__}.{cls.__qualname__}",
        bool(cls.__flags__ & DISALLOW_INSTANTIATION),
        "__new__" in cls.__dict__,
        outcome(object.__new__, cls),
        outcome(cls) if refuses else "-",
        outcome(lambda: cls(1, a=2)) if refuses else "-",
        sep=" | ",
    )

# A type that has its own `__new__` is made through it, or refused by it.
Traceback = types.TracebackType
frame = trace.tb_frame
print(outcome(Traceback.__new__, Traceback, None, frame, 1, 2))
print(outcome(Traceback, None, None, 1, 2))
print(outcome(Traceback, 1, frame, 1, 2))
print(Traceback(trace, frame, 3, 4).tb_next is trace)
print(outcome(int.__new__, bool))
print(outcome(bool.__new__, bool, 1), bool.__new__(bool, 1))
print(outcome(bool.__new__, int))
print(range.__new__(range, 1, 4), slice.__new__(slice, 2))
print(list(enumerate.__new__(enumerate, "ab", start=3)))
print(list(zip.__new__(zip, "ab", "cd", strict=True)))
print(list(map.__new__(map, str, [1])), list(filter.__new__(filter, None, [0, 1])))
print(list(reversed.__new__(reversed, [1, 2])))
print(type(None).__new__(type(None)), type(...).__new__(type(...)))
print(outcome(range.__new__), outcome(range.__new__, 1), outcome(range.__new__, int), sep=" | ")

asend.close()
athrow.close()
wrapper.close()
