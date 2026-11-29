"""Purpose: a `while i < n` loop whose bound has no proven type runs a fast
copy when the bound's word is an inline int, entered by one tag test; every
other bound (a float, a bool, a big int, an int subclass or an object with
its own comparison) runs the slow copy from the start. In the fast copy the
bound limits the counter, so the counter stays a machine int even where the
body stores it into an object field (struct_point). Each case pins a value
the two copies could get wrong."""


class Point:
    def __init__(self, x=0, y=0):
        self.x = x
        self.y = y


class Bigger(int):
    def __gt__(self, other):
        return int(self) - 1 > other


class Limit:
    def __init__(self, n):
        self.n = n
        self.calls = 0

    def __gt__(self, other):
        self.calls += 1
        return self.n > other


def count_to(n):
    i = 0
    while i < n:
        i += 1
    return i


def stored(n):
    i = 0
    last = None
    while i < n:
        p = Point(0, 0)
        p.x = i
        p.y = i + 1
        last = p
        i += 1
    return i, None if last is None else (last.x, last.y)


def accumulate(n):
    i = 0
    total = 0
    while i < n:
        total += i
        i += 1
    return total


def early(n, stop):
    i = 0
    p = None
    while i < n:
        p = Point(i, i)
        if i == stop:
            break
        i += 1
    return i, p.x if p is not None else None


for bound in (0, 1, 5, 1000, -3, True, False, 7.5, -0.5):
    print("count", repr(bound), count_to(bound), stored(bound), accumulate(bound))

# Bounds at and past the inline window and big ints leave through a break.
for bound in (2**46 - 1, 2**46, 2**63, 2**70, -(2**70)):
    print("early", bound, early(bound, 300))
print("subclass", count_to(Bigger(6)), stored(Bigger(3)))
limit = Limit(4)
print("object", count_to(limit), limit.calls)
limit = Limit(2)
print("object stored", stored(limit), limit.calls)
