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
