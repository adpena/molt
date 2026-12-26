"""Purpose: a text stream and its buffer share one position.

The text stream reads and writes through its buffer, whoever used it before.
"""

import io
import os
import tempfile

DATA = b"".join(b"%04d\n" % number for number in range(4000))
path = os.path.join(tempfile.mkdtemp(), "data")


def attempt(call):
    try:
        return call()
    except Exception as error:
        return type(error).__name__, str(error)


def fresh(mode="r", **options):
    with open(path, "wb") as target:
        target.write(DATA)
    return open(path, mode, encoding="latin-1", newline="", **options)


def memory():
    return io.TextIOWrapper(
        io.BufferedReader(io.BytesIO(DATA), 64), encoding="latin-1", newline=""
    )


USES = {
    "read": lambda b: b.read(10),
    "readline": lambda b: b.readline(),
    "peek": lambda b: len(b.peek()) > 0,
    "read1": lambda b: b.read1(3),
    "all": lambda b: len(b.read()),
}
THEN = {
    "tell": lambda f: f.tell(),
    "read": lambda f: f.read(7),
    "readline": lambda f: f.readline(),
    "next": lambda f: next(f),
    "rest": lambda f: (lambda rest: (len(rest), rest[:6], rest[-6:]))(f.read()),
    "lines": lambda f: (lambda rest: (len(rest), rest[0], rest[-1]))(f.readlines()),
    "seek": lambda f: (f.seek(100), f.buffer.tell(), f.buffer.read(3)),
    "seek end": lambda f: (f.seek(0, 2), f.buffer.read(3)),
    "seek current": lambda f: (f.seek(0, 1), f.read(3)),
    "seek both": lambda f: (f.seek(100), f.buffer.seek(50), f.buffer.read(3)),
    "tell seek both": lambda f: (
        f.buffer.tell(),
        f.seek(100),
        f.buffer.seek(50),
        f.buffer.read(3),
    ),
}
for kind, make in (
    ("file", fresh),
    ("small", lambda: fresh(buffering=16)),
    ("memory", memory),
):
    for use, first in USES.items():
        for then, second in THEN.items():
            stream = make()
            print(
                kind, use, then, attempt(lambda: (first(stream.buffer), second(stream)))
            )
            stream.close()

for use, first in USES.items():
    stream = fresh("r+")
    first(stream.buffer)
    print("write", use, stream.write("XYZ"), attempt(stream.tell))
    stream.close()
    with open(path, "rb") as source:
        content = source.read()
    print("  at", content.find(b"XYZ"), len(content))
    stream = fresh("r+")
    stream.write("XYZ")
    first(stream.buffer)
    stream.close()
    with open(path, "rb") as source:
        content = source.read()
    print("  pending at", content.find(b"XYZ"), len(content))
    stream = fresh("r+")
    first(stream.buffer)
    print("  truncate", attempt(stream.truncate))
    stream.close()


def content():
    with open(path, "rb") as source:
        data = source.read()
    return data[:16], data.find(b"XYZ"), len(data)


# One read of the text stream takes one chunk of its buffer.
stream = fresh()
print(
    "text first",
    stream.read(3),
    stream.buffer.read(4),
    stream.read(3),
    stream.tell() > 0,
)
stream.close()

# The buffer that `detach` gives back keeps the bytes that it holds.
fresh().close()
buffer = open(path, "rb")
buffer.read(3)
detached = io.TextIOWrapper(buffer, "latin-1").detach()
print("detach", detached is buffer, detached.read(5), detached.tell())
detached.close()

# Bytes that wait in the buffer come before the text.
stream = fresh("r+")
stream.buffer.write(b"abc")
stream.write("XYZ")
stream.close()
print("buffer then text", content())
stream = fresh("r+")
stream.buffer.write(b"abc")
print("buffer then read", stream.read(4))
stream.close()
print("  ", content())

# A write goes where the buffer stands, and that depends on its size.
for size in (16, 4096, 16384):
    for first in (lambda f: f.readline(), lambda f: f.read(3), lambda f: f.read()):
        stream = fresh("r+", buffering=size)
        stream.buffer.read(10)
        first(stream)
        stream.write("XYZ")
        print("read then write", size, stream.tell())
        stream.close()
        print("  ", content())


class Reader(io.BufferedReader):
    pass


class Loud(io.BufferedReader):
    def read1(self, size=-1):
        print("  read1", size)
        return super().read1(size)


class Raw(io.RawIOBase):
    def __init__(self, data):
        self.data = data

    def readable(self):
        return True

    def readinto(self, target):
        count = min(len(target), len(self.data), 5)
        target[:count] = self.data[:count]
        self.data = self.data[count:]
        return count


# Any object with the methods of a buffer is a buffer.
for title, make in (
    ("subclass", lambda: Reader(io.BytesIO(DATA))),
    ("override", lambda: Loud(io.BytesIO(DATA))),
    ("python raw", lambda: io.BufferedReader(Raw(DATA[:23]))),
    ("no read1", lambda: Raw(DATA[:23])),
):
    buffer = make()
    buffer.read(3)
    stream = io.TextIOWrapper(buffer, encoding="latin-1", newline="")
    print(title, repr(stream.read(4)), repr(stream.readline()), len(stream.read()))
    stream.close()
    print("  closed", buffer.closed)
os.unlink(path)
