"""Purpose: _collections.OrderedDict matches CPython, with its order and its live views.

`_collections` is the provider under test, so the program imports it directly.
"""

import _weakref
import gc
import _collections
from _collections import OrderedDict, defaultdict


def attempt(label, operation):
    try:
        print(label, repr(operation()))
    except Exception as exc:
        print(label, type(exc).__name__, exc, exc.args)


print("type", OrderedDict, OrderedDict.__mro__, issubclass(OrderedDict, dict), OrderedDict.__module__)
print("generic", OrderedDict[int, str])
o = OrderedDict([("a", 1), ("b", 2)], c=3)
print("repr", o, OrderedDict(), str(o), isinstance(o, dict), len(o))
attempt("two arguments", lambda: OrderedDict({}, {}))
attempt("bad pair", lambda: OrderedDict([(1, 2, 3)]))
attempt("not iterable", lambda: OrderedDict(5))
attempt("missing", lambda: o["z"])
attempt("missing delete", lambda: o.__delitem__("z"))
attempt("unhashable", lambda: o.__setitem__([], 1))

o.move_to_end("a")
print("move to end", list(o))
o.move_to_end("c", last=False)
print("move to front", list(o), dict(o), [*o.items()])
o.move_to_end("c", False)
o.move_to_end("a", True)
print("move in place", list(o))
attempt("move missing", lambda: o.move_to_end("z"))
attempt("move empty", lambda: OrderedDict().move_to_end("z"))
o["d"] = 4
o["b"] = 20
print("append and replace", o)
print("popitem", o.popitem(), o.popitem(last=False), o.popitem(False), o)
attempt("popitem empty", lambda: OrderedDict().popitem())
o = OrderedDict.fromkeys("abcde")
print("pop", o.pop("c"), o.pop("z", 9), o)
attempt("pop missing", lambda: o.pop("z"))
attempt("pop keyword", lambda: o.pop(key="z", default=5))
print("setdefault", o.setdefault("a", 1), o.setdefault("y", 2), o.setdefault("w"), o.setdefault(key="v", default=3), o)
del o["b"]
o["b"] = "again"
print("delete and add", list(o), list(reversed(o)))

for n in range(200):
    o[n] = n
    o.move_to_end(n, last=n % 3 == 0)
    if n % 2:
        o.popitem(last=n % 4 == 1)
print("many", len(o), list(o)[:6], list(o)[-6:], list(reversed(o))[:3], sum(k for k in o if isinstance(k, int)))
queue = OrderedDict.fromkeys(range(5000))
total = 0
while len(queue) > 1:
    first = next(iter(queue))
    queue.move_to_end(first)
    total += queue.popitem(last=False)[0]
print("queue", total, queue)



def pinned(direction, count=100_000):
    """Delete beside a key that stays. Each step must not read the deleted keys."""
    table = OrderedDict.fromkeys(range(count))
    while len(table) > 1:
        step = direction(table)
        next(step)
        del table[next(step)]
    return list(table)


print("pinned end", pinned(iter), pinned(reversed))


def plain(table, taken):
    """An iterator of the plain dict and the keys that it gave."""
    step = dict.__iter__(table)
    print("plain", [next(step) for _ in range(taken)])
    return step


o = OrderedDict(a=1, b=2)
step = plain(o, 2)
del o["b"]
o["c"] = 3
attempt("plain after replace", lambda: list(step))
o = OrderedDict(a=1, b=2, c=3)
step = plain(o, 2)
del o["c"], o["b"]
o["d"] = o["e"] = 4
attempt("plain step", lambda: next(step))
attempt("plain end", lambda: next(step))
o = OrderedDict(a=1, b=2, c=3)
step = plain(o, 1)
o.move_to_end("b")
o.move_to_end("c", last=False)
print("plain order", list(step), [*dict.keys(o)], list(dict.__reversed__(o)))
class Backward(dict):
    def __reversed__(self):
        return iter(["own", *super().__reversed__()])


print("super reversed", [*reversed(Backward(a=1, b=2))])
print("moved order", o.keys(), o.items(), o.values(), [*o.keys()], dict(o), {**o})
print("popped by dict", dict.popitem(o))
attempt("removed by dict copy", lambda: dict(o))
attempt("removed by dict", lambda: list(o.items()))
attempt("removed by dict repr", lambda: repr(o))
o = OrderedDict(a=1, b=2)
step = iter(o)
dict.__setitem__(o, "c", 3)
attempt("size", lambda: next(step))
attempt("size again", lambda: next(step))
print("added by dict", list(o), len(o), "c" in o, o.pop("c", "absent"), list(reversed(o)))
o["c"] = 4
print("added to the order", o)


def replaced():
    """A plain dict method leaves the old place of "a" in the order."""
    table = OrderedDict(a=1, b=2)
    dict.__delitem__(table, "a")
    table["a"] = 9
    return table


def some(steps):
    """The first keys. The old place of "a" can lead a step back to the new one
    for ever, in CPython too."""
    return [key for _, key in zip(range(9), steps)]


o = replaced()
print("replaced by dict", some(o), some(reversed(o)), some(o.items()), len(o))
attempt("replaced copy", lambda: some(o.copy()))
attempt("replaced equal", lambda: o == OrderedDict(b=2, a=9))
print("replaced first", o.popitem(last=False), len(o))
attempt("replaced rest", lambda: some(o))
attempt("replaced popitem", lambda: o.popitem(last=False))
o = replaced()
o.move_to_end("a", last=False)
print("replaced move", some(o), some(reversed(o)))
o = replaced()
for number in range(20):
    o[number] = number
print("replaced and grown", some(o), some(reversed(o)))
o = OrderedDict(a=1, b=2)
dict.__delitem__(o, "a")


def grow():
    for number in range(20):
        o[number] = number


attempt("grown without a key", grow)
attempt("popitem without a key", lambda: o.popitem(last=False))
attempt("iterate without a key", lambda: some(o))
print("back without a key", len(o), some(reversed(o)), some(dict.keys(o)))


def lost():
    """The key 0 rebuilds the storage after "a" left the dict alone."""
    table = OrderedDict(a=1, b=2)
    dict.__delitem__(table, "a")
    table[0] = 0
    return table


o = lost()
print("lost", some(o), some(reversed(o)), len(o), "a" in o)
attempt("lost values", lambda: some(o.values()))
o.move_to_end("a")
print("lost moved", some(o))
o[1] = 1
attempt("key at the place of a lost key", lambda: some(o))
attempt("back from that key", lambda: some(reversed(o)))
o = lost()
print("lost pop", o.pop("a", "absent"), some(o), o.pop("a", "absent"))
o = lost()
attempt("lost delete", lambda: o.__delitem__("a"))
print("after the lost delete", some(o))
o = OrderedDict(a=1, b=2)
step = iter(o)
dict.__delitem__(o, "a")
dict.__setitem__(o, "c", 3)
attempt("step without a key", lambda: next(step))
attempt("step after the error", lambda: next(step, "end"))


def returned(first, second):
    """`second` equals `first`, which left the dict alone, and takes its node."""
    table = OrderedDict([(first, 1), ("b", 2)])
    dict.__delitem__(table, first)
    table[second] = 9
    for n in range(4):
        table[f"n{n}"] = n
    return table


o = returned("".join(["old", "key"]), "".join(["old", "key"]))
print("equal key back", some(o), some(reversed(o)), o.popitem(), len(o))
o = OrderedDict([("a", 1), ("b", 2)])
dict.clear(o)
print("plain clear", len(o), end=" ")
attempt("iterate after the plain clear", lambda: some(o))
o["c"], o["d"], o["e"] = 3, 4, 5
attempt("iterate after new keys", lambda: some(o))
attempt("back after new keys", lambda: some(reversed(o)))
o = OrderedDict([("a", 1), ("b", 2)])
print("plain popitem", dict.popitem(o), len(o))
o["c"] = 3
attempt("iterate after the plain popitem", lambda: some(o))
o["d"] = 4
attempt("back after the plain popitem", lambda: some(reversed(o)))

o = OrderedDict(x=1, y=2)
drained = OrderedDict.fromkeys(range(6))
del drained[3], drained[2]
drained.popitem(last=False)
seen = []
while drained:
    key = next(reversed(drained))
    seen.append((key, next(iter(drained))))
    del drained[key]
drained["again"] = 1
print("drained", seen, drained, list(reversed(drained)), drained.popitem(last=False), drained)
print("view types", type(o.keys()), type(o.values()), type(o.items()), type(iter(o)), type(iter(o.items())), type(reversed(o.values())))
print("views", o.keys(), o.values(), o.items(), type(o.keys()).__mro__)
keys, values, items = o.keys(), o.values(), o.items()
o["z"] = 3
o.move_to_end("x")
print("live views", keys, values, items, len(keys), "z" in keys, ("y", 2) in items, 3 in values)
print("view iteration", list(keys), list(values), list(items), list(reversed(keys)), list(reversed(items)))
print("view set", sorted(keys & {"x", "q"}), sorted(keys | {"q"}), keys == {"x", "y", "z"}, items == o.items())
attempt("view hash", lambda: hash(keys))

i = iter(o)
print("iterator", next(i), i.__length_hint__() if hasattr(i, "__length_hint__") else None, i.__reduce__(), next(i), iter(i) is i)
i = iter(o)
next(i)
o["new"] = 1
attempt("iterator after add", lambda: next(i))
attempt("iterator after add again", lambda: next(i))
i = iter(o)
next(i)
o.move_to_end("y")
attempt("iterator after move", lambda: next(i))
i = iter(o.items())
o["y"] = "changed"
print("iterator after replace", list(i))
i = iter(o)
list(i)
o["late"] = 1
attempt("finished iterator", lambda: next(i, "end"))

a = OrderedDict([("p", 1), ("q", 2)])
b = OrderedDict([("q", 2), ("p", 1)])
print("equal", a == b, a == dict(b), dict(a) == b, a != b, a == a.copy(), a != dict(b), a == 1, a.__eq__(1))
attempt("less", lambda: a < b)
print("or", a | b, a | {"r": 3}, {"r": 3} | a, type({"r": 3} | a).__name__)
attempt("or pairs", lambda: a | [("s", 1)])
same = a
a |= [("s", 1)]
print("ior", a, a is same)
a.update([("t", 1)], u=2)
a.update({"p": 5})
print("update", a, a.update())
attempt("update two", lambda: a.update({}, {}))
print("reduce", a.__reduce__()[:4], list(a.__reduce__()[4]))
c = a.copy()
c.clear()
print("copy and clear", type(c), c, len(a), list(c.items()), c == {}, bool(c))
a.note = "kept"
print("attributes", a.__dict__, a.note, a.__reduce__()[2], a.copy().__dict__, _weakref.ref(a)() is a)


class Sub(OrderedDict):
    def __setitem__(self, key, value):
        print("setitem", key)
        super().__setitem__(key, value)

    def __missing__(self, key):
        return "missing " + key


s = Sub(k=1)
s.update(m=2)
print("subclass", s, s["none"], s.setdefault("n", 3), s.pop("k"), type(s.copy()), type(s | {}), s)
print("subclass fromkeys", Sub.fromkeys("ab", 0))
attempt("layout", lambda: type("Bad", (OrderedDict, defaultdict), {}))
attempt("layout with dict", lambda: type("Good", (OrderedDict, dict), {})(v=1))

o = OrderedDict()
o["self"] = o
print("recursive", o)


class Key:
    def __init__(self, name):
        self.name = name

    def __hash__(self):
        return 7

    def __eq__(self, other):
        return isinstance(other, Key) and self.name == other.name

    def __repr__(self):
        return self.name


o = returned(Key("old"), Key("old"))
print("equal object back", some(o), some(reversed(o)), o.popitem(), len(o))


class Refusing(Key):
    """Its comparison runs `act`, which can raise or change the dict."""

    act = None
    seen = []

    def __hash__(self):
        return 8

    def __eq__(self, other):
        Refusing.seen.append((self.name, str(other)))
        if Refusing.act is not None:
            Refusing.act()
        return isinstance(other, Refusing) and self.name == other.name


def once(act):
    def run():
        Refusing.act = None
        act()

    return run


def raising():
    raise ValueError("no comparison")


def changing():
    dict.__setitem__(o, "t", 0)
    dict.__delitem__(o, "t")


def adding_and_raising():
    dict.__setitem__(o, "x", 0)
    raising()


def replacing():
    dict.popitem(o)
    dict.__setitem__(o, "x", 7)


def replacing_and_raising():
    replacing()
    raising()


def grown(names, act):
    """The next key rebuilds the storage, and old nodes look for their rows."""
    global o
    first = [Refusing(name) for name in names]
    o = OrderedDict([(key, 1) for key in first] + [("b", 2)])
    for key in first:
        dict.__delitem__(o, key)
    for name in names:
        o[Refusing(name)] = 9
    # Five rows fill the first storage. Each name has taken two, and "b" one.
    for n in range(4 - 2 * len(names)):
        o[f"n{n}"] = n
    Refusing.seen.clear()
    Refusing.act = act
    try:
        o["last"] = 2
        print("stored", end=" ")
    except Exception as error:
        context = error.__context__
        print(type(error).__name__, error, type(context).__name__, end=" ")
    Refusing.act = None
    print(Refusing.seen, "last" in o, len(o), [str(k) for k in dict.__iter__(o)])


for label, act in (
    ("raising", once(raising)),
    ("changing", once(lambda: o.__setitem__("inner", 0))),
    ("adding and raising", once(adding_and_raising)),
    ("replacing", once(replacing)),
    ("replacing and raising", once(replacing_and_raising)),
    ("changing each time", changing),
):
    print(label, end=": ")
    grown(["old"], act)
    attempt("  keys after", lambda: some(o))
    attempt("  back after", lambda: some(reversed(o)))
for names in (["one", "two"], ["two", "one"]):
    print("two absent keys", end=": ")
    grown(names, None)
    print(some(o), some(reversed(o)))


class Moving:
    """Its hash changes, or its hash call moves the iterator."""

    value = 1
    act = None

    def __hash__(self):
        act, Moving.act = Moving.act, None
        if act is not None:
            print("inner step", act())
        return self.value

    def __repr__(self):
        return "moving"


moving = Moving()
o = OrderedDict([(moving, 1), ("b", 2), ("c", 3), ("d", 4)])
step = iter(o)
Moving.act = lambda: next(step)
print("step in a hash", next(step), list(step))
step = iter(OrderedDict([(moving, 1)]))
Moving.act = lambda: next(step)
print("last step in a hash", next(step, "end"), next(step, "end"))
moving.value = 2
attempt("iterate after a new hash", lambda: list(o))
attempt("copy after a new hash", o.copy)

k = [Key(n) for n in "abcd"]
o = OrderedDict.fromkeys(k, 0)
o.move_to_end(k[1])
o.move_to_end(k[2], last=False)
del o[k[0]]
o[Key("b")] = 5
print("colliding", o, k[0] in o, o[k[3]], o.popitem(last=False), o)


class Counted:
    """A key that counts its hash calls and can refuse one."""

    calls = 0
    refuse = False

    def __hash__(self):
        Counted.calls += 1
        if Counted.refuse:
            raise ValueError("no hash")
        return 11


def calls(label, operation):
    Counted.calls = 0
    result = len(operation())
    print("hash calls", label, result, Counted.calls)


o = OrderedDict([(Counted(), 1), ("other", 2)])
calls("keys", lambda: list(o))
calls("values", lambda: list(o.values()))
calls("items", lambda: list(o.items()))
calls("copy", o.copy)
step = iter(o)
Counted.refuse = True
attempt("refused hash", lambda: next(step))
attempt("after the refused hash", lambda: next(step, "end"))
Counted.refuse = False


class Again:
    """Its finalizer uses the iterator that released it."""

    def __del__(self):
        print("again", next(again, "end"))


table = OrderedDict(only=Again())
again = iter(table)
del table
print("last owner", next(again), next(again, "end"), next(again, "end"))


class Node:
    pass


node = Node()
node.table = OrderedDict(me=node)
probe = _weakref.ref(node)
del node
gc.collect()
print("cycle collected", probe() is None)



class Marked(OrderedDict):
    __reversed__ = None

    def __getitem__(self, key):
        return "marked"


marked = Marked(a=1)
dotted = [
    type("a.b", (kind,), {})(*arguments)
    for kind, arguments in (
        (OrderedDict, ()),
        (OrderedDict, ([("x", 1)],)),
        (defaultdict, (int,)),
        (_collections.deque, ([1],)),
    )
]
print("dotted", dotted)
print("overrides", marked, marked.copy() == {"a": "marked"}, dict(marked))
attempt("not reversible", lambda: reversed(marked))

# HF-1421 owns the `_molt` names that every compiled module holds.
names = sorted(name for name in vars(_collections) if name[:2] != "__" and name[:5] != "_molt")
print("names", names, hasattr(_collections, "__all__"))
# The types are spelled out: a name read at run time would open every attribute.
for kind in (
    OrderedDict,
    defaultdict,
    _collections.deque,
    _collections._deque_iterator,
    _collections._deque_reverse_iterator,
    _collections._tuplegetter,
):
    attempt(repr(kind), lambda: object.__new__(kind))
