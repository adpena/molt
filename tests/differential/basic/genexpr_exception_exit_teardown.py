"""Purpose: an exception out of a generator expression under any(), all() or sum()
keeps the expression's frame until the traceback goes.

CPython attaches the generator frame to the traceback. The frame clears when
the except clause drops the exception, after the handler body runs, so
"caught" prints before either finalizer (3.13: a, b; 3.14 and 3.15: b, a,
the frame clear direction). Molt inlines any(), all() and sum() over a
generator expression, which removes the frame. The rewrite keeps the real
frame unless the binding analysis proves that neither `.0`
nor an item it binds can run a finalizer when released (design 20, "A
removed frame's exception exit"). The tuples of finalizable objects below
keep the frame; the `range` sections are admitted and raise from the
removed frame with nothing to finalize.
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

print("end")
