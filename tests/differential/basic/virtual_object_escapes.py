"""Purpose: objects, tuples and dicts that partial escape analysis keeps
virtual until they escape (design 79, V4d) keep one identity per path. A
return after a loop builds the last object, or returns None when the loop
never ran; a call, a store into another object and an identity test read the
object a callee may change."""

import sys


class Point:
    def __init__(self, x, y):
        self.x = x
        self.y = y


def last_dict(n):
    d = None
    for i in range(n):
        d = {"memo": i}
    return d


def last_point(n):
    p = None
    for i in range(n):
        p = Point(i, -i)
    return p


def last_tuple(n):
    t = None
    for i in range(n):
        t = (i, None)
    return t


def observed_after_loop(n):
    t = None
    for i in range(n):
        t = (i, None)
    return t, sorted(sys._getframe().f_locals)


seen = []


def keep(obj):
    seen.append(obj)
    return len(seen)


def mutate(d):
    d["extra"] = len(d)


def escape_to_call(n):
    total = 0
    for i in range(n):
        d = {"memo": i}
        if i % 2:
            total += keep(d)
    return total


def escape_then_mutate(n):
    d = {"memo": n}
    mutate(d)
    return d


def stored_twice(n):
    box = []
    p = Point(n, n)
    box.append(p)
    box.append(p)
    return box[0] is box[1], box[0].x


def identity_after_observation(n):
    p = Point(n, 0)
    q = p
    observed = sys._getframe().f_locals["p"]
    return observed is p, q is p, keep(p) > 0


def escape_on_one_branch(n):
    t = (n, n + 1)
    if n % 2:
        return t
    a, b = t
    return a + b


for n in (0, 1, 4):
    print("dict", n, last_dict(n))
    p = last_point(n)
    print("point", n, None if p is None else (p.x, p.y))
    print("tuple", n, last_tuple(n))
    print("observed", n, observed_after_loop(n))
print("call", escape_to_call(6), [d["memo"] for d in seen])
print("mutate", escape_then_mutate(3))
print("stored", stored_twice(5))
print("identity", identity_after_observation(2))
print("branch", escape_on_one_branch(3), escape_on_one_branch(4))
