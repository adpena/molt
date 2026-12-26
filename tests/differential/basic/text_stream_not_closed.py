"""Purpose: a text stream that nobody closes still writes its text.

The text waits in the stream and not in its buffer, so only the end of the
stream object can write it. The last one ends with the program.
"""

import io
import os
import tempfile

path = os.path.join(tempfile.mkdtemp(), "data")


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

at_exit = open(os.dup(1), "w")
at_exit.write("after the end\n")
print("end")
