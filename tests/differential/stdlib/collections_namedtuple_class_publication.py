# MOLT_META: stderr=exact
"""Purpose: differential coverage for the class object namedtuple publishes:
its metaclass, bases, namespace attributes, defaults, renaming, subclassing,
pattern matching and copy protocol."""

import copy
import sys
from collections import namedtuple

Point = namedtuple("Point", "x y", defaults=(0,), module=__name__)

print("type", type(Point).__name__, Point.__mro__[1].__name__)
print("names", Point.__name__, Point.__qualname__, Point.__module__ == __name__)
print("doc", Point.__doc__)
print("fields", Point._fields, Point._field_defaults)
print("match_args", Point.__match_args__)
print("slots", Point.__slots__)
print("has dict", hasattr(Point(1), "__dict__"))
print("field docs", Point.x.__doc__, "|", Point.y.__doc__)
print("make", Point._make([3, 4]), Point._make(iter((5, 6))))
print("default", Point(7))
print("replace", Point(1, 2)._replace(y=9))
if sys.version_info >= (3, 13):
    print("dunder replace", copy.replace(Point(1, 2), x=5))
print("getnewargs", Point(1, 2).__getnewargs__())
print("copy", copy.copy(Point(1, 2)), copy.deepcopy(Point([1], 2)))

try:
    Point(1, 2, 3)
except TypeError as exc:
    print("too many", type(exc).__name__)
try:
    Point(1, z=2)
except TypeError as exc:
    print("bad keyword", type(exc).__name__)
try:
    Point(1)._replace(z=1)
except (TypeError, ValueError) as exc:
    print("bad replace", type(exc).__name__, exc)

Renamed = namedtuple("Renamed", ["ok", "def", "ok", "_hidden"], rename=True)
print("renamed", Renamed._fields)


class Labeled(Point):
    __slots__ = ()

    def label(self):
        return f"<{self.x},{self.y}>"


labeled = Labeled(2, 3)
print("subclass", labeled, labeled.label(), isinstance(labeled, Point))
print("subclass mro", [cls.__name__ for cls in Labeled.__mro__])

match Point(4, 5):
    case Point(a, b):
        print("match", a, b)

print("hash eq", hash(Point(1, 2)) == hash((1, 2)), Point(1, 2) == (1, 2))
print("setattr refused", end=" ")
try:
    Point(1, 2).x = 3
except AttributeError:
    print("AttributeError")
