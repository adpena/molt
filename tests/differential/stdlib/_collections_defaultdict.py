"""Purpose: _collections.defaultdict matches CPython, also when a factory or key calls back.

`_collections` is imported directly: `import collections` needs lazy imports on 3.15.
"""

import _weakref
import gc
import sys
from _collections import defaultdict


def attempt(label, operation):
    try:
        print(label, repr(operation()))
    except Exception as exc:
        print(label, type(exc).__name__, exc, exc.args)


print("type", defaultdict, defaultdict.__mro__, defaultdict.__module__, defaultdict.__basicsize__ > dict.__basicsize__)
print("own names", sorted(name for name in vars(defaultdict) if name not in ("__doc__", "__getattribute__")))
print("generic", defaultdict[int, list])
d = defaultdict(list)
d["a"].append(1)
d["a"].append(2)
print("fill", d, len(d), d == {"a": [1, 2]}, isinstance(d, dict), "b" in d, d.get("b"), d.default_factory)
print("arguments", defaultdict(None, {"a": 1}, b=2), defaultdict(), defaultdict(int, [("x", 1)]), defaultdict(int, default_factory=5))
attempt("not callable", lambda: defaultdict(1))
attempt("two mappings", lambda: defaultdict(int, {}, {}))
attempt("no factory", lambda: defaultdict()["gone"])
attempt("no factory tuple", lambda: defaultdict(None)[1, 2])
attempt("unhashable", lambda: defaultdict(int)[[]])
attempt("missing", lambda: d.__missing__("made"))
attempt("missing keeps", lambda: (d.__missing__("a"), d["a"]) if sys.version_info >= (3, 13) else "older")
print("after", d)

d = defaultdict(int, a=1)
d.default_factory = str
print("assigned", d["s"] == "", d.default_factory)
d.default_factory = 7
print("any value", d.default_factory)
attempt("uncallable factory", lambda: d["t"])
del d.default_factory
print("deleted", d.default_factory, d)
attempt("deleted twice", lambda: delattr(d, "default_factory"))
attempt("deleted lookup", lambda: d["u"])
raw = defaultdict.__new__(defaultdict, 1, 2, x=3)
print("raw", raw, raw.default_factory)
attempt("object new", lambda: object.__new__(defaultdict))
attempt("dict new", lambda: dict.__new__(defaultdict))

d = defaultdict(int, b=1)
c = d.copy()
c["c"]
print("copy", type(c), c, d, c.default_factory, d.__copy__())
print("reduce", d.__reduce__()[:4], list(d.__reduce__()[4]), defaultdict().__reduce__()[:4])
print("or", d | {"z": 1}, {"z": 1} | d, d | defaultdict(str, y=2))
attempt("or list", lambda: d | [1])
attempt("or number", lambda: 1 | d)
same = d
d |= {"q": 3}
print("ior", d, d is same)
print("fromkeys", defaultdict.fromkeys("ab", 0))
print("methods", d.setdefault("n", 4), d.pop("n"), d.popitem(), sorted(d.keys()), list(d.values()), list(d.items()))
d.clear()
print("clear", d, bool(d))


class Sub(defaultdict):
    def __init__(self, *args):
        super().__init__(*args)
        self.tag = "t"

    def __setitem__(self, key, value):
        print("setitem", key, value)
        super().__setitem__(key, value)


s = Sub(int, {"a": 1})
print("subclass read", s["new"], s, s.tag, type(s.copy()), type(s | {}), s.copy().tag)


class Slots(defaultdict):
    __slots__ = ("extra",)


t = Slots(list)
t.extra = 9
t["k"].append(t.extra)
print("slots", t, t.extra, hasattr(t, "__dict__"))


class Conflict(defaultdict, dict):
    pass


print("order of bases", Conflict(int)["a"])
attempt("layout", lambda: type("Bad", (defaultdict, list), {}))

d = defaultdict()
d.default_factory = lambda: d
print("recursive", d["me"] is d, len(repr(d)) > 10)


class Loud:
    def __call__(self):
        return 1

    def __repr__(self):
        return "Loud(" + repr(holder) + ")"


holder = defaultdict(Loud())
print("factory repr", holder)


def refuse():
    raise LookupError("factory failed")


d = defaultdict(refuse)
attempt("factory error", lambda: d["x"])
print("not stored", dict(d))


def fills():
    d["x"] = "inner"
    return "outer"


d = defaultdict(fills)
print("factory stores", d["x"], dict(d))


class Counter:
    def __call__(self):
        return 42


factory = Counter()
probe = _weakref.ref(factory)
d = defaultdict(factory)
del factory
gc.collect()
print("only the dict owns the factory", probe() is d.default_factory, d[7], dict(d))
del d
gc.collect()
print("factory released", probe() is None)


class Node:
    pass


node = Node()
node.table = defaultdict(node.__class__, me=node)
node.table.default_factory = lambda node=node: node
probe = _weakref.ref(node)
attempt("weak", lambda: _weakref.ref(node.table)() is node.table)
del node
gc.collect()
print("cycle collected", probe() is None)
