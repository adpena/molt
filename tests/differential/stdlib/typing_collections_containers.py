"""Purpose: `typing` and `collections` import together, and the public containers work (HF-1385).

`collections/__init__.py` ignores a missing native name, so a provider that lacks one
fails here at `import typing`, not at the import of `collections`.
"""

import typing
from collections import Counter, OrderedDict, defaultdict, deque, namedtuple

Point = namedtuple("Point", "x y", defaults=[0])


class Edge(typing.NamedTuple):
    start: Point
    cost: int = 1


window: typing.Deque[int] = deque(maxlen=3)
for value in range(5):
    window.append(value)
window.appendleft(9)
print("deque", window, window.pop(), window.popleft(), list(window), list(reversed(window)))

groups: typing.DefaultDict[str, list] = defaultdict(list)
for word in "one two three four five six".split():
    groups[word[0]].append(word)
print("defaultdict", dict(groups), groups["z"], len(groups))

p = Point(3)
print("namedtuple", p, p.x + p.y, p._replace(y=4), p._asdict(), Point._fields, p == (3, 0))
edge = Edge(p)
print("typing.NamedTuple", edge, edge.cost, Edge.__annotations__.keys() == {"start", "cost"})

order = OrderedDict.fromkeys("abcd", 0)
order.move_to_end("b")
order.move_to_end("c", last=False)
print("OrderedDict", list(order), order.popitem(last=False), list(reversed(order)))
print("Counter", Counter("abracadabra").most_common(2))
print("same types", window.__class__ is deque, typing.get_origin(typing.Deque[int]) is deque, typing.get_origin(typing.DefaultDict[str, int]) is defaultdict)
