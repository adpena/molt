"""Purpose: streams convert their arguments before they read their own state."""

import io


class Index:
    def __init__(self, name, value):
        self.name = name
        self.value = value

    def __index__(self):
        log.append(self.name)
        return self.value


class Failing:
    def __index__(self):
        raise KeyError("index")


class Closing:
    def __init__(self, stream):
        self.stream = stream

    def __index__(self):
        self.stream.close()
        return 4


log = []
LONG = type("L" * 300, (), {})()


def attempt(call):
    log.clear()
    try:
        result = repr(call())
    except Exception as error:
        result = f"{type(error).__name__}: {error}"
    return f"{result} {log}"


def wrapper():
    return io.TextIOWrapper(io.BytesIO(b"a\nb\n"), encoding="utf-8")


CHANGES = {
    "two indexes": dict(line_buffering=Index("line", 2), write_through=Index("through", 0)),
    "failing index": dict(line_buffering=Failing()),
    "huge": dict(line_buffering=1 << 70),
    "negative": dict(line_buffering=-1),
    "float": dict(line_buffering=1.5),
    "encoding type first": dict(line_buffering=Index("line", 1), encoding=3, errors=4, newline=5),
    "errors before newline": dict(newline=5, errors=4),
    "newline before index": dict(newline="x", line_buffering=Index("line", 1)),
    "index before unknown encoding": dict(encoding="no-such", line_buffering=Index("line", 1)),
    "all none": dict(encoding=None, errors=None, newline=None, line_buffering=None, write_through=None),
    "encoding": dict(encoding="latin-1"),
    "errors": dict(errors="ignore"),
    "both": dict(encoding="ascii", errors="ignore"),
    "long encoding": dict(encoding=LONG),
    "long flag": dict(write_through=LONG),
}
for label, change in CHANGES.items():
    stream = wrapper()
    stream.reconfigure(errors="replace")
    print(label, attempt(lambda: stream.reconfigure(**change)))
    print("  now", stream.encoding, stream.errors, stream.line_buffering, stream.write_through)

stream = wrapper()
stream.close()
print("closed", attempt(lambda: stream.reconfigure(line_buffering=Index("line", 1))))
print("closed float", attempt(lambda: stream.reconfigure(line_buffering=1.5)))
stream = wrapper()
stream.detach()
print("detached", attempt(lambda: stream.reconfigure(line_buffering=Index("line", 1))))
print("detached type", attempt(lambda: stream.reconfigure(encoding=3)))
stream = wrapper()
print("closing", attempt(lambda: stream.reconfigure(line_buffering=Closing(stream))))

DATA = "aa\nbb\ncc\n"
STREAMS = {
    "text": lambda: io.TextIOWrapper(io.BytesIO(DATA.encode()), encoding="utf-8"),
    "string": lambda: io.StringIO(DATA),
    "bytes": lambda: io.BytesIO(DATA.encode()),
    "reader": lambda: io.BufferedReader(io.BytesIO(DATA.encode())),
}
for kind, make in STREAMS.items():
    hints = {
        "index": Index("hint", 4),
        "failing": Failing(),
        "float": 1.5,
        "huge": 1 << 70,
        "low": -(1 << 70),
        "true": True,
        "none": None,
        "zero": 0,
        "str": "3",
        "long": LONG,
    }
    for name, hint in hints.items():
        stream = make()
        print(kind, name, attempt(lambda: stream.readlines(hint)))
    stream = make()
    print(kind, "closing", attempt(lambda: stream.readlines(Closing(stream))))
    stream.close()
    print(kind, "closed", attempt(lambda: stream.readlines(Index("hint", 4))))
    print(kind, "closed float", attempt(lambda: stream.readlines(1.5)))

print(attempt(lambda: io.StringIO(LONG)))
print(attempt(lambda: io.StringIO("", LONG)))
print(attempt(lambda: io.StringIO().write(LONG)))
print(attempt(lambda: wrapper().write(LONG)))
print(attempt(lambda: io.TextIOWrapper(io.BytesIO(), encoding=LONG)))
print(attempt(lambda: "a".center(9, LONG)))


class Text(io.TextIOWrapper):
    before = None

    def flush(self):
        log.append("flush")
        if Text.before:
            Text.before(self)
        return super().flush()


def reopened(stream):
    Text.before = None
    stream.reconfigure(encoding="latin-1", errors="ignore", newline="", write_through=True)


def failing(stream):
    raise KeyError("flush")


def closing(stream):
    Text.before = None
    stream.close()


def detaching(stream):
    Text.before = None
    stream.detach()


def writing(stream):
    Text.before = None
    stream.write("x")


for before in (None, reopened, failing, closing, detaching, writing):
    for change in ({}, {"line_buffering": True}, {"encoding": "ascii"}, {"errors": "replace"}, {"newline": "\n"}):
        Text.before = None
        below = io.BytesIO()
        stream = Text(below, encoding="utf-8")
        stream.write("\u00e9")
        Text.before = before
        log.clear()
        label = f"flush {before and before.__name__} {change}"
        print(label, attempt(lambda: stream.reconfigure(**change)))
        Text.before = None
        print("  now", stream.encoding, stream.errors, stream.line_buffering, stream.write_through)
        if before is not failing and not below.closed:
            print("  below", below.getvalue())
        log.clear()

for change in ({"newline": "x"}, {"encoding": "no-such"}):
    below = io.BytesIO()
    stream = Text(below, encoding="utf-8")
    stream.write("a")
    log.clear()
    print("order", change, attempt(lambda: stream.reconfigure(**change)))

below = io.BytesIO()
stream = Text(below, encoding="utf-8")
stream.write("a")
log.clear()
print("detach", attempt(lambda: stream.detach() is below), below.getvalue())
below = io.BytesIO()
stream = Text(below, encoding="utf-8")
Text.before = failing
print("detach failing", attempt(stream.detach))
Text.before = None
print("  still attached", stream.buffer is below)


class Silent(io.TextIOWrapper):
    def flush(self):
        log.append("own")


below = io.BytesIO()
stream = Silent(below, encoding="utf-8")
stream.write("\u00e9")
stream.reconfigure(encoding="latin-1")
stream.write("\u00e9")
io.TextIOWrapper.flush(stream)
print("own flush", below.getvalue())

# `__next__` of a subclass reads its line from the method `readline`.
SOURCES = {
    io.TextIOWrapper: lambda cls: cls(io.BytesIO(b"a\nb"), encoding="utf-8"),
    io.StringIO: lambda cls: cls("a\nb"),
    io.BytesIO: lambda cls: cls(b"a\nb"),
    io.BufferedReader: lambda cls: cls(io.BytesIO(b"a\nb")),
    io.BufferedRandom: lambda cls: cls(io.BytesIO(b"a\nb")),
}
for base, make in SOURCES.items():
    for answer in ("up", "", b"", b"x", 3, None):
        lines = type("Lines", (base,), {"readline": lambda self, *size: answer})
        print(base.__name__, "next", repr(answer), attempt(lambda: next(make(lines))))
    own = type("Own", (base,), {})
    print(base.__name__, "own", list(make(own)), list(make(base)))

    # Only a text stream asks its own attribute whether it is closed.
    shut = type("Shut", (base,), {"closed": property(lambda self: log.append("closed") or True)})
    for name in ("read", "readline", "tell", "flush", "__next__", "__enter__", "detach"):
        stream = make(shut)
        print(base.__name__, "closed", name, attempt(lambda: type(getattr(stream, name)()).__name__))
    stream = make(shut)
    print(base.__name__, "closed seek", attempt(lambda: stream.seek(0)))
    print(base.__name__, "closed write", attempt(lambda: stream.write("x" if base in (io.TextIOWrapper, io.StringIO) else b"x")))
    print(base.__name__, "closed write type", attempt(lambda: stream.write(3)))

class Lines:
    def readline(self, *size):
        print("  readline")
        return self.answer


def lines(base, answer, *arguments):
    class Stream(Lines, base):
        pass

    stream = Stream.__new__(Stream)
    if arguments:
        stream.__init__(*arguments)
    stream.answer = answer
    return stream


NEXT = {
    "string": (io.StringIO, "z", lambda: (DATA,)),
    "text": (io.TextIOWrapper, "z", lambda: (io.BytesIO(DATA.encode()), "utf-8")),
    "reader": (io.BufferedReader, b"z", lambda: (io.BytesIO(DATA.encode()),)),
    "random": (io.BufferedRandom, b"z", lambda: (io.BytesIO(DATA.encode()),)),
    "writer": (io.BufferedWriter, b"z", lambda: (io.BytesIO(),)),
    "file": (io.FileIO, b"z", lambda: (__file__,)),
}
for kind, (base, answer, arguments) in NEXT.items():
    if base is not io.FileIO and base is not io.BufferedWriter:
        print("next", kind, "new", attempt(lambda: next(lines(base, answer))))
    stream = lines(base, answer, *arguments())
    print("next", kind, attempt(lambda: next(stream)))
    for other in ("", b"", 5, [], [1]):
        stream.answer = other
        print("next", kind, repr(other), attempt(lambda: next(stream)))
    stream.answer = answer
    if hasattr(stream, "detach"):
        try:
            stream.detach()
        except io.UnsupportedOperation:
            pass
        else:
            print("next", kind, "detached", attempt(lambda: next(stream)))
        stream = lines(base, answer, *arguments())
    stream.close()
    print("next", kind, "closed", attempt(lambda: next(stream)))
