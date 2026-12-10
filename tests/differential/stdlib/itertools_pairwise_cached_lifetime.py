"""Compare source and previously yielded operand lifetimes for CPython pairwise."""
from itertools import pairwise

TRACE = []
WRAPPER = None


class Value:
    def __init__(self, label, probe=False):
        self.label = label
        self.probe = probe

    def __del__(self):
        TRACE.append(f"value:{self.label}")
        if self.probe:
            TRACE.append(("value reentry", read(WRAPPER)))


class Source:
    def __init__(self, length, probe=None):
        self.position = 0
        self.length = length
        self.probe = probe

    def __iter__(self):
        TRACE.append("iter")
        return self

    def __next__(self):
        i = self.position
        self.position += 1
        TRACE.append(("pull", i))
        if i >= self.length:
            raise StopIteration
        return Value(i, self.probe == i)

    def __del__(self):
        TRACE.append("source release")
        TRACE.append(("source reentry", read(WRAPPER)))


def read(wrapper):
    out = next(wrapper, None)
    if out is None:
        return "end"
    return tuple(value.label for value in out)


def run(length, probe=None, keep_first=False):
    global WRAPPER
    TRACE.clear()
    WRAPPER = pairwise(Source(length, probe))
    held = next(WRAPPER, None) if keep_first else None
    if held is not None:
        TRACE.append(("held first", tuple(v.label for v in held)))
    for _ in range(length + 2):
        TRACE.append(("out", read(WRAPPER)))
    if held is not None:
        TRACE.append(("held still", tuple(v.label for v in held)))
    TRACE.append("before held release")
    del held
    TRACE.append("before wrapper release")
    wrapper, WRAPPER = WRAPPER, iter(())
    del wrapper
    TRACE.append("finished")
    return list(TRACE)


for args in [(0,), (1, 0), (2,), (3,), (3, None, True), (5, 0), (5, 0, True)]:
    print(args, run(*args))
