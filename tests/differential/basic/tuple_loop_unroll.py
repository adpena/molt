"""Loops over function-built tuples and the range loops they expose.

A fused `chain(*iterables)` iterates the tuple of its arguments; each item's
range then drives an inner loop. Every case prints what CPython prints.
"""


def chain(*iterables):
    for it in iterables:
        for elem in it:
            yield elem


def chain_total(n: int) -> int:
    total = 0
    outer = 0
    while outer < n:
        for x in chain(range(5), range(3, 9, 2), range(10, 0, -3), range(0)):
            total += x
        outer += 1
    return total


def chain_items() -> list:
    return [x for x in chain(range(2), [7, 8], (9,), range(-2, -6, -1))]


def chain_break() -> list:
    seen = []
    for x in chain(range(4), range(100, 104)):
        if x == 2:
            continue
        if x == 102:
            break
        seen.append(x)
    return seen


def chain_raise() -> str:
    try:
        for x in chain(range(3), range(5, 8)):
            if x == 6:
                raise ValueError(f"stop at {x}")
    except ValueError as exc:
        return str(exc)
    return "no raise"


def literal_tuple(a: int, b: int, c: int) -> list:
    out = []
    for r in (range(a), range(b, a, -1), range(c)):
        for i in r:
            out.append(i * 10)
    return out


def tuple_items_kept() -> tuple:
    first = range(3)
    second = range(4, 6)
    pair = (first, second)
    count = 0
    for r in pair:
        for i in r:
            count += i
    return count, pair[0] is first, pair, len(pair[1])


def long_tuple() -> int:
    total = 0
    for r in (range(1), range(2), range(3), range(4), range(5)):
        for i in r:
            total += i
    return total


def shared_iterator() -> list:
    it = iter(range(6))
    first = []
    for x in it:
        first.append(x)
        if x == 2:
            break
    rest = [y for y in it]
    return [first, rest]


def nested_generator() -> int:
    def inner(n):
        for k in chain(range(n), range(n, 0, -1)):
            yield k * k

    return sum(chain(inner(3), inner(2)))


def wide_bounds() -> list:
    big = 2**62
    return list(chain(range(big, big + 3), range(-big, -big - 2, -1)))


print(chain_total(50))
print(chain_items())
print(chain_break())
print(chain_raise())
print(literal_tuple(3, 6, 2))
print(tuple_items_kept())
print(long_tuple())
print(shared_iterator())
print(nested_generator())
print(wide_bounds())
