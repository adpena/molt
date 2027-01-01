"""Purpose: frozendict (3.15, PEP 814) construction, reads, equality, `|`
and immutability against CPython.

Defects caught: a frozendict built as a dict subclass or with dict's
mutators; equality that compares order or type with dict; a `|` that
returns the wrong type for either operand order; an `__ior__` that mutates
in place; `copy()` that copies an exact frozendict or keeps a subclass;
construction errors or immutability errors that differ from CPython.
"""

# MOLT_META: min_py=3.15


def report(label, action):
    try:
        print(label, action())
    except Exception as exc:
        print(label, type(exc).__name__, exc)


fd = frozendict({"b": 1}, a=2)
print(repr(fd), repr(frozendict()), str(frozendict(x=1)))
print(frozendict(), frozendict(()), frozendict(iter([("x", 1)])))
print(frozendict([("a", 1), ("a", 2)]), frozendict({"a": 1}, a=3, b=4))
print(frozendict.fromkeys("ab"), frozendict.fromkeys("ab", 0), frozendict.fromkeys([]))
report("one positional", lambda: frozendict({}, {}))
report("int source", lambda: frozendict(5))
report("short pair", lambda: frozendict([(1,)]))
report("long pair", lambda: frozendict([("ab"), "c"]))
report("fromkeys no args", lambda: frozendict.fromkeys())

# Reads keep insertion order.
print(len(fd), "a" in fd, fd["a"], fd.get("z"), fd.get("z", 0))
print(list(fd), list(fd.keys()), list(fd.values()), list(fd.items()), list(reversed(fd)))
report("missing key", lambda: fd["z"])
print(type(fd.keys()).__name__, fd.keys() == {"a", "b"}, sorted(fd.items() | {("c", 3)}))

# The type: not a dict, a registered Mapping.
import collections.abc

print(frozendict.__base__, frozendict.__module__, issubclass(frozendict, dict), isinstance(fd, dict))
print(
    isinstance(fd, collections.abc.Mapping),
    isinstance(fd, collections.abc.MutableMapping),
    isinstance(fd, collections.abc.Hashable),
)
print(sorted(name for name in dir(frozendict) if not name.startswith("_")))
print(frozendict[str, int])

# Equality ignores order and compares with dict both ways.
print(fd == {"a": 2, "b": 1}, {"a": 2, "b": 1} == fd, fd == frozendict(a=2, b=1))
print(frozendict(a=1) == frozendict(a=1.0), frozendict(a=1) != {"a": 2}, fd != [("b", 1), ("a", 2)])
report("order", lambda: fd < fd)

# `|` builds a frozendict on the left and a dict on the right; no `__ior__`.
left = frozendict(a=1) | {"b": 2}
right = {"b": 2} | frozendict(a=1)
print(type(left).__name__, left, type(right).__name__, right)
report("or int", lambda: frozendict(a=1) | 1)
alias = fd
fd |= {"c": 3}
print(fd, alias, fd is alias, hasattr(frozendict, "__ior__"))
fd = alias

# copy() returns an exact frozendict itself; a subclass copies to frozendict.
class Sub(frozendict):
    pass


sub = Sub(a=1)
print(fd.copy() is fd, repr(sub), type(sub.copy()).__name__, sub.copy() == sub)
print(type(Sub.fromkeys("ab")).__name__, type(sub | {}).__name__, type({} | sub).__name__)

# No mutation: item protocol errors and absent mutators.
def assign():
    fd["c"] = 3


def delete():
    del fd["a"]


def set_attribute():
    fd.x = 1


report("assign", assign)
report("delete", delete)
report("setattr", set_attribute)
for method in ("update", "pop", "popitem", "setdefault", "clear", "__setitem__", "__delitem__"):
    print(method, hasattr(fd, method))
report("update", lambda: fd.update(c=3))
print(fd)
