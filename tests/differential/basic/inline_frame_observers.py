"""Purpose: an inlined frame-entering callee stays observable (HF-824, stage 7).

Each callee below enters a frame and can raise or read frames. The inliner
splices such a callee only with its frame kept observable (spliced_frames.md),
and only where no frame state stays on a callback point; elsewhere the build
names the refusal and the call stays. Either way, tracebacks through the
callee, sys._getframe() inside it, f_back to its caller and tb_frame f_locals
read as CPython's eager frames do. Raising callees run in loops whose handlers
catch each failure, and one escapes its caller, so exceptional edges are taken
many times. Lines print relative to each function's first line.
"""

import sys


def entries(tb):
    out = []
    while tb is not None:
        code = tb.tb_frame.f_code
        out.append((code.co_name, tb.tb_lineno - code.co_firstlineno))
        tb = tb.tb_next
    return out


def check(i):
    if i % 3 == 0:
        raise ValueError(i)
    return i * 2


def inner(seq, i):
    return seq[i]


def middle(seq, i):
    return inner(seq, i) + 1


def caller_of(x):
    frame = sys._getframe(1)
    return frame.f_code.co_name, frame.f_back is not None, x


def own_locals(a, b):
    total = a + b
    frame = sys._getframe()
    names = sorted(frame.f_locals)
    values = sorted((k, v) for k, v in frame.f_locals.items() if k != "frame")
    return frame.f_code.co_name, names, values, total


def fail(n):
    raise ValueError("bad")


def divide(x):
    q = 100 // x
    return q + 1


def outer(lo, hi):
    total = 0
    for i in range(lo, hi):
        total += divide(i)
    return total


def raising_in_loop(n):
    total = 0
    caught = []
    for i in range(n):
        try:
            total += check(i)
        except ValueError as exc:
            tb = exc.__traceback__
            callee = tb.tb_next.tb_frame
            caught.append((entries(tb), callee.f_locals.get("i")))
    return total, caught


def handled_fail(n):
    caught = []
    for i in range(n):
        try:
            fail(i)
        except ValueError as exc:
            tb = exc.__traceback__
            frame = tb.tb_next.tb_frame
            caught.append((entries(tb), frame.f_locals.get("n"), frame.f_back.f_code.co_name))
    return caught


def escaping_divide():
    try:
        outer(-2, 3)
    except ZeroDivisionError as exc:
        tb = exc.__traceback__.tb_next
        frame = tb.tb_next.tb_frame
        return entries(tb), sorted(frame.f_locals.items()), frame.f_back.f_code.co_name


def nested(seq):
    results = []
    for i in (0, 1, 7):
        try:
            results.append(middle(seq, i))
        except IndexError as exc:
            results.append(entries(exc.__traceback__))
    return results


def observers(n):
    seen = []
    for i in range(n):
        seen.append(caller_of(i))
        seen.append(own_locals(i, 1))
    return seen


total, caught = raising_in_loop(7)
print("total", total)
for row in caught:
    print("caught", row)
for row in nested([10, 20]):
    print("nested", row)
for row in observers(2):
    print("observer", row)
for row in handled_fail(3):
    print("handled", row)
print("outer", outer(1, 5))
print("escaping", escaping_divide())
