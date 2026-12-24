# MOLT_META: stderr=exact
"""An absent stderr dumps the uncaught value to fd 2. None suppresses display."""
import atexit
import os
import sys

reader, writer = os.pipe()
saved = os.dup(2)
os.dup2(writer, 2)
os.close(writer)


def observe():
    os.dup2(saved, 2)
    os.close(saved)
    data = os.read(reader, 4096)
    os.close(reader)
    lines = data.decode().splitlines()
    print(len(lines))
    for line, base in zip(lines[:3], (16, 10, 16)):
        field, _, raw = line.partition(": ")
        print(field, int(raw, base) > 0)
    for line in lines[3:]:
        print(line)


atexit.register(observe)
sys.stderr = None
sys.excepthook(ValueError, ValueError("suppressed"), None)
del sys.stderr
del sys.__stderr__
print("raising")
raise ValueError("lost stream")
