"""Purpose: a `for x in xs` loop over an exact list sees every change to the
list's length that its body makes, directly or through a callee, because
CPython's list iterator reads the length at each step. An index read after
the list shrinks raises IndexError; it never reads past the live length."""


def grow_append():
    xs = [1, 2, 3]
    seen = []
    for x in xs:
        seen.append(x)
        if x < 3:
            xs.append(x + 10)
    return seen, xs


def shrink_pop():
    xs = [1, 2, 3, 4, 5, 6]
    seen = []
    for x in xs:
        seen.append(x)
        xs.pop()
    return seen, xs


def shrink_clear():
    xs = [1, 2, 3, 4]
    seen = []
    for x in xs:
        seen.append(x)
        xs.clear()
    return seen, xs


def grow_extend():
    xs = [1, 2]
    seen = []
    for x in xs:
        seen.append(x)
        if len(xs) < 6:
            xs.extend([x * 10, x * 100])
    return seen, xs


def shrink_del_slice():
    xs = list(range(8))
    seen = []
    for x in xs:
        seen.append(x)
        del xs[-2:]
    return seen, xs


def callee_pop(target):
    target.pop()


def callee_append(target, value):
    target.append(value)


def shrink_through_callee():
    xs = [1, 2, 3, 4, 5]
    seen = []
    for x in xs:
        seen.append(x)
        callee_pop(xs)
    return seen, xs


def grow_through_callee():
    xs = [1, 2]
    seen = []
    for x in xs:
        seen.append(x)
        if x < 4:
            callee_append(xs, x + 2)
    return seen, xs


def index_after_shrink(n):
    xs = [0] * n
    total = 0
    for i in range(n):
        if i == 2:
            xs.clear()
        total += xs[i]
    return total


def index_after_pop_in_while():
    xs = [5, 6, 7, 8]
    i = 0
    total = 0
    while i < len(xs):
        total += xs[i]
        xs.pop()
        i += 1
    return total, xs


def last_after_pop():
    xs = [1, 2, 3]
    n = len(xs)
    xs.pop()
    return xs[n - 1]


for case in (
    grow_append,
    shrink_pop,
    shrink_clear,
    grow_extend,
    shrink_del_slice,
    shrink_through_callee,
    grow_through_callee,
    index_after_pop_in_while,
):
    print(case.__name__, case())

for case, args in ((index_after_shrink, (6,)), (last_after_pop, ())):
    try:
        print(case.__name__, case(*args))
    except IndexError as exc:
        print(case.__name__, "IndexError", exc)
