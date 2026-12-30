"""Purpose: a stream that nobody closes says so when it ends.

Each stream asks the one below by `_dealloc_warn`, and the warning of the file
names the stream that ended. A program can replace each answer.
"""

import io
import os
import time
import warnings

path = f"_molt_not_closed_warning_{time.time_ns()}.txt"
with open(path, "w") as target:
    target.write("text")
held = []


def show(message, category, filename, lineno, file=None, line=None):
    print("  ", category.__name__, str(message).replace(path, "PATH"))


class Buffer(io.BytesIO):
    def _dealloc_warn(self, source):
        print("   asked by", type(source).__name__, source.closed)

    def flush(self):
        print("   flush")

    def close(self):
        print("   close")
        super().close()


class Refusing(Buffer):
    def _dealloc_warn(self, source):
        raise RuntimeError("dropped")


class File(io.FileIO):
    def close(self):
        print("   File.close", self._finalizing)
        super().close()


class Own(io.FileIO):
    def _dealloc_warn(self, source):
        print("   Own asked by", type(source).__name__)


def descriptor():
    held.append(os.open(path, os.O_RDONLY))
    return held[-1]


MAKE = {
    "text": lambda: open(path),
    "binary reader": lambda: open(path, "rb"),
    "binary writer": lambda: open(path, "wb"),
    "binary random": lambda: open(path, "r+b"),
    "raw": lambda: open(path, "rb", buffering=0),
    "raw subclass": lambda: File(path),
    "raw override": lambda: Own(path),
    "reader above override": lambda: io.BufferedReader(Own(path)),
    "borrowed descriptor": lambda: open(descriptor(), closefd=False),
    "text above Python": lambda: io.TextIOWrapper(Buffer(), "ascii"),
    "text above refusal": lambda: io.TextIOWrapper(Refusing(), "ascii"),
    "reader above Python": lambda: io.BufferedReader(Buffer()),
    "writer above Python": lambda: io.BufferedWriter(Buffer()),
    "text above memory": lambda: io.TextIOWrapper(io.BytesIO(), "ascii"),
}
with warnings.catch_warnings():
    warnings.simplefilter("always")
    warnings.showwarning = show
    for title, make in MAKE.items():
        print(title)
        stream = make()
        del stream
        stream = make()
        stream.close()
        print("   closed", stream._finalizing)
    for title in ("text", "binary reader", "raw"):
        stream = MAKE[title]()
        for value in (1, None, True):
            try:
                stream._finalizing = value
            except TypeError as error:
                print("  ", error)
        try:
            del stream._finalizing
        except TypeError as error:
            print("  ", error)
        print(title, stream._finalizing)
        stream.close()
    stream = open(path, "rb")
    print("asked", stream._dealloc_warn("me"), stream.raw._dealloc_warn("me"))
    stream.close()
    print("asked closed", stream._dealloc_warn("me"), stream.raw._dealloc_warn("me"))
    print(
        "asked no state", io.BufferedReader.__new__(io.BufferedReader)._dealloc_warn(1)
    )
for borrowed in held:
    os.close(borrowed)
os.unlink(path)
