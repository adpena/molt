"""Purpose: a text stream that nobody closes still writes its text.

The text waits in the stream and not in its buffer, so only the end of the
stream object can write it. The last one ends with the program.
"""

import io
import os
import sys
import time

path = f"_molt_not_closed_{time.time_ns()}.txt"


def content():
    with open(path) as source:
        return source.read()


stream = open(path, "w")
stream.write("dropped")
print(repr(content()))
del stream
print(repr(content()))


class Stream(io.TextIOWrapper):
    pass


stream = Stream(open(path, "wb"), "ascii")
stream.write("subclass")
del stream
print(repr(content()))

held = [open(path, "w")]
held[0].write("replaced")
buffer = held[0].buffer
held.clear()
print(repr(content()), buffer.closed)
os.unlink(path)


class Failing(io.TextIOWrapper):
    def __repr__(self):
        return "<Failing>"

    def flush(self):
        raise OSError("no room")


class Nameless(io.RawIOBase):
    def __repr__(self):
        raise TypeError("no name")

    def close(self):
        raise KeyboardInterrupt


def report(unraisable):
    error = unraisable.exc_value
    print("  ", repr(error), type(unraisable.object).__name__, unraisable.err_msg)


# From 3.13 the error of the last close reaches the hook in every mode.
sys.unraisablehook = report
for make in (lambda: Failing(io.BytesIO(), "ascii"), Nameless):
    print("failing close")
    stream = make()
    del stream
sys.unraisablehook = sys.__unraisablehook__

at_exit = open(os.dup(1), "w")
at_exit.write("after the end\n")
print("end")
