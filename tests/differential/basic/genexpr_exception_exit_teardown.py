"""Purpose: an exception out of a generator expression under any(), all() or sum()
keeps the expression's frame until the traceback goes.

CPython attaches the generator frame to the traceback. The frame clears when
the except clause drops the exception, after the handler body runs, so
"caught" prints before either finalizer (3.13: a, b; 3.14 and 3.15: b, a,
the frame clear direction). Molt lowers any(), all() and sum() over a
generator expression as a loop over the real generator; TIR generator fusion
may splice the generator into that loop, and its frame states then give the
traceback the frame's bindings (spliced_frames.md). The `range` sections
raise with nothing to finalize.
"""


class T:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        print("  finalized", self.name)


class Stop(Exception):
    pass


def stop_at_b(x):
    if x.name == "b":
        raise Stop
    return x.name == "z"


print("any-raise")
try:
    any(stop_at_b(x) for x in (T("a"), T("b")))
except Stop:
    print("caught")

print("all-raise")
try:
    all(not stop_at_b(x) for x in (T("a"), T("b")))
except Stop:
    print("caught")

print("sum-raise-exact-int")
try:
    sum(len(x.name) for x in (T("a"), T(None)))
except TypeError:
    print("caught")

print("range-raise")
try:
    all(1 // (x - 2) for x in range(5))
except ZeroDivisionError:
    print("caught all")
try:
    any(0 * (1 // (x - 2)) for x in range(5))
except ZeroDivisionError:
    print("caught any")
try:
    sum(1 // (x - 2) for x in range(5))
except ZeroDivisionError:
    print("caught sum")

print("traceback-frames")


def frames(exc):
    """Each traceback entry's code name, and the raising frame's ``x``."""
    names = []
    tb = exc.__traceback__
    while tb is not None:
        names.append(tb.tb_frame.f_code.co_name)
        last = tb
        tb = tb.tb_next
    return names, last.tb_frame.f_locals.get("x")


try:
    any(1 // (x - 2) == 9 for x in range(5))
except ZeroDivisionError as exc:
    print("any", frames(exc))
try:
    all(1 // (x - 2) for x in range(5))
except ZeroDivisionError as exc:
    print("all", frames(exc))
try:
    sum(1 // (x - 2) for x in range(5))
except ZeroDivisionError as exc:
    print("sum", frames(exc))

print("end")
