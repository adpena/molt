"""Purpose: CPython parity for zero-argument super() whose receiver is a later subclass.

`Mid.compute` runs on exact `Mid`, `Leaf` and `Shadow` receivers; the compiler
may select the member per receiver class (design 78, S4 step 3). Each case must
match CPython: per-receiver selection in one loop, a subclass whose own
namespace shadows the name with data (super() still starts after `Mid`), a
later subclass that overrides an intermediate member, a wrong-arity call, and
an exception raised by the selected member.
"""


class Base:
    def compute(self, x):
        return x

    def fail(self, x):
        raise ValueError(f"fail {x} on {type(self).__name__}")


class Mid(Base):
    def compute(self, x):
        return super().compute(x) + 1

    def fail(self, x):
        return super().fail(x)

    def wrong(self):
        return super().compute(1, 2)


class Leaf(Mid):
    def compute(self, x):
        return super().compute(x) * 2


class Shadow(Mid):
    compute = 3


class Inner(Base):
    def compute(self, x):
        return x * 10


class Outer(Inner):
    def compute(self, x):
        return super().compute(x) + 7


def run_mixed(objects, n):
    total = 0
    for i in range(n):
        total += objects[i % len(objects)].compute(i)
    return total


print(run_mixed([Mid(), Leaf()], 1000))
print(run_mixed([Leaf()], 1000))
print(Mid.compute(Shadow(), 5))
print(Shadow.compute)
print(Outer().compute(4))

for receiver in (Mid(), Leaf()):
    try:
        receiver.fail(9)
    except ValueError as exc:
        print("caught", exc)
    try:
        receiver.wrong()
    except TypeError as exc:
        print("TypeError", "positional" in str(exc))
