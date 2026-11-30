"""Purpose: fresh tuples and dicts that partial escape analysis keeps virtual
(design 79, V4) show every frame observer the binding CPython's frame holds:
f_locals in a loop, identity after an observation, a traceback's frame, and a
dict that escapes to another binding or out of the function."""

import sys


def observe():
    return sys._getframe(1).f_locals


def tuples(n):
    seen = []
    rv = None
    for i in range(n):
        rv = (i, None, i)
        a, b, c = rv
        if i == 2:
            local = observe()
            seen.append((local["rv"], local["a"], local["rv"] is rv))
    return seen, rv, a + c


def dicts(n):
    kept = None
    d = None
    for i in range(n):
        d = {"memo": None, "i": i}
        if i == 1:
            kept = d
    return kept, d, kept is d


def raising(n):
    t = None
    try:
        for i in range(n):
            t = (i, "x")
            if i == 3:
                raise ValueError(t)
    except ValueError as exc:
        frame_t = exc.__traceback__.tb_frame.f_locals["t"]
        return exc.args[0], t, frame_t is t
    return None


print(tuples(5))
print(dicts(4))
print(raising(6))
