# MOLT_META: platforms=posix
"""Purpose: the line ends of stdin, and when stderr writes.

CPython gives sys.stdin the newline "\\n", so a carriage return is text, and
input() removes one line feed only. sys.stderr writes at each line end.
"""

import io
import os
import sys

reader, writer = os.pipe()
os.write(writer, b"abc\r\nde\rf\ng\r\nh\r\nij\rk\r\n\nlast\r")
os.close(writer)
os.dup2(reader, 0)
os.close(reader)
print([input(), input()], [sys.stdin.readline()], [next(sys.stdin)])
print([sys.stdin.read(2)], [input()], [input()], [input()], sys.stdin.newlines)
try:
    input()
except EOFError as error:
    print("EOFError", error)

for text in ("a\r", "a\n\n", "a\r\n", "a", "\n", "\r\n"):
    sys.stdin = io.StringIO(text, newline="")
    print([text], [input()])


class Source(io.StringIO):
    def readline(self, *size):
        return "own " + super().readline(*size)


sys.stdin = Source("line\n")
print([input()])


class Fixed:
    def __init__(self, line):
        self.line = line

    def readline(self, *size):
        return self.line


for line in ("", b"bytes\n", b"", 3, None):
    sys.stdin = Fixed(line)
    try:
        print([input()])
    except (EOFError, TypeError) as error:
        print(type(error).__name__, error)

# What a second descriptor sees shows when the stream writes.
reader, writer = os.pipe()
os.set_blocking(reader, False)
saved = os.dup(2)
os.dup2(writer, 2)
seen = []
for text in ("abc", "d\n", "e\rf", "g", "h\ni"):
    sys.stderr.write(text)
    try:
        seen.append(os.read(reader, 100))
    except BlockingIOError:
        seen.append(None)
sys.stderr.write("z")
sys.stderr.flush()
seen.append(os.read(reader, 100))
os.dup2(saved, 2)
print(seen, sys.stderr.line_buffering, sys.stderr.write_through)
