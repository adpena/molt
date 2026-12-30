# MOLT_META: backends=llvm,native
"""Purpose: a read of a size that only 64 bits can hold, and a read of a pipe.

On wasm32 such a size is over `sys.maxsize`, and WASI has no pipe. The sizes that
each target can hold are in read_size_over_content.py.
"""

import io
import os
import sys
import time

path = f"_molt_read_size_{time.time_ns()}.bin"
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
                if name != "pipe" and title != "2**62":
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
    with make() as stream:
        print("text", attempt(lambda: stream.read(2**62)))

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
reader, writer = os.pipe()
os.write(writer, b"ab")
with open(reader, "rb", 0) as stream:
    print(stream.read(100))
    os.write(writer, b"cd")
    os.close(writer)
    print(stream.read(100), stream.read(100))
os.unlink(path)
