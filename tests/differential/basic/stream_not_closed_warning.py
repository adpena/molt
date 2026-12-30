"""Purpose: a stream that nobody closes says so when it ends.

Each stream asks the one below by `_dealloc_warn`, and the warning of the file
names the stream that ended. A program can replace each answer.
"""

import io
import os
import sys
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

# The source of the warning is the stream that ended.
with warnings.catch_warnings(record=True) as log:
    warnings.simplefilter("always")
    for title in ("text", "binary reader", "raw"):
        stream = MAKE[title]()
        del stream
        print(title, "source", type(log[-1].source).__name__, log[-1].source.closed)
    marker = object()
    warnings.warn("about", source=marker)
    warnings.warn_explicit("about", UserWarning, "file", 1, source=marker)
    print("sources", [record.source is marker for record in log[-2:]])
    warnings.warn("about nothing", stacklevel=99)
    place = ("sys", 1) if sys.version_info < (3, 13) else ("<sys>", 0)
    print("off the stack", (log[-1].filename, log[-1].lineno) == place, log[-1].source)
del log

# The display of the library reads the source.
errors, sys.stderr = sys.stderr, io.StringIO()
warnings.simplefilter("always")
stream = open(path)
del stream
shown, sys.stderr = sys.stderr.getvalue(), errors
print(shown[shown.index(" ResourceWarning") :].replace(path, "PATH"), end="")


def fail():
    raise KeyError("pending")


def report(unraisable):
    print("  ", type(unraisable.exc_value).__name__)
    said = (type(unraisable.object).__name__, unraisable.err_msg)
    file = f"<_io.FileIO name={path!r} mode='rb' closefd=True>"
    if sys.version_info < (3, 14):
        wanted = ("FileIO", None)
    else:
        wanted = ("NoneType", f"Exception ignored while finalizing file {file}")
    print("  ", True if said == wanted else said)


# A filter makes the warning an exception, which nobody can catch.
sys.unraisablehook = report
warnings.simplefilter("error")
for title in ("text", "binary reader", "raw"):
    print("error filter", title)
    stream = MAKE[title]()
    del stream
shown_by_library, warnings.showwarning = warnings.showwarning, show
for action in ("always", "error"):
    warnings.simplefilter(action)
    print("pending", action)
    try:
        (open(path), fail())
    except KeyError as error:
        print("   kept", error)
    print("handled", action)
    stream = open(path)
    try:
        fail()
    except KeyError:
        del stream
        print("   kept", sys.exception())
sys.unraisablehook = sys.__unraisablehook__
warnings.showwarning = shown_by_library
os.unlink(path)

# The program ends with an open file, when no frame is left to name.
warnings.simplefilter("always")
last = open(os.devnull)
sys.stdout.flush()
sys.stderr = sys.__stderr__ = open(1, "w", closefd=False)
