"""Purpose: _collections.deque matches CPython, also when an element calls back.

`_collections` is imported directly: `import collections` needs lazy imports on 3.15.
"""

import _weakref
import gc
from _collections import _deque_iterator, _deque_reverse_iterator, deque


def attempt(label, operation):
    try:
        print(label, repr(operation()))
    except Exception as exc:
        print(label, type(exc).__name__, exc)


class Sub(deque):
    pass


class Compare:
    """Runs an action when it is compared."""

    def __init__(self, action, answer=False):
        self.action = action
        self.answer = answer

    def __eq__(self, other):
        self.action()
        return self.answer

    def __repr__(self):
        self.action()
        return "Compare"


print("type", deque, deque.__name__, deque.__module__, deque.__hash__)
print("iterators", _deque_iterator, _deque_reverse_iterator)
print("make", deque(), deque("abc"), deque([1, 2, 3], 2), deque(maxlen=0), deque(iterable=(1, 2), maxlen=5))
attempt("three arguments", lambda: deque(1, 2, 3))
attempt("bad keyword", lambda: deque(other=1))
attempt("not iterable", lambda: deque(5))
attempt("negative maxlen", lambda: deque((), -1))
attempt("text maxlen", lambda: deque((), "2"))
attempt("wide maxlen", lambda: deque((), 1 << 100))
attempt("hash", lambda: hash(deque()))

d = deque([1, 2, 3])
print("init again", d.__init__("xy", 9), d, d.maxlen)
attempt("maxlen is fixed", lambda: setattr(d, "maxlen", 3))
attempt("no dict", lambda: setattr(d, "other", 3))
print("generic", deque[int])

d = deque(maxlen=3)
for value in range(5):
    d.append(value)
print("bounded append", d)
d.appendleft("l")
print("bounded appendleft", d)
d.extend("xyz!")
print("bounded extend", d)
d.extendleft("12")
print("bounded extendleft", d)
attempt("insert into full", lambda: d.insert(1, "no"))

d = deque(range(6))
print("ends", d.pop(), d.popleft(), d)
d.extend(d)
print("extend by itself", d)
d.extendleft(d)
print("extendleft by itself", d)
for steps in (1, -1, 3, 100, -100):
    d.rotate(steps)
    print("rotate", steps, d)
d.rotate()
d.reverse()
print("reverse", d, d.clear(), d)
attempt("pop empty", d.pop)
attempt("popleft empty", d.popleft)
d.rotate(4)

d = deque("abcdab")
for index in (0, 2, -100, 100, -1):
    d.insert(index, index)
print("insert", d)
print("count", d.count("a"), d.count("z"))
print("index", d.index("a"), d.index("a", 3), d.index("b", -4, 100))
attempt("index missing", lambda: d.index("a", 9))
attempt("index text", lambda: d.index("a", "x"))
d.remove("a")
print("remove", d)
attempt("remove missing", lambda: d.remove("zz"))
print("contains", "b" in d, "zz" in d, len(d), bool(d), bool(deque()))

d = deque(range(5))
print("items", d[0], d[-1], d[True])
d[1] = "one"
del d[-1]
print("assigned", d)
attempt("range", lambda: d[9])
attempt("assign range", lambda: d.__setitem__(-9, 1))
attempt("delete range", lambda: d.__delitem__(9))
attempt("slice", lambda: d[1:2])
attempt("text index", lambda: d["a"])
attempt("wide index", lambda: d[1 << 100])

a = deque([1, 2], 3)
print("add", a + deque([3, 4]), a * 2, 2 * a, a * 0, a * -1, deque([7]) * 4)
attempt("add list", lambda: a + [1])
attempt("multiply float", lambda: a * 1.5)


class Right:
    def __radd__(self, other):
        return "radd", len(other)

    def __rmul__(self, other):
        return "rmul", len(other)


class Doubled(deque):
    def __iter__(self):
        for item in super().__iter__():
            yield item * 2


match deque([1, 2, 3]):
    case {}:
        print("pattern mapping")
    case [first, *rest]:
        print("pattern sequence", first, rest)
    case _:
        print("pattern none")
match Doubled([1]):
    case [only]:
        print("pattern subclass", only)
    case _:
        print("pattern subclass none")
print("reflected operand", a + Right(), a * Right())
w = Doubled([1, 2])
print("own iteration", w, w == deque([2, 4]), w < deque([2, 5]), w[0], deque([0]) + w)
same = a
a += [5, 6]
print("iadd", a, same is a)
a *= 3
print("imul", a, same is a)
attempt("iadd number", lambda: a.__iadd__(5))
print("equal", deque([1, 2]) == deque([1, 2], 9), deque([1]) == [1], deque([1]) != deque([2]))
print("order", deque([1, 2]) < deque([1, 3]), deque([1]) <= deque([1]), deque([2]) > deque([1, 9]), deque([1]) >= deque([1, 0]))
attempt("order list", lambda: deque([1]) < [2])

s = Sub([1, 2], 4)
s.tag = "t"
print("subclass", s, s.copy(), s.copy().maxlen, type(s + s).__name__, type(s * 2).__name__)
print("reduce", deque([1]).__reduce__()[:3], list(deque([1]).__reduce__()[3]))
print("reduce maxlen", deque([1], 2).__reduce__()[:3])
print("reduce subclass", s.__reduce__()[1:3], s.__copy__())

d = deque([1, 2, 3])
i = iter(d)
print("iterator", type(i), i.__length_hint__(), next(i), i.__length_hint__(), list(i), list(i))
print("reversed", type(reversed(d)), list(reversed(d)))
print("iterator new", list(_deque_iterator(d, 1)), list(_deque_reverse_iterator(d, 2)))
attempt("iterator of list", lambda: _deque_iterator([1]))
i = iter(d)
next(i)
print("iterator reduce", i.__reduce__())
d.append(4)
attempt("append while iterating", lambda: next(i))
attempt("still broken", lambda: next(i))
i = iter(d)
d[0] = "changed"
print("assignment keeps it", next(i))

for name in ("count", "index", "remove", "__contains__"):
    d = deque()
    d.extend([Compare(d.clear), 2, 3])
    attempt("mutating " + name, lambda: getattr(d, name)(5))
    print(len(d))
for name in ("count", "index", "remove", "__contains__"):
    d = deque([Compare(lambda: d.__setitem__(1, "new")), "old"])
    print("replaced during", name, getattr(d, name)("new"), len(d))


def refuse():
    raise ValueError("comparison failed")


for name in ("count", "index", "remove", "__contains__"):
    d = deque([0, Compare(refuse), 2])
    attempt("failing " + name, lambda: getattr(d, name)(5))
    print(len(d), d[0], d[2])
d = deque()
d.extend([1, Compare(d.pop, True), 3])
attempt("mutating equal remove", lambda: d.remove(object()))
d = deque()
d.append(Compare(lambda: d.append(1)))
attempt("mutating repr", lambda: len(repr(d)) > 0)
d = deque([1])
d.append(d)
print("recursive", d)


def forever():
    yield 1
    raise KeyError("source failed")


d = deque()
attempt("failing source", lambda: d.extend(forever()))
print("kept", d)


class Node:
    pass


node = Node()
node.queue = deque([node])
probe = _weakref.ref(node)
queue = _weakref.ref(node.queue)
print("weak", queue() is node.queue)
del node
gc.collect()
print("cycle collected", probe() is None, queue() is None)
big = deque(range(1000))
big.rotate(333)
print("big", big[0], big[999], sum(big), len(big), big.index(332))
# CPython names the type by tp_name; the subclass has no module in it.
attempt("object new", lambda: object.__new__(deque))
attempt("object new subclass", lambda: object.__new__(Sub))
print("own new", deque.__new__(deque, 5), type(deque.__new__(Sub)) is Sub)
