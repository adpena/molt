"""Purpose: a text stream above a compressed file.

`gzip.open`, `bz2.open` and `lzma.open` in text mode are TextIOWrapper above a
stream that is written in Python.
"""

import bz2
import gzip
import io
import lzma
import os
import tempfile

LINES = ["line %d é\n" % number for number in range(3000)]
path = os.path.join(tempfile.mkdtemp(), "data")

for module in (gzip, bz2, lzma):
    with module.open(path, "wt", encoding="utf-8", newline="\r\n") as target:
        target.write(LINES[0])
        target.writelines(LINES[1:])
        print(module.__name__, type(target).__name__, target.encoding, target.closed)
    with module.open(path, "rb") as source:
        data = source.read()
    print(
        "  written",
        len(data),
        data[:12],
        data == "".join(LINES).replace("\n", "\r\n").encode(),
    )
    with module.open(path, "rt", encoding="utf-8") as source:
        print("  read", source.read(6), repr(source.readline()), repr(source.newlines))
        place = source.tell()
        rest = list(source)
        print("  rest", len(rest), rest == LINES[1:])
        source.seek(place)
        print("  again", repr(source.readline()), len(source.read()))
        inner = source.buffer
    print("  closed", source.closed, inner.closed)

# Two layers of a program: a text stream above a member of a memory file.
memory = io.BytesIO(gzip.compress("a\nb\n".encode()))
with io.TextIOWrapper(gzip.GzipFile(fileobj=memory), encoding="ascii") as source:
    print([line.rstrip() for line in source], memory.closed)
os.unlink(path)
