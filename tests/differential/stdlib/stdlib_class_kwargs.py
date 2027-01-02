"""Purpose: differential coverage for stdlib class kwargs."""

import collections

d = collections.deque(maxlen=2)
d.append(1)
d.append(2)
d.append(3)
print(list(d))

# `default_factory` is positional only: as a keyword it is an ordinary key.
dd = collections.defaultdict(default_factory=list)
print(dd.default_factory, dd)
try:
    dd["a"].append(1)
except KeyError as exc:
    print(type(exc).__name__, exc)

dd2 = collections.defaultdict(list, a=1, b=2)
dd2["c"].append(3)
print(dd2.default_factory, list(dd2.items()))

c = collections.Counter("aba", b=2)
print(c["a"], c["b"])
