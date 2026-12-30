"""Purpose: a read of far more bytes than the stream holds.

The size is the word of the caller. It gives the content or an exception, and
never an allocation that ends the process.
"""

import io
import os
import sys
import tempfile

path = os.path.join(tempfile.mkdtemp(), "data")
with open(path, "wb") as target:
    target.write(b"abc")


class Raw(io.RawIOBase):
    def __init__(self, sizes=None):
        self.left = b"abc"
        self.sizes = sizes

    def readable(self):
        return True

    def readinto(self, target):
        if self.sizes is not None:
            self.sizes.append(len(target))
        count = min(len(target), len(self.left))
        target[:count] = self.left[:count]
        self.left = self.left[count:]
        return count


def pipe():
    reader, writer = os.pipe()
    os.write(writer, b"abc")
    os.close(writer)
    return open(reader, "rb")


MAKE = {
    "BytesIO": lambda: io.BytesIO(b"abc"),
    "StringIO": lambda: io.StringIO("abc"),
    "FileIO": lambda: open(path, "rb", 0),
    "raw": Raw,
    "reader": lambda: open(path, "rb"),
    "reader of raw": lambda: io.BufferedReader(Raw()),
    "pipe": pipe,
    "random": lambda: open(path, "r+b"),
    "pair": lambda: io.BufferedRWPair(Raw(), io.BytesIO()),
}
# CPython before 3.15 fails to make this bytearray and then reports a second
# error, a SystemError, on stderr when it frees it.
OLD = sys.version_info < (3, 15)
SIZES = {"maxsize": sys.maxsize, "2**62": 2**62, "10**9": 10**9}


def attempt(call):
    try:
        return call()
    except (OverflowError, MemoryError, ValueError) as error:
        return type(error).__name__, str(error)


for name, make in MAKE.items():
    for method in ("read", "read1", "peek", "readline", "readlines"):
        if hasattr(make(), method):
            for title, size in SIZES.items():
                if (name, method, title) == ("raw", "read", "maxsize") and OLD:
                    continue
                stream = make()
                print(name, method, title, attempt(lambda: getattr(stream, method)(size)))
                stream.close()

# A size that no answer can have is refused before the pending text is written.
with open(path, "r+b") as stream:
    stream.write(b"xy")
    print(attempt(lambda: stream.read(2**62)))
    with open(path, "rb") as other:
        print(other.read())

for make in (lambda: open(path, encoding="ascii"), lambda: open(path, "r+")):
    for title in ("2**62", "10**9"):
        with make() as stream:
            print("text", title, attempt(lambda: stream.read(SIZES[title])))

# The raw stream of a program sees the size that its reader asks for.
for method in ("read", "read1"):
    sizes = []
    stream = io.BufferedReader(Raw(sizes), 4096)
    print(method, getattr(stream, method)(10**9), sizes)

# The size of the buffer is such a word too.
for size in (sys.maxsize, 2**62, 10**9):
    for kind in (io.BufferedReader, io.BufferedRandom, io.BufferedWriter):
        with open(path, "r+b", 0) as raw:
            answer = attempt(lambda: kind(raw, size))
            if not isinstance(answer, tuple):
                if kind is not io.BufferedWriter:
                    print(answer.peek())
                answer.detach()
                answer = "made"
            print(kind.__name__, size, answer)
with open(path, "rb", 10**9) as stream:
    print(stream.read(1), stream.read())

# A read without a size: BytesIO gives everything, a reader gives its buffer.
large = io.BytesIO(b"x" * 300_000)
print(len(large.read1()), len(large.read1()))
with open(path, "wb") as target:
    target.write(b"x" * 300_000)
for mode in ("rb", "r+b"):
    with open(path, mode) as stream:
        print(mode, len(stream.peek()), len(stream.read(200_000)), len(stream.read()))
reader, writer = os.pipe()
os.write(writer, b"ab")
with open(reader, "rb", 0) as stream:
    print(stream.read(100))
    os.write(writer, b"cd")
    os.close(writer)
    print(stream.read(100), stream.read(100))
os.unlink(path)
