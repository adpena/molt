# MOLT_META: stderr=exact backends=llvm,native platforms=posix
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
    bases = {"object address  ": 16, "object refcount ": 10, "object type     ": 16}
    for line in lines:
        field, _, raw = line.partition(": ")
        if field in bases:
            print(field, int(raw, bases[field]) > 0)
        else:
            print(line)


atexit.register(observe)
sys.stderr = None
sys.excepthook(ValueError, ValueError("suppressed"), None)
del sys.stderr
del sys.__stderr__

class Broken(ValueError):
    def __repr__(self):
        raise RuntimeError("no repr")


sys.excepthook(ValueError, None, None)
sys.excepthook(Broken, Broken("x"), None)
print("raising")
raise ValueError("lost stream")
