"""Purpose: objects, tuples and dicts that partial escape analysis keeps
virtual until they escape (design 79, V4d) keep one identity per path. A
return after a loop builds the last object, or returns None when the loop
never ran; a call, a store into another object and an identity test read the
object a callee may change. An object that a merge or a loop gives a second
name stays one object under both."""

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


def pair_kept():
    return seen[-1] is seen[-2]


def second_name(n, flag):
    t = (n, None)
    if n < 0:
        return None
    u = t if flag else None
    keep(t)
    keep(u)
    return pair_kept()


def second_name_first(n, flag):
    t = (n, None)
    if n < 0:
        return None
    u = t if flag else None
    keep(u)
    keep(t)
    return pair_kept()


def store_under_first_name(n, flag):
    p = Point(n, 0)
    if n < 0:
        return None
    q = p if flag else None
    p.x = n + 8
    if q is None:
        return "none"
    return q.x


def store_under_second_name(n, flag):
    p = Point(n, 0)
    q = None
    if flag:
        q = p
    if q is not None:
        q.x = n + 9
    return p.x


def previous_name(n):
    last = None
    same = 0
    for i in range(n):
        t = (i, None)
        if i % 3 == 0:
            last = t
        if i % 2:
            keep(t)
            keep(last)
            same += pair_kept()
    return same


def two_parameters(n, flag):
    t = (n, None)
    if n < 0:
        return None
    if flag:
        a, b = t, t
    else:
        a, b = None, t
    keep(a)
    keep(b)
    return pair_kept()


def held_then_read(n, flag):
    t = (n, None)
    box = (t, n)
    if n < 0:
        return None
    u = box[0] if flag else None
    keep(t)
    keep(u)
    return pair_kept()


def field_updated_in_a_loop(n):
    p = Point(1, 0)
    for i in range(n):
        p.y = p.x + p.y
        p.x = i
    return p.x, p.y


def field_read_before_its_loop_store(n):
    p = Point(7, 0)
    total = 0
    for _ in range(n):
        total += p.x
        p.x = 8
    return total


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
for n in (-1, 2):
    for flag in (True, False):
        print(
            "names",
            n,
            flag,
            second_name(n, flag),
            second_name_first(n, flag),
            store_under_first_name(n, flag),
            store_under_second_name(n, flag),
            two_parameters(n, flag),
            held_then_read(n, flag),
        )
print("previous", previous_name(12))
print("loop fields", field_updated_in_a_loop(5), field_read_before_its_loop_store(4))
