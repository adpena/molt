"""A loop binding's release decides where its frame homes are written.

When a generator's item is always a builtin scalar, releasing the previous
binding runs nothing, so a fused loop writes its homes only where an observer
can run. When an item may be an int subclass or an object with `__del__`, the
release runs Python code, and that code must see the frame's current locals.
"""

import sys

seen = []


class Noisy(int):
    def __del__(self):
        frame = sys._getframe(1)
        local = frame.f_locals
        seen.append(("noisy", int(self), frame.f_code.co_name, local.get("total"), local.get("elem")))


class Tracker:
    def __init__(self, n):
        self.n = n

    def __del__(self):
        seen.append(("tracker", self.n))


def chain(*iterables):
    for it in iterables:
        for elem in it:
            yield elem


def builtin_items() -> int:
    total = 0
    for x in chain(range(5), (None, 7, 8.5, "s")):
        if isinstance(x, int):
            total += x
    return total


def mixed_items() -> int:
    total = 0
    for x in chain(range(3), map(Noisy, [10, 20, 30])):
        total += x
    return total


def object_items() -> int:
    count = 0
    for x in chain(map(Tracker, [1, 2, 3]), range(2)):
        count += 1
    return count


print(builtin_items())
print(mixed_items())
print(object_items())
for entry in seen:
    print(entry)
