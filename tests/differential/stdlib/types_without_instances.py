"""A builtin type with no `__new__` refuses instances, with CPython's text.

CPython derives the flag when it readies a static type: the base is `object`
and the type has no `tp_new`. Each row gives the flag, whether the type has its
own `__new__`, and the texts of `object.__new__(cls)` and of `cls()` where the
type or a base has the flag. The last rows ask which constructor makes a class
after each write or delete of `__new__`.
"""

import _ast
import _io
import builtins
import codecs
import collections
import contextvars
import functools
import io
import itertools
import operator
import os
import pickle
import sys
import time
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
print(
    outcome(range.__new__),
    outcome(range.__new__, 1),
    outcome(range.__new__, int),
    sep=" | ",
)

asend.close()
athrow.close()
wrapper.close()


def attempt(label, call):
    try:
        value = repr(call())
    except Exception as error:
        value = f"{type(error).__name__}: {error}"
    print(label, value, sep=" | ")


# Wrong argument counts and keywords, both ways into the constructor.
CALLS = [
    ((), {}),
    ((1,), {}),
    ((1, 2, 3, 4, 5, 6, 7), {}),
    ((), {"unknown": 1}),
]
for cls in [
    bool,
    range,
    slice,
    enumerate,
    zip,
    map,
    filter,
    reversed,
    super,
    classmethod,
    staticmethod,
    type(None),
    type(...),
    type(NotImplemented),
    types.CellType,
    types.MethodType,
    types.MappingProxyType,
    types.TracebackType,
]:
    for args, kwargs in CALLS:
        print(
            cls.__name__,
            len(args),
            outcome(lambda: cls(*args, **kwargs)),
            outcome(lambda: cls.__new__(cls, *args, **kwargs)),
            sep=" | ",
        )


# The types that only a later release has.
Frozen = getattr(builtins, "frozendict", None)
if Frozen is not None:
    print(Frozen.__new__(Frozen, a=1), outcome(object.__new__, Frozen))
    print(outcome(Frozen, 1), outcome(Frozen.__new__, dict))
    print(type(Frozen.__new__(type("FrozenChild", (Frozen,), {}), a=1)).__name__)
Sentinel = getattr(builtins, "sentinel", None)
if Sentinel is not None:
    print(repr(Sentinel("MARK")), outcome(object.__new__, Sentinel))
    print(outcome(Sentinel), outcome(Sentinel, 1), outcome(Sentinel.__new__, int))


# A user subclass is made by the nearest `__new__` that is native.
class IntChild(int):
    pass


class IntMaker(int):
    def __new__(cls, *args):
        return super().__new__(cls, 7)


class DictChild(dict):
    pass


class PropertyChild(property):
    pass


class NamespaceChild(types.SimpleNamespace):
    pass


class NamespaceMaker(types.SimpleNamespace):
    def __new__(cls):
        return super().__new__(cls)


# A call still runs the native `__new__` that this class inherits.
class NamespaceReset(types.SimpleNamespace):
    __new__ = object.__new__


class NodeChild(_ast.Pass):
    pass


for cls in [
    Plain,
    Slotted,
    IntChild,
    IntMaker,
    DictChild,
    PropertyChild,
    NamespaceChild,
    NamespaceMaker,
    NamespaceReset,
    _ast.Pass,
    NodeChild,
]:
    print(cls.__name__, outcome(object.__new__, cls), outcome(cls), sep=" | ")
print(int.__new__(IntChild, 3), int.__new__(IntMaker, 3), IntMaker(3))
print(outcome(int.__new__, DictChild), outcome(dict.__new__, IntMaker), sep=" | ")
print(outcome(object.__new__, Plain, 1), outcome(Plain, 1), sep=" | ")


# `super.__new__` reads no argument and runs no initializer.
class Middle(Plain):
    def method(self):
        return "middle"


middle = Middle()
unbound = super.__new__(super, 1, 2, 3, unknown=4)
print(unbound.__thisclass__, unbound.__self__, unbound.__self_class__)
print(repr(unbound))
attempt("super attribute", lambda: unbound.method)
print(unbound.__init__(Middle, middle), unbound.__thisclass__ is Middle)
print(unbound.method() is middle, unbound.__self__ is middle)
attempt("super init 3", lambda: unbound.__init__(1, 2, 3))
attempt("super init keyword", lambda: unbound.__init__(Middle, unknown=1))
attempt("super init type", lambda: unbound.__init__(1, 2))
attempt("super init object", lambda: unbound.__init__(Middle, plain))
attempt("super new", lambda: super.__new__(int))


# Each builtin exception has the `__new__` that CPython gives it.
class ErrorChild(OSError):
    pass


class ErrorMaker(OSError):
    def __new__(cls, *args):
        return super().__new__(cls, *args)


class ErrorStarter(OSError):
    def __init__(self, *args, **kwargs):
        self.options = kwargs


class ValueChild(ValueError):
    pass


class GroupChild(ExceptionGroup):
    pass


for cls in [
    Exception,
    ValueError,
    OSError,
    FileNotFoundError,
    BlockingIOError,
    MemoryError,
    BaseExceptionGroup,
    ExceptionGroup,
    StopIteration,
    SystemExit,
    ImportError,
    AttributeError,
    NameError,
    KeyError,
    SyntaxError,
    UnicodeDecodeError,
    ErrorChild,
    ErrorMaker,
    ErrorStarter,
    ValueChild,
    GroupChild,
]:
    print(
        cls.__name__,
        "__new__" in cls.__dict__,
        outcome(BaseException.__new__, cls),
        outcome(Exception.__new__, cls),
        outcome(OSError.__new__, cls),
        outcome(cls.__new__, cls),
        sep=" | ",
    )
print(OSError.__new__(OSError, 2, "text").errno, OSError(2, "text"))
print(type(OSError.__new__(OSError, 2, "text")).__name__)
attempt("OSError keyword", lambda: OSError(2, unknown=1))
attempt("OSError new keyword", lambda: OSError.__new__(OSError, unknown=1))
attempt("OSError child keyword", lambda: ErrorChild(unknown=1))
starter = ErrorStarter(2, "text", unknown=1)
print(starter.args, starter.errno, starter.options)
attempt("ValueError keyword", lambda: ValueError(unknown=1))
print(repr(ValueError.__new__(ValueError, 1, unknown=2)))
attempt("BaseException new", lambda: BaseException.__new__())
attempt("BaseException new 1", lambda: BaseException.__new__(1))
attempt("BaseException new int", lambda: BaseException.__new__(int))
attempt("group new", lambda: BaseExceptionGroup.__new__(BaseExceptionGroup))
attempt(
    "group", lambda: BaseExceptionGroup.__new__(BaseExceptionGroup, "g", [ValueError()])
)


# `__new__` of an exception stores its arguments; `__init__` fills the members.
def members(error, names):
    return error.args, [getattr(error, name) for name in names]


class MemoryChild(MemoryError):
    pass


class ErrorBoth(OSError):
    def __new__(cls, *args, **kwargs):
        return super().__new__(cls, *args)

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)


class ErrorNew(OSError):
    def __new__(cls, *args, **kwargs):
        return super().__new__(cls, *args)


class ErrorInit(OSError):
    def __init__(self, *args, **kwargs):
        print("  before", members(self, ["errno", "strerror", "filename"]))
        super().__init__(*args, **kwargs)


class StopInit(StopIteration):
    def __init__(self, *args):
        print("  before", members(self, ["value"]))
        super().__init__(*args)


for cls, args, names in [
    (StopIteration, (1,), ["value"]),
    (SystemExit, (1,), ["code"]),
    (ImportError, ("m",), ["msg", "name", "path"]),
    (NameError, ("m",), ["name"]),
    (AttributeError, ("m",), ["name", "obj"]),
    (SyntaxError, ("m", ("f", 1, 2, "t")), ["msg", "filename", "lineno", "text"]),
    (UnicodeDecodeError, ("utf-8", b"x", 0, 1, "why"), ["encoding", "start", "end"]),
    (UnicodeTranslateError, ("x", 0, 1, "why"), ["object", "start", "reason"]),
    (OSError, (2, "text", "file"), ["errno", "strerror", "filename"]),
    (ErrorBoth, (2, "text", "file"), ["errno", "strerror", "filename"]),
    (ErrorStarter, (2, "text", "file"), ["errno", "strerror", "filename"]),
    (MemoryError, ("m",), []),
    (MemoryChild, ("m",), []),
    (KeyError, ("m",), []),
]:
    error = cls.__new__(cls, *args)
    print(cls.__name__, members(error, names), repr(str(error)), repr(error))
    # The builtin initializer of the class, also where the class has its own.
    base = OSError if isinstance(error, OSError) else cls
    print("  after", base.__init__(error, *args), members(error, names), str(error))
print(StopInit(5).value)
error = ErrorInit(2, "text")
print(members(error, ["errno", "strerror", "filename"]), error)
print(OSError.__init__(error, 3, "other", "file"), error.errno, error.filename)
print(OSError.__init__(error), members(error, ["errno", "strerror", "filename"]))
attempt("ErrorInit keyword", lambda: ErrorInit(2, "text", unknown=1))
attempt("ErrorBoth keyword", lambda: ErrorBoth(2, "text", unknown=1))
attempt("ErrorNew keyword", lambda: ErrorNew(2, "text", unknown=1))
error = OSError(2, "text")
print(error.__init__(3, "other"), members(error, ["errno", "strerror"]))
print(BaseException.__init__(error, 9), members(error, ["errno", "strerror"]))


# One rule reads the keywords of a builtin `__init__`: the initializer that the
# call reaches decides, not the layout of the class.
class ExitBase(SystemExit):
    __init__ = BaseException.__init__


class AttributeBase(AttributeError):
    __init__ = BaseException.__init__


class ErrorBase(OSError):
    __init__ = BaseException.__init__


class AttributeBoth(AttributeError):
    def __new__(cls, *args, **kwargs):
        return super().__new__(cls, *args)

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)


print(members(ExitBase(1), ["code"]), members(SystemExit(1), ["code"]))
print(members(AttributeBase("m"), ["name"]))
attempt("AttributeBase keyword", lambda: AttributeBase("m", name="n"))
error = ErrorBase(2, "text")
print(members(error, ["errno", "strerror"]), error)
print(members(AttributeBoth("m", name="n"), ["name", "obj"]))
attempt("AttributeBoth keyword", lambda: AttributeBoth("m", unknown=1))
error = OSError(2, "text")
print(error.__init__(3, "other", unknown=1), members(error, ["errno", "strerror"]))
error = AttributeError("m", name="n")
attempt("Base init keyword", lambda: BaseException.__init__(error, name="o"))
print(members(error, ["name"]))
attempt("Value init keyword", lambda: ValueError(1).__init__(2, unknown=1))


# The best base gives the body, not the first builtin class of the MRO.
class Middle(Exception):
    pass


class Mixed(Middle, MemoryError):
    pass


class MixedError(Middle, OSError):
    pass


for cls in [Mixed, MixedError]:
    print(cls.__name__, cls.__base__.__name__)
    for maker in [Exception, MemoryError, OSError, Middle, cls]:
        attempt(f"  {maker.__name__}", lambda: repr(maker.__new__(cls, 1)))


# `object.__new__` makes the stream wrappers; their `__init__` opens them.
def layers(raw):
    return [
        (io.BufferedReader, raw),
        (io.BufferedWriter, raw),
        (io.BufferedRandom, raw),
        (io.TextIOWrapper, raw),
    ]


for cls, raw in layers(io.BytesIO(b"first")):
    stream = object.__new__(cls)
    print(cls.__name__, "__new__" in cls.__dict__, type(stream) is cls)
    attempt("  flush", stream.flush)
    attempt("  closed", lambda: stream.closed)
    attempt("  read", lambda: stream.read())
    attempt("  no argument", stream.__init__)
    attempt("  start", lambda: stream.__init__(raw))
    attempt("  again", lambda: stream.__init__(io.BytesIO(b"second")))
    attempt("  use", lambda: stream.read())
    attempt("  mode", lambda: stream.mode)
    attempt("  detach", lambda: type(stream.detach()).__name__)
    attempt("  detached", lambda: stream.closed)
attempt("buffer size", lambda: io.BufferedReader(io.BytesIO(), 0))
attempt("text keyword", lambda: io.TextIOWrapper(io.BytesIO(), unknown=1))
attempt("text newline", lambda: io.TextIOWrapper(io.BytesIO(), newline="x"))


# A second `__init__` clears the stream first, so no cycle of streams exists.
upper = io.BufferedRandom(io.BytesIO(b"zz"))
lower = io.BufferedRandom(upper)
attempt("cycle", lambda: upper.__init__(lower))
attempt("cycle read", upper.read)
reader = io.BufferedReader(io.BytesIO(b"zz"))
attempt("text cycle", lambda: reader.__init__(io.TextIOWrapper(reader)))
attempt("text cycle read", reader.read)
for cls in [io.BufferedReader, io.BufferedWriter, io.BufferedRandom]:
    stream = cls(io.BytesIO(b"zz"))
    attempt("own stream", lambda: stream.__init__(stream))
    attempt("own stream closed", lambda: stream.closed)


# A failed second `__init__` drops the old buffer and closes nothing.
for cls in [io.BufferedReader, io.BufferedWriter, io.BufferedRandom, io.TextIOWrapper]:
    raw = io.BytesIO(b"abc")
    below = io.BufferedRandom(raw) if cls is io.TextIOWrapper else raw
    stream = cls(below)
    if cls is io.TextIOWrapper:
        stream.write("X")
    elif cls is not io.BufferedReader:
        stream.write(b"X")
    attempt("failed again", lambda: stream.__init__(1))
    attempt("failed again flush", stream.flush)
    del stream
    print(raw.closed, raw.getvalue())


class Holder:
    @property
    def _handle(self):
        return io.BytesIO(b"text")


attempt("holder", lambda: io.TextIOWrapper(Holder()))
text = object.__new__(io.TextIOWrapper)
for name in ["encoding", "line_buffering", "write_through", "errors", "newlines"]:
    attempt(name, lambda: getattr(text, name))
attempt("writelines", lambda: object.__new__(io.BufferedRandom).writelines([]))


class TextChild(io.TextIOWrapper):
    pass


child = object.__new__(TextChild)
child.name_of_mine = 1
child.__init__(io.BytesIO(b"line\n"), encoding="utf-8")
print(child.read(), child.name_of_mine, type(child).__name__)


# The class that declares a method gives the text of a closed stream, and a
# buffered stream forwards its queries to the raw one.
STREAM_CALLS = [
    ("read",),
    ("read", 1.5),
    ("read", None),
    ("read1",),
    ("read1", None),
    ("readall",),
    ("readline",),
    ("readline", 1.5),
    ("readlines",),
    ("readinto", bytearray(1)),
    ("readinto1", bytearray(1)),
    ("readinto", 1),
    ("peek",),
    ("peek", None),
    ("write", b"x"),
    ("write", "x"),
    ("write", None),
    ("writelines", []),
    ("seek", 0),
    ("seek", 1.5),
    ("seek", 0, 1.5),
    ("seek", 0, 9),
    ("tell",),
    ("truncate",),
    ("truncate", 1.5),
    ("flush",),
    ("detach",),
    ("reconfigure",),
    ("fileno",),
    ("isatty",),
    ("readable",),
    ("writable",),
    ("seekable",),
    ("getvalue",),
    ("getbuffer",),
    ("__enter__",),
    ("__next__",),
    ("_checkClosed",),
    ("close",),
]


class RawChild(io.FileIO):
    pass


class RawTeller(io.FileIO):
    def tell(self):
        return 40

    def flush(self):
        print("raw flush")


class NameLoop(io.BufferedReader):
    @property
    def name(self):
        return [self]


class NameMissing(io.TextIOWrapper):
    @property
    def name(self):
        raise ValueError("no name")


class NameBroken(io.BufferedWriter):
    @property
    def name(self):
        raise KeyError("name")


class RawWriter(io.FileIO):
    def __init__(self, path):
        super().__init__(path, "w")


class NoName(io.FileIO):
    @property
    def name(self):
        return "fixed"


class ClosingSize:
    def __init__(self, stream):
        self.stream = stream

    def __index__(self):
        self.stream.close()
        return 1


class CallingSize:
    def __init__(self, call):
        self.call = call

    def __index__(self):
        self.call()
        return 2


class LoggedFile(io.FileIO):
    """A raw stream that logs its calls and can call back into its owner."""

    log = []
    hook = None

    def _note(self, name, arguments):
        self.log.append((name, *arguments))
        if self.hook is not None and self.hook[0] == name:
            call, self.hook = self.hook[1], None
            call()

    def seek(self, *arguments):
        self._note("seek", arguments)
        return super().seek(*arguments)

    def tell(self):
        self._note("tell", ())
        return super().tell()

    def truncate(self, *arguments):
        self._note("truncate", arguments)
        return super().truncate(*arguments)

    def write(self, data):
        self._note("write", (bytes(data),))
        return super().write(data)

    def close(self):
        self._note("close", ())
        super().close()


class NoStart(io.BytesIO):
    def __init__(self):
        pass


def content(path):
    with open(path, "rb") as stream:
        return stream.read()


def failure(label, call):
    try:
        call()
    except OSError as error:
        print(label, type(error).__name__, error.args, error.filename, error)


class Closer:
    def __init__(self, stream):
        self.stream = stream

    def __repr__(self):
        self.stream.close()
        return "Closer"


class Scratch:
    """An empty directory that ends with the block."""

    def __enter__(self):
        self.path = os.path.abspath(f"_molt_types_{time.time_ns()}")
        os.mkdir(self.path)
        return self.path

    def __exit__(self, *error):
        for name in os.listdir(self.path):
            os.unlink(os.path.join(self.path, name))
        os.rmdir(self.path)


home = os.getcwd()
with Scratch() as directory:
    os.chdir(directory)
    with open("file", "wb") as stream:
        stream.write(b"ab\ncd\n")
    STREAMS = {
        "FileIO": lambda: io.FileIO("file", "r+"),
        "FileIO child": lambda: RawChild("file"),
        "BufferedReader": lambda: open("file", "rb"),
        "BufferedReader made": lambda: io.BufferedReader(io.FileIO("file")),
        "BufferedReader memory": lambda: io.BufferedReader(io.BytesIO(b"ab")),
        "BufferedReader child": lambda: io.BufferedReader(RawTeller("file")),
        "BufferedWriter": lambda: open("file", "ab"),
        "BufferedWriter memory": lambda: io.BufferedWriter(io.BytesIO(b"ab")),
        "BufferedRandom": lambda: open("file", "r+b"),
        "BufferedRandom memory": lambda: io.BufferedRandom(io.BytesIO(b"ab")),
        "TextIOWrapper": lambda: open("file", encoding="utf-8"),
        "TextIOWrapper writer": lambda: open("file", "a", encoding="utf-8"),
        "TextIOWrapper memory": lambda: io.TextIOWrapper(
            io.BytesIO(), encoding="utf-8"
        ),
        "BytesIO": lambda: io.BytesIO(b"ab"),
        "StringIO": lambda: io.StringIO("ab"),
    }
    for label, make in STREAMS.items():
        stream = make()
        stream.close()
        for name, *arguments in STREAM_CALLS:
            if hasattr(type(stream), name):
                attempt(
                    f"closed {label} {name}{tuple(arguments)}",
                    lambda: getattr(stream, name)(*arguments),
                )
        attempt(f"closed {label} iter", lambda: iter(stream) is stream)
        attempt(f"closed {label} raw flush", lambda: stream.raw.flush())
        for name in ["closed", "newlines", "line_buffering", "encoding", "errors"]:
            if hasattr(type(stream), name):
                attempt(f"closed {label} .{name}", lambda: getattr(stream, name))
    for cls in [
        io.BufferedReader,
        io.BufferedWriter,
        io.BufferedRandom,
        io.TextIOWrapper,
    ]:
        for label in ["FileIO", "BytesIO", "BufferedRandom"]:
            stream = STREAMS[label]()
            stream.close()
            attempt(f"{cls.__name__} over closed {label}", lambda: cls(stream))
    # The raw stream closes below a reader that still holds bytes.
    stream = open("file", "rb")
    stream.read(1)
    stream.raw.close()
    attempt("read past the closed raw stream", lambda: stream.read(9))
    attempt("read the rest", lambda: stream.read(5))
    attempt("read after it", lambda: stream.read(1))
    stream = open("file", "ab")
    stream.write(b"x")
    stream.raw.close()
    attempt("flush to the closed raw stream", lambda: stream.flush())
    attempt("tell of it", lambda: stream.tell())
    stream = io.BufferedReader(RawTeller("file"))
    attempt("flush of an open reader", lambda: stream.flush())
    stream.close()

    # The streams render their name, mode and encoding, as attributes.
    for mode in ["r", "w", "a", "r+", "w+", "a+", "x", "x+"]:
        path = "file" if "x" not in mode else "new" + mode
        stream = io.FileIO(path, mode)
        print("mode", mode, repr(stream), stream.mode)
        stream.close()
        print("mode", mode, repr(stream))
    for mode in ["rb", "ab", "r+b", "w+b"]:
        stream = open("file", mode)
        print("buffered", mode, repr(stream), stream.raw, stream.mode)
        stream.close()
        print("buffered", mode, repr(stream), stream.raw)
    for mode in ["r", "a", "r+", "w+"]:
        stream = open("file", mode, encoding="UTF8")
        print("text", mode, repr(stream), stream.buffer, stream.buffer.raw)
        stream.close()
        print("text", mode, repr(stream), stream.buffer)
        with open("file", mode, encoding="utf-8") as stream:
            print("text", mode, "detached", stream.detach(), repr(stream))
            stream.__init__(io.BytesIO(), encoding="latin-1")
            print("text", mode, "made again", repr(stream))
    for label in ["BytesIO", "StringIO"]:
        stream = STREAMS[label]()
        print(
            label,
            repr(stream) == object.__repr__(stream),
            repr(stream).split(" at ")[0],
        )
    descriptor = os.open("file", os.O_RDONLY)
    stream = io.FileIO(descriptor, closefd=False)
    del stream.name
    print("no name", repr(stream).replace(f"fd={descriptor} ", "fd=N "))
    stream.name = ["set", 1]
    print("own name", stream, f"{stream}")
    stream.name = stream
    attempt("name is the stream", lambda: stream)
    attempt("name is the stream, again", lambda: stream)
    stream.name = Closer(stream)
    attempt("name closes the stream", lambda: stream)
    attempt("name closed the stream", lambda: stream)
    os.close(descriptor)
    child = RawChild("file")
    print("child", repr(child), repr(io.BufferedReader(child)))
    child.close()
    print("child", repr(child))
    for cls in [io.BufferedReader, io.BufferedWriter, io.BufferedRandom]:
        stream = cls(io.BytesIO())
        print("memory", repr(stream))
        stream.detach()
        print("detached", repr(stream))
        print("uninitialized", repr(cls.__new__(cls)))
    attempt("uninitialized text", lambda: io.TextIOWrapper.__new__(io.TextIOWrapper))
    attempt("name loop", lambda: NameLoop(io.BytesIO()))
    attempt("name missing", lambda: NameMissing(io.BytesIO(), encoding="utf-8"))
    attempt("name broken", lambda: NameBroken(io.BytesIO()))
    stream = io.TextIOWrapper(io.BytesIO(), encoding="utf-8")
    stream.mode = 5
    print("own mode", stream)
    stream.mode = stream
    attempt("mode is the stream", lambda: stream)
    attempt("other receiver", lambda: io.FileIO.__repr__(io.BytesIO()))
    for cls in [
        io.IOBase,
        io.FileIO,
        io.BufferedReader,
        io.BufferedWriter,
        io.BufferedRandom,
        io.TextIOWrapper,
        io.BytesIO,
        io.StringIO,
    ]:
        print(cls.__name__, "__repr__" in cls.__dict__)

    # `FileIO.__new__` makes a closed stream, and `__init__` opens it.
    stream = RawWriter("made")
    print(stream.write(b"one"), stream.mode, stream.name, stream.close())
    print(content("made"))
    stream = io.FileIO.__new__(RawWriter, 1, 2, 3, x=4)
    print(stream.closed, stream.mode, stream.closefd, stream.__dict__, repr(stream))
    attempt("new read", stream.read)
    attempt("new close", stream.close)
    stream.__init__("made")
    print(stream.closed, stream.write(b"two"), stream.close(), content("made"))
    stream = io.FileIO("file")
    descriptor = stream.fileno()
    print(stream.__init__("made", "w"), stream.fileno() == descriptor, stream.mode)
    print(stream.write(b"three"), stream.tell(), stream.seek(0), stream.read())
    print(stream.__init__("made", "a"), stream.tell(), stream.mode, stream.name)
    attempt("mode of no type", lambda: stream.__init__("file", 5))
    print(stream.closed, stream.name)
    attempt("again missing", lambda: stream.__init__("no/file"))
    print(stream.closed, stream.mode, stream.name)
    for arguments in [
        ("made", "rt"),
        ("made", "rw"),
        ("made", ""),
        ("made", "r++"),
        ("made\0", "r"),
        ("made", "r\0"),
        ("made", "r", False),
        ("made", "r", True, lambda path, flags: -5),
        ("made", "r", True, lambda path, flags: "x"),
        ("made", "r", True, 5),
        (".",),
        (-1,),
        (None,),
    ]:
        attempt(f"again {arguments[:3]}", lambda: stream.__init__(*arguments))
        attempt("  first", lambda: io.FileIO(*arguments))
        print(stream.closed)
    stream.__init__("made")
    print(stream.closed, stream.read(), stream.close())
    attempt("no setter", lambda: NoName("made"))
    lower = io.FileIO("file")
    stream = io.BufferedReader(lower)
    print(stream.read(1), lower.__init__("made"), stream.read(2), stream.read())
    stream.close()

    # A stream closes no descriptor that it does not own.
    descriptor = os.open("file", os.O_RDONLY)
    stream = io.FileIO(descriptor, "r", False)
    stream.__init__("made")
    print(stream.closefd, os.read(descriptor, 2), stream.close(), os.close(descriptor))
    descriptor = os.open(".", os.O_RDONLY)
    for maker in [io.FileIO, open]:
        try:
            maker(descriptor)
        except IsADirectoryError as error:
            print(error.errno, error.filename == descriptor)
    os.close(descriptor)
    stream = io.FileIO("file")
    os.close(stream.fileno())
    for name in ["read", "tell", "close"]:
        attempt(f"dead {name}", getattr(stream, name))
    print(stream.closed)

    # `open` names the file in its errors, and reads its arguments first.
    attempt("mode None", lambda: io.FileIO("made", None))
    failure("missing", lambda: open("missing"))
    failure("missing bytes", lambda: open(b"missing"))
    failure("directory", lambda: open("."))
    failure("exists", lambda: open("made", "x"))
    failure("file as directory", lambda: open("made/below"))
    for arguments in [
        ("made", "rw"),
        ("made", "b"),
        ("made", "rr"),
        ("made", "q"),
        ("made", "rtb"),
        ("made", "r\0"),
        ("made", None),
        ("made", "r", 0),
        ("made", "r", 2**40),
        ("made", "rb", -1, "utf-8"),
        ("made", "rb", -1, None, "strict"),
        ("made", "rb", -1, None, None, "\n"),
        ("made", "rb", -1, 5),
        ("made", "r", -1, "utf-8", None, "bad"),
        ("made", "r", -1, "utf-8", None, None, False),
        ("made\0", "r"),
        (None, "q"),
        (-1, "r"),
        (1.5, "r"),
    ]:
        attempt(f"open {arguments}", lambda: open(*arguments))
    with open("made", "rb", -5) as stream:
        print(type(stream).__name__)
    opened = []

    def opener(path, flags):
        opened.append((path, flags & os.O_CLOEXEC != 0))
        opened.append(os.open(path, flags))
        os.set_inheritable(opened[-1], True)
        return opened[-1]

    with open("made", "rb", opener=opener) as stream:
        print(opened[0], stream.fileno() == opened[1], os.get_inheritable(opened[1]))

    # No call comes back into a buffered stream that is at work.
    INNER = [
        ("write", b"QQ"),
        ("writelines", [b"QQ"]),
        ("read", 1),
        ("read", 0),
        ("read1", 1),
        ("readinto", bytearray(1)),
        ("readline",),
        ("readlines",),
        ("__next__",),
        ("peek",),
        ("flush",),
        ("seek", 5),
        ("truncate", 1),
        ("close",),
        ("detach",),
        ("tell",),
    ]
    for mode in ["r+b", "wb"]:
        for name, *arguments in INNER if mode == "r+b" else INNER[:2] + INNER[-6:]:
            with open("made", "wb") as stream:
                stream.write(b"abcdef")
            stream = open("made", mode)
            method = getattr(stream, name)
            size = CallingSize(
                lambda: attempt(f"  inner {name}", lambda: method(*arguments))
            )
            print(mode, stream.truncate(size) is size, stream.closed, stream.close())
            print(content("made"))
    with open("made", "wb") as stream:
        stream.write(b"abcdef")
    stream = open("made", "r+b")
    attempt(
        "write", lambda: stream.truncate(CallingSize(lambda: stream.write(b"QQQQ")))
    )
    print(stream.closed, stream.read(), stream.close(), content("made"))

    # The calls that a buffered stream makes on its raw stream.
    raw = LoggedFile("made", "r+")
    stream = io.BufferedRandom(raw, 4)
    raw.log.clear()

    def logged(name, *arguments):
        attempt(f"{name}{arguments}", lambda: getattr(stream, name)(*arguments))
        print(raw.log)
        raw.log.clear()

    def read():
        print(stream.read(1))
        raw.log.clear()

    read()
    for name, *arguments in [
        ("seek", 3),
        ("seek", 0),
        ("seek", 2, 1),
        ("seek", -1, 1),
        ("tell",),
        ("seek", -1),
        ("tell",),
        ("seek", 1, 1),
        ("seek", 4, 1),
        ("seek", -1, 2),
        ("write", b"XY"),
        ("tell",),
        ("truncate",),
        ("seek", 0),
    ]:
        logged(name, *arguments)
    read()
    logged("truncate", 5)
    logged("truncate", -1)
    read()
    logged("flush")
    logged("tell")
    for outer, *arguments in [("seek", 9), ("truncate", 3), ("close",)]:
        for name, *given in INNER[:1] + INNER[2:4] + INNER[-6:]:
            method = getattr(stream, name)
            label = f"  inner {name}"
            raw.hook = (outer, lambda: attempt(label, lambda: method(*given)))
            logged(outer, *arguments)
            if stream.closed:
                raw = LoggedFile("made", "r+")
                stream = io.BufferedRandom(raw, 4)
                raw.log.clear()
    stream.close()
    raw.log.clear()

    # A buffered stream goes by the position that its own raw calls left.
    def letters(path="made", data=b"abcdefghij"):
        with open(path, "wb") as stream:
            stream.write(data)

    for mode in ["rb", "r+b"]:
        letters()
        stream = open("made", mode)
        print(mode, stream.read(1), stream.raw.seek(9), stream.seek(2), stream.read(1))
        print(stream.raw.tell(), stream.tell(), stream.close())
        stream = open("made", mode)
        print(stream.read(1), os.lseek(stream.fileno(), 9, 0), stream.seek(1, 1))
        print(stream.read(1), os.lseek(stream.fileno(), 0, 1))
        letters(data=b"ABCDEFGHIJ")
        print(stream.seek(0), stream.read(3), stream.close())
        letters()
        stream = open("made", mode, 4)
        print(stream.read())
        with open("made", "ab") as other:
            other.write(b"klmnop")
        print(stream.read(1), stream.seek(2), stream.read(1), stream.tell())
        stream.close()
        letters()
        stream = open("made", mode, 8)
        print(stream.read(1), stream.peek(1), stream.raw.tell())
        letters(data=b"ABCDEFGHIJ")
        print(stream.peek(1), stream.read(2), stream.raw.tell(), stream.close())
        letters()
        for name in ["readinto", "readinto1"]:
            for size in [2, 3, 5, 9]:
                stream = open("made", mode, 4)
                for _ in range(3):
                    data = bytearray(size)
                    print(name, getattr(stream, name)(data), data, end=" ")
                    print(stream.raw.tell(), stream.tell())
                stream.close()
        for name in ["flush", "detach", "close"]:
            stream = open("made", mode)
            stream.read(1)
            second = os.dup(stream.fileno())
            raw = getattr(stream, name)()
            print(name, os.lseek(second, 0, 1), raw is None)
            if name == "flush":
                print(stream.seek(2), stream.read(1))
            os.close(second)
            (raw or stream).close()
    stream = open("made", "w+b")
    print(stream.raw.name, stream.write(b"0123456789"), stream.seek(0), stream.read(2))
    print(os.write(stream.fileno(), b"ABC"), stream.seek(4), stream.read(2))
    print(stream.close(), content("made"))
    letters(data=b"0123456789" * 40000)
    for mode in ["r", "r+"]:
        stream = open("made", mode, encoding="utf-8")
        stream.read(1)
        stream.buffer.read(1)
        print(stream.buffer.seek(5), stream.buffer.read(1), stream.close())
    ends = os.pipe()
    attempt("pipe r+b", lambda: open(ends[0], "r+b", closefd=False))
    attempt("pipe r+", lambda: open(ends[0], "r+", closefd=False, encoding="utf-8"))
    os.close(ends[0])
    os.close(ends[1])

    # A stream may start again inside its own flush. Old data never enters the
    # new start. CPython 3.15 aborts here, and Molt refuses the start there.
    def restart():
        stream.__init__(io.FileIO("file", "r+"))
        raise ValueError("stop")

    if sys.version_info < (3, 15):
        for cls in [io.BufferedWriter, io.BufferedRandom]:
            letters()
            letters("file", b"zzzz")
            raw = LoggedFile("made", "r+")
            raw.hook = ("write", restart)
            stream = cls(raw)
            stream.write(b"XY")
            attempt("flush", stream.flush)
            attempt("close", stream.close)
            print(content("file"))
            raw.log.clear()

        # The raw write uses its data, starts the stream again, and returns.
        class StartingFile(io.FileIO):
            def write(self, data):
                count = super().write(data[: self.most])
                self.start()
                return count

        def again():
            stream.__init__(LoggedFile("file", "r+"))

        def again_with_data():
            again()
            print("inner", stream.write(b"12345"), stream.tell())

        def again_with_write():
            again()
            print("inner", stream.write(b"12345"), stream.flush(), stream.write(b"6"))

        def refused_size():
            attempt("inner", lambda: stream.__init__(LoggedFile("file", "r+"), 0))

        for cls in [io.BufferedWriter, io.BufferedRandom]:
            for start in [again, again_with_data, again_with_write, refused_size]:
                for most in [1, 3]:
                    letters()
                    letters("file", b"zzzzzzzz")
                    raw = StartingFile("made", "r+")
                    raw.start, raw.most = start, most
                    stream = cls(raw)
                    stream.write(b"XYZ")
                    print(cls.__name__, start.__name__, most)
                    attempt("flush", stream.flush)
                    attempt("tell", stream.tell)
                    attempt("write", lambda: stream.write(b"new"))
                    attempt("close", stream.close)
                    print(content("made"), content("file"), LoggedFile.log)
                    del stream, raw
                    LoggedFile.log.clear()

    # An argument error shows at most 50 bytes of a type name.
    LongName = type("LongName" * 8, (), {})
    with open("made", "w", encoding="utf-8") as stream:
        attempt("long write", lambda: stream.write(LongName()))
        attempt("None write", lambda: stream.write(None))
    attempt("long encode", lambda: "a".encode(LongName()))
    attempt("long decode", lambda: b"a".decode("utf-8", LongName()))
    attempt("None decode", lambda: b"a".decode(None))
    attempt("long note", lambda: ValueError().add_note(LongName()))
    attempt("None note", lambda: ValueError().add_note(None))

    # Each class judges a position and a size in its own way.
    POSITIONS = [(-1,), (0, 9), (1, 1), (1, 2), (-5, 1), (-5, 2), (1.5,), (-(2**70),)]
    for label, make in STREAMS.items():
        for arguments in POSITIONS + [(2**70,)] * (not label.startswith("Text")):
            with open("file", "wb") as stream:
                stream.write(b"ab\ncd\n")
            stream = make()
            attempt(f"open {label} seek{arguments}", lambda: stream.seek(*arguments))
            attempt("  then", stream.tell)
            stream.close()
        for arguments in [(), (1,), (9,), (-1,), (1.5,)]:
            with open("file", "wb") as stream:
                stream.write(b"ab\ncd\n")
            stream = make()
            stream.seek(2)
            attempt(
                f"open {label} truncate{arguments}", lambda: stream.truncate(*arguments)
            )
            attempt("  then", stream.tell)
            if hasattr(stream, "getvalue"):
                print(repr(stream.getvalue()))
            stream.close()
            print(content("file"))
    for descriptor, make in zip(
        os.pipe() + os.pipe() + os.pipe(),
        [
            io.FileIO,
            lambda end: open(end, "wb"),
            lambda end: open(end, "rb"),
            lambda end: open(end, "w", encoding="utf-8"),
            lambda end: open(end, encoding="utf-8"),
            lambda end: io.FileIO(end, "a"),
        ],
    ):
        stream = make(descriptor)
        attempt("pipe seek", lambda: stream.seek(0))
        stream.close()
    # The first position request says whether a file has positions.
    stream = io.FileIO("file")
    attempt("first seek", lambda: stream.seek(-1))
    print(stream.seekable(), stream.seek(1), stream.seekable())
    reader = io.BufferedReader(stream)
    attempt("no position", lambda: reader.seek(0))
    reader.close()
    print(stream.closed, stream.__init__("file"), stream.seekable(), stream.close())
    stream = io.FileIO("file")
    print(stream.seekable())
    attempt("second seek", lambda: stream.seek(-1))
    print(stream.seekable(), stream.close())
    for make in [
        lambda: open("made", "wb"),
        lambda: io.BufferedWriter(io.FileIO("made", "w")),
        lambda: open("made", "r+b"),
    ]:
        stream = make()
        attempt("raw seek", lambda: stream.raw.seek(-1))
        print(stream.seekable(), stream.seek(1), stream.close())
    # The size or the position closes the stream.
    for name in ["truncate", "seek"]:
        stream = io.FileIO("file", "r+")
        attempt(f"closing {name}", lambda: getattr(stream, name)(ClosingSize(stream)))
        print(stream.closed, content("file"))
    stream = io.FileIO("made")
    attempt("write of a reader", lambda: stream.write(b"x"))
    stream.close()
    stream = io.FileIO("made", "a")
    for name, *arguments in [
        ("read",),
        ("read", 1),
        ("readinto", bytearray(1)),
        ("readall",),
    ]:
        attempt(
            f"{name}{tuple(arguments)} of a writer",
            lambda: getattr(stream, name)(*arguments),
        )
    stream.close()
    os.chdir(home)


for stream in [io.BytesIO(b"abc"), io.StringIO("abc")]:
    attempt("size closes the stream", lambda: stream.truncate(ClosingSize(stream)))
    print(stream.closed)


# The memory streams start again in place.
memory = io.BytesIO(b"abc")
print(memory.read(1), memory.__init__(), memory.getvalue(), memory.write(b"xy"))
print(memory.__init__(b"new"), memory.tell(), memory.getvalue())
print(memory.__init__(bytearray(b"other")), memory.tell(), memory.getvalue())
attempt("bytes of no type", lambda: memory.__init__("text"))
print(memory.getvalue())
memory.__init__(b"held")
view = memory.getbuffer()
attempt("bytes with a view", lambda: memory.__init__(b"z"))
print(memory.getvalue(), memory.tell(), memory.read(), memory.seek(0, 2))
attempt("write with a view", lambda: memory.write(b"X"))
attempt("truncate with a view", lambda: memory.truncate(0))
with memory.getbuffer() as second:
    print(len(second), bytes(second), bytes(view))
view.release()
print(memory.seek(2), memory.write(b"X"), memory.getvalue())
print(memory.close(), memory.__init__(), memory.closed)
for value in [bytearray(b"q"), "text", b"open"]:
    attempt(f"closed bytes {value!r}", lambda: memory.__init__(value))
print(memory.closed, memory.read())
memory = NoStart()
print(memory.write(b"ab"), memory.getvalue())
memory = io.BytesIO.__new__(io.BytesIO, 1, 2, x=3)
print(memory.closed, memory.getvalue())
text = io.StringIO.__new__(io.StringIO, 1, 2, 3, x=4)
for name, *arguments in [
    ("read",),
    ("read", "x"),
    ("readline",),
    ("readlines",),
    ("write", "x"),
    ("write", 5),
    ("writelines", ["x"]),
    ("seek", 0),
    ("seek", "x"),
    ("tell",),
    ("truncate",),
    ("truncate", 1.5),
    ("getvalue",),
    ("readable",),
    ("writable",),
    ("seekable",),
    ("isatty",),
    ("fileno",),
    ("detach",),
    ("flush",),
    ("__enter__",),
    ("__iter__",),
    ("__next__",),
    ("__exit__", None, None, None),
    ("close",),
]:
    attempt(
        f"new text {name}{tuple(arguments)}", lambda: getattr(text, name)(*arguments)
    )
for name in ["closed", "newlines", "line_buffering", "encoding", "errors"]:
    attempt(f"new text .{name}", lambda: getattr(text, name))
print(text.__init__("a\r\nb", None), text.read(), text.newlines)
attempt("text of no type", lambda: text.__init__(5))
attempt("text newline", lambda: text.__init__("new", "bad"))
print(
    repr(text.getvalue()), text.close(), text.__init__("back"), text.closed, text.read()
)


# The OrderedDict family is static.
for cls in [collections.OrderedDict, type(ordered.keys()), type(iter(ordered))]:
    try:
        cls.extra = 1
    except TypeError as error:
        print(error)
    print(cls.__flags__ & (1 << 9) != 0, cls.__module__, cls.__qualname__)
copied = pickle.loads(pickle.dumps(ordered))
print(type(copied) is collections.OrderedDict, copied == ordered)
made, *parts, items = ordered.__reduce__()
print(made, parts, list(items))


# A FrameLocalsProxy, from 3.13, of a function, a class body and the module.
class Body:
    inside = 1
    frame = sys._getframe()


def activation(first, second=2):
    third = 3
    return sys._getframe()


def proxies(Proxy):
    held = activation(1)
    frames = [held, Body.frame, sys._getframe(1)]
    for owner in frames:
        proxy = Proxy(owner)
        other = Proxy(owner)
        print(owner.f_code.co_name, proxy, len(proxy), list(proxy))
        attempt("  missing", lambda: proxy["absent"])
        proxy["added"] = 10
        print(other["added"], other.get("added"), other.get("absent", 5))
        print(proxy == other, proxy != other, proxy == dict(proxy), proxy == 1)
        print(proxy == Proxy(activation(1)), "added" in owner.f_locals)
        print(proxy | {"more": 1}, {"less": 1} | proxy, list(reversed(proxy)))
        print(type(reversed(proxy)).__name__, type(proxy | {}).__name__)
        proxy |= {"joined": 11}
        proxy.update(collections.OrderedDict(last=12))
        print(type(proxy).__name__, proxy.pop("joined"), proxy.pop("joined", None))
        print(proxy.setdefault("last", 0), proxy.setdefault("fresh"))
        proxy["itself"] = proxy
        print(proxy)
        for name in ["itself", "fresh", "last", "added"]:
            del proxy[name]
        print(proxy, proxy.keys(), proxy.values(), proxy.items(), proxy.copy())
        attempt("  delete", lambda: proxy.__delitem__("absent"))
        attempt("  pop", lambda: proxy.pop("absent"))
        attempt("  pop 0", lambda: proxy.pop())
        attempt("  pop 3", lambda: proxy.pop(1, 2, 3))
        attempt("  get 0", lambda: proxy.get())
        attempt("  get keyword", lambda: proxy.get(key=1))
        attempt("  setdefault 0", lambda: proxy.setdefault())
        attempt("  setdefault 3", lambda: proxy.setdefault(1, 2, 3))
        print(type(iter(proxy)).__name__)
        attempt("  key", lambda: proxy[[]])
        attempt("  key in", lambda: [] in proxy)
        attempt("  key get", lambda: proxy.get([]))
        attempt("  key set", lambda: proxy.__setitem__([], 1))
        attempt("  key pop", lambda: proxy.pop([], 1))
        attempt("  update 0", lambda: proxy.update())
        attempt("  update 1", lambda: proxy.update(1))
        attempt("  union", lambda: proxy | 1)
        attempt("  hash", lambda: hash(proxy))
    proxy = Proxy(held)
    proxy["first"] = 100
    print(held.f_locals["first"], proxy)
    attempt("delete local", lambda: proxy.__delitem__("first"))
    attempt("pop local", lambda: proxy.pop("first"))
    attempt("no frame", lambda: Proxy())
    attempt("two", lambda: Proxy(held, held))
    attempt("not a frame", lambda: Proxy(1))
    attempt("keyword", lambda: Proxy(held, unknown=1))
    attempt("only keyword", lambda: Proxy(frame=held))
    print(outcome(object.__new__, Proxy), outcome(Proxy.__new__, dict, held))


if sys.version_info >= (3, 13):
    proxies(type(activation(1).f_locals))


# Class creation and each write or delete of `__new__` set the constructor. A
# native `__new__` keeps the constructor of the base. A Python one replaces it
# for good.
def python_new(cls, *arguments):
    return "python"


def constructions(label, cls, base):
    print(label, outcome(cls))
    print("  argument", outcome(cls, 1))
    print("  object", outcome(object.__new__, cls))
    print("  base", outcome(base.__new__, cls))


for base in [object, int, list, OSError, types.SimpleNamespace, _ast.Pass]:
    constructions(f"{base.__name__} none", type("C", (base,), {}), base)
    for kind, new in [
        ("object", object.__new__),
        ("dict", dict.__new__),
        ("builtin", len),
        ("python", staticmethod(python_new)),
    ]:
        label = f"{base.__name__} {kind}"
        cls = type("C", (base,), {"__new__": new})
        sub = type("D", (cls,), {})
        constructions(f"{label} body", cls, base)
        constructions(f"{label} body, subclass", sub, base)
        del cls.__new__
        constructions(f"{label} body, deleted", cls, base)
        constructions(f"{label} body, deleted, subclass", sub, base)
        cls = type("C", (base,), {})
        sub = type("D", (cls,), {})
        own = type("O", (cls,), {"__new__": object.__new__})
        cls.__new__ = new
        constructions(f"{label} set", cls, base)
        constructions(f"{label} set, subclass", sub, base)
        constructions(f"{label} set, subclass with its own", own, base)
        cls.__new__ = object.__new__
        constructions(f"{label} set, then object", cls, base)
        del cls.__new__
        constructions(f"{label} set, deleted", cls, base)
        constructions(f"{label} set, deleted, subclass", sub, base)
    parent = type("P", (base,), {"__new__": staticmethod(python_new)})
    child = type("C", (parent,), {"__new__": object.__new__})
    constructions(f"{base.__name__} python base, object body", child, base)


# A program can replace the constructor of a mutable native type.
class NodeBefore(_ast.AST):
    __new__ = object.__new__


class NodePlain(_ast.AST):
    pass


node_new = _ast.AST.__new__
_ast.AST.__new__ = lambda cls, *arguments: object.__new__(cls)


class NodeAfter(_ast.AST):
    __new__ = object.__new__


for state in ["replaced", "written back"]:
    for cls in [_ast.Pass, NodePlain, NodeBefore, NodeAfter]:
        print(state, cls.__name__, outcome(cls), outcome(object.__new__, cls))
    for cls in [_ast.AST, _ast.Pass, NodePlain, NodeBefore, NodeAfter, int, 1]:
        print(state, cls, outcome(node_new, cls))
    print(state, outcome(node_new))
    _ast.AST.__new__ = node_new


# Each native `__new__` asks one question of the class that it receives.
for owner in [
    collections.deque,
    collections.OrderedDict,
    functools.partial,
    itertools.chain,
    itertools.count,
    operator.itemgetter,
    types.GenericAlias,
    types.ModuleType,
    types.SimpleNamespace,
    weakref.ref,
    property,
    super,
    type,
]:
    print(owner.__name__, outcome(owner.__new__), outcome(owner.__new__, 1))
    print("  int", outcome(owner.__new__, int))
    print("  object", outcome(lambda: object.__new__(type("C", (owner,), {}))))
print(outcome(lambda: types.GenericAlias.__new__(list, int, int)))
print(outcome(lambda: itertools.count.__new__(int, 1, 1)))


# Two bases that each have their own native state cannot share an instance. A
# class with no state, or with only a dictionary or a weak list, joins any base.
class Plain:
    pass


class Slot:
    __slots__ = ("value",)


class Dictionary:
    __slots__ = ("__dict__",)


class Weak:
    __slots__ = ("__weakref__",)


PARENTS = [
    Plain,
    Slot,
    Dictionary,
    Weak,
    _ast.AST,
    _ast.Pass,
    _io._IOBase,
    _io._RawIOBase,
    _io.BytesIO,
    _io.FileIO,
    _io.StringIO,
    types.ModuleType,
    types.SimpleNamespace,
    collections.OrderedDict,
    collections.defaultdict,
    collections.deque,
    functools.partial,
    itertools.chain,
    itertools.count,
    weakref.ref,
    classmethod,
    dict,
    float,
    frozenset,
    int,
    list,
    property,
    str,
    super,
    tuple,
    Exception,
    ExceptionGroup,
    ImportError,
    KeyError,
    OSError,
    StopIteration,
    SystemExit,
    UnicodeDecodeError,
    ValueError,
]
for first in PARENTS:
    refusals = {}
    for second in PARENTS:
        try:
            pair = type("Pair", (first, second), {})
        except TypeError as error:
            refusals.setdefault(str(error), []).append(second.__name__)
        else:
            print(first.__name__, "+", second.__name__, "is a", pair.__base__.__name__)
    for text, names in refusals.items():
        print(first.__name__, "refuses", *names, "with", text)
for parents in [(Plain, Weak, _ast.AST), (Weak, Plain, _io._IOBase), (Slot, Plain, Weak)]:
    print(type("Three", parents, {}).__base__.__name__)


# The text of an inconsistent MRO asks each class for its name, in the order of
# the merge, and ends after 999 bytes.
class Named(type):
    @property
    def __name__(cls):
        if isinstance(cls.label, Exception):
            raise cls.label
        return cls.label


def below(*names):
    return [type(name, (Plain,), {}) for name in names]


Renamed = type("Renamed", (Plain,), {})
Renamed.__name__ = "other"
Second = type("Second", (Weak,), {})
for bases in [
    (Plain, Renamed),
    (Plain, type("Inner", (Renamed,), {}), Weak, Second),
    (Plain, *below("n" * 2000)),
    (Plain, *below("n" * 929, "last")),
    (Plain, *below("n" * 930, "last")),
    (Plain, *below("n" * 931, "last")),
    (Plain, *below("n" * 932, "last")),
    (Plain, *below(*[f"n{index}" for index in range(200)])),
    (Plain, *below("\u00e9" * 400)),
    (Plain, *below("\u00e9" * 600)),
    (Plain, *below("n" + "\u00e9" * 600)),
]:
    print(outcome(type, "Mixed", bases, {}))
for label in ["shown", 3, "a\0b", "a\udc80", AttributeError("gone"), ValueError("no")]:
    bases = (Plain, Named("Label", (Plain,), {"label": label}))
    print(ascii(label), outcome(type, "Mixed", bases, {}))


# `SimpleNamespace.__init__` takes one mapping or iterable of pairs since 3.13.
class Mapping:
    def keys(self):
        return ["a", "b"]

    def __getitem__(self, key):
        return key * 2


class BadMapping(Mapping):
    def __getitem__(self, key):
        raise LookupError(key)


class Key(str):
    pass


class SetterNamespace(types.SimpleNamespace):
    def __setattr__(self, name, value):
        print("setter", name)


class ChildNamespace(types.SimpleNamespace):
    pass


for cls in [types.SimpleNamespace, ChildNamespace, SetterNamespace]:
    for arguments, keywords in [
        ((), {"a": 1}),
        (({"a": 1},), {}),
        (({"a": 1, "b": 2},), {"b": 3, "c": 4}),
        (([("a", 1), ["b", 2]],), {}),
        ((iter([("a", 1)]),), {}),
        ((Mapping(),), {"b": 3}),
        ((BadMapping(),), {"b": 3}),
        ((DictChild(a=1),), {}),
        ((collections.OrderedDict(b=1, a=2),), {}),
        (({Key("a"): 1},), {}),
        (({"a b": 1, "__class__": 2, "__dict__": 3},), {}),
        (((),), {}),
        ((None,), {"b": 3}),
        ((1,), {"b": 3}),
        (("ab",), {}),
        ((["ab"],), {}),
        (([("a",)],), {}),
        (([1],), {}),
        ((types.SimpleNamespace(a=1),), {}),
        (({1: 2},), {}),
        (({"a": 1, 2: 3},), {"b": 3}),
        (([("a", 1), (2, 3)],), {}),
        (({"a": 1}, {"b": 2}), {"b": 3}),
        ((1, 2, 3), {}),
    ]:
        namespace = cls.__new__(cls)
        namespace.__dict__["old"] = 0
        result = outcome(lambda: namespace.__init__(*arguments, **keywords))
        print(cls.__name__, result, namespace.__dict__)
source = {"a": 1}
if sys.version_info >= (3, 13):
    types.SimpleNamespace(source).a = 2
print(source)


# The repr shows the name of the subclass, and stops at a namespace that holds
# itself.
class ReprEditor:
    def __repr__(self):
        edited.__dict__.pop("gone")
        edited.__dict__["late"] = 1
        return "editor"


class ReprError:
    def __repr__(self):
        raise ValueError("no repr")


holder = types.SimpleNamespace(a=1)
holder.me, holder.inner = holder, [holder]
child = ChildNamespace(b="\u00e9", holder=holder)
child.me = child
print(holder, child, types.SimpleNamespace(), ChildNamespace())
ChildNamespace.__name__ = "Other.name"
print(child)
odd = types.SimpleNamespace(**{"a b": 1, "": 2, "\udc80": 3})
odd.__dict__[4] = 5
print(ascii(repr(odd)))
edited = types.SimpleNamespace(editor=ReprEditor(), gone=1, kept=2)
print(edited)
print(outcome(repr, types.SimpleNamespace(a=1, bad=ReprError())))
print(holder)
