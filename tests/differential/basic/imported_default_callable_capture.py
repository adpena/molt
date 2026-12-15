"""Purpose: an imported default callable survives rebinding of its source name."""

from operator import add


def call_default(left, right, fn=add):
    return fn(left, right)


add = None
print(call_default(20, 22))
print(call_default("left", "right"))
