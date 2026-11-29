"""Purpose: keyword calls of proven callees that take *args or **kwargs bind
at compile time (HF-670): surplus positional values collect into a fresh
tuple and unmatched keywords into a fresh dict built at the call site, with
CPython's binding, ordering, freshness, release order and errors."""


def kw(a, **extra):
    return (a, extra)


def star(a, *rest, flag):
    return (a, rest, flag)


def both(a, /, b, *rest, c, **extra):
    return (a, b, rest, c, extra)


def keep(**extra):
    extra["seen"] = True
    return extra


def run(n):
    total = 0
    for i in range(n):
        a, extra = kw(i, x=1, y=2)
        total += a + extra["x"] + extra["y"]
        a, rest, flag = star(i, 3, 4, flag=5)
        total += a + sum(rest) + flag
    return total


print("loop", run(100))
print("kwargs order", kw(1, z=3, a_=1, m=2))
print("empty kwargs", kw(a=1))
print("positional-only name in kwargs", both(1, 2, a=9, c=3))
print("surplus into args", both(1, 2, 3, 4, c=5, d=6))
print("no surplus", star(1, flag=2))

first = keep(k=1)
second = keep(k=1)
print("fresh dict per call", first is not second, first, second)


class Noisy:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        print("release", self.name)


def consume(a, *rest, **extra):
    print("in callee", a.name, [r.name for r in rest], sorted(extra))


consume(Noisy("a"), Noisy("r1"), Noisy("r2"), k1=Noisy("k1"), k2=Noisy("k2"))
print("after release")


def evaluation(label, value):
    print("evaluate", label)
    return value


print(
    "evaluation order",
    both(
        evaluation("a", 1),
        evaluation("b", 2),
        evaluation("r", 3),
        z=evaluation("z", 4),
        c=evaluation("c", 5),
    ),
)


def attempt(label, thunk):
    try:
        print(label, thunk())
    except TypeError as exc:
        print(label, "TypeError", exc)


attempt("duplicate", lambda: kw(1, a=2))
attempt("missing kwonly", lambda: both(1, 2, z=3))
attempt("duplicate with args", lambda: both(1, 2, 3, b=4, c=5))
