"""Purpose: frozendict (3.15, PEP 814) through pickle, copy and mapping
patterns against CPython.

Defects caught: a frozendict that pickles at protocols 0 and 1 (CPython
refuses) or loses its type, order or subclass at protocol 2 and above; a
wrong `__getnewargs__`; `copy.copy` that copies an exact frozendict;
`copy.deepcopy` that shares a mutable value or returns a dict; a mapping
pattern that refuses a frozendict, captures `**rest` as a frozendict, or
lets a sequence match `{}`.
"""

# MOLT_META: min_py=3.15

import copy
import pickle


class Sub(frozendict):
    pass


fd = frozendict(b=1, a=2)
print(fd.__getnewargs__(), type(fd.__getnewargs__()[0]).__name__)
for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
    try:
        loaded = pickle.loads(pickle.dumps(fd, protocol))
    except TypeError as exc:
        print(protocol, exc)
        continue
    print(protocol, type(loaded).__name__, list(loaded.items()), loaded == fd)
loaded = pickle.loads(pickle.dumps(Sub(a=1), pickle.HIGHEST_PROTOCOL))
print(type(loaded).__name__, loaded)
nested = frozendict(k=frozendict(j=[1]))
loaded = pickle.loads(pickle.dumps(nested, pickle.HIGHEST_PROTOCOL))
print(loaded, type(loaded["k"]).__name__)

# copy.copy returns the exact object; deepcopy copies mutable values.
print(copy.copy(fd) is fd)
shared = frozendict(a=[1])
deep = copy.deepcopy(shared)
print(type(deep).__name__, deep == shared, deep["a"] is shared["a"])
print(type(copy.copy(Sub(a=1))).__name__, type(copy.deepcopy(Sub(a=1))).__name__)

# Mapping patterns accept a frozendict; **rest is a dict.
def classify(subject):
    match subject:
        case {"kind": "point", "x": x, **rest}:
            return ("point", x, type(rest).__name__, rest)
        case {}:
            return ("mapping",)
        case [*items]:
            return ("sequence", items)
        case _:
            return ("other",)


print(classify(frozendict(kind="point", x=1, y=2)))
print(classify(frozendict()), classify(frozendict(kind="line")))
print(classify([1, 2]), classify(Sub(kind="point", x=3)))
