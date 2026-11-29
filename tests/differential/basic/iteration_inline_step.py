"""Unproven sequence-iterator steps against CPython (call_anatomy.md 4.5a).

Each loop iterates a value no type proves, so the compiled loop takes the
inline sequence iterator step for an exact list, compact int list, tuple or
unit-step range, and the runtime step for everything else and for every
exhaustion.
"""


def walk(iterables):
    out = []
    for it in iterables:
        for x in it:
            out.append(x)
    return out


def mutate_while_iterating(xs):
    seen = []
    for x in xs:
        seen.append(x)
        if x == 1:
            xs.append(99)
        if x == 99:
            xs.pop()
    return seen, xs


def clear_while_iterating(xs):
    seen = []
    for x in xs:
        seen.append(x)
        xs.clear()
    return seen


def resume_after_exhaustion(xs):
    it = iter(xs)
    first = [x for x in it]
    xs.append("late")
    second = [x for x in it]
    return first, second


class Tracked(list):
    pass


class Reversed(list):
    def __iter__(self):
        return iter(list(reversed(list(list.__iter__(self)))))


limit = (1 << 46) - 1
print(walk(([1, 2, 3], (4, 5), range(3), range(-2, 1), range(5, 5), range(5, 0))))
print(walk((range(limit - 2, limit), range(-limit, -limit + 2))))
print(walk((range(0, 10, 3), range(3, -3, -2), range(10 ** 20, 10 ** 20 + 2))))
print(walk(([10 ** 20, "s", None, 1.5], ("a",), [True, False])))
print(walk(({"k": 1, "j": 2}, {3, 4} - {4}, "ab", b"cd", bytearray(b"e"))))
print(walk((Tracked([7, 8]), Reversed([1, 2, 3]))))
print(mutate_while_iterating([0, 1, 2]))
print(clear_while_iterating([5, 6, 7]))
print(resume_after_exhaustion([1, 2]))


def chain(*iterables):
    for it in iterables:
        for elem in it:
            yield elem


total = 0
for x in chain(range(500), [1, 2], (3,)):
    total += x
print(total)
