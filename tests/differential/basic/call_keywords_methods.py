"""Purpose: keyword calls of methods (HF-670): a method of an exact receiver
binds its keywords at compile time, any other method call binds them in the
runtime's vector entry, with CPython's binding, evaluation order, defaults,
release order and errors."""

trace = []


def note(label, value):
    trace.append(label)
    return value


class Point:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def moved(self, dx, dy):
        return Point(self.x + dx, self.y + dy)

    def scaled(self, factor, *, offset):
        return (self.x * factor + offset, self.y * factor + offset)

    def with_default(self, dx, dy=100):
        return (self.x + dx, self.y + dy)


def run(n):
    total = 0
    p = Point(1, 2)
    for i in range(n):
        q = p.moved(dy=i, dx=1)
        total += q.x + q.y
        total += p.scaled(2, offset=i)[0]
        total += p.with_default(dx=i)[1]
    return total


print("loop", run(100))

p = Point(3, 4)
trace.clear()
q = p.moved(dy=note("dy", 1), dx=note("dx", 2))
print("order", (q.x, q.y), trace)
print("kwonly", p.scaled(3, offset=1))
print("default", p.with_default(dx=1), p.with_default(1, dy=2))


class Other:
    def moved(self, dx, dy):
        return ("other", dx, dy)


# A receiver of unknown class: the vector entry binds the loaded method.
def unknown(receivers):
    return [r.moved(dy=1, dx=2) for r in receivers]


print("unknown receivers", [getattr(r, "x", r) for r in unknown([Point(0, 0), Other()])])
print("builtin methods", "a,b".split(sep=","), [3, 1, 2].copy().__len__(), "x".center(5, "*"))
print("sorted method", sorted([3, 1, 2], key=lambda v: -v))
items = [3, 1, 2]
items.sort(reverse=True)
print("list.sort", items)
print("dict.get", {"a": 1}.get("b", 0), "str.encode", "é".encode(encoding="utf-8", errors="strict"))


def attempt(label, thunk):
    try:
        result = thunk()
    except TypeError as exc:
        print(label, "TypeError", exc)
    else:
        print(label, result)


attempt("duplicate", lambda: p.moved(1, dx=2))
attempt("unknown keyword", lambda: p.moved(dx=1, dz=2))
attempt("missing", lambda: p.moved(dy=1))
attempt("kwonly missing", lambda: p.scaled(2))
attempt("unknown receiver duplicate", lambda: unknown([Other()]) and Other().moved(1, dx=2))


class Noisy:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        print("release", self.name)


class Sink:
    def take(self, a, b):
        print("in take", a.name, b.name)


Sink().take(b=Noisy("b"), a=Noisy("a"))
print("after release")
