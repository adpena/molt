"""Purpose: _collections._tuplegetter reads tuple storage, owns its doc and rebuilds.

`_collections` is imported directly: `import collections` needs lazy imports on 3.15.
"""

import _weakref
import gc
import sys
from _collections import _tuplegetter


class Point(tuple):
    field = _tuplegetter(0, "Alias for field number 0")

    def __getitem__(self, index):
        return "override"


class Doc:
    pass


class Index:
    def __index__(self):
        return 1


def failure(label, operation):
    try:
        print(label, "made", repr(operation()))
    except Exception as exc:
        print(label, type(exc).__name__, exc)


field = vars(Point)["field"]
print("class", _tuplegetter.__module__, _tuplegetter.__name__, _tuplegetter.__qualname__)
print("doc member", type(vars(_tuplegetter)["__doc__"]).__name__)
print("access", Point((7,)).field, Point((7,))[0], Point.field is field)
print("owner", field.__get__(None, Point) is field, field.__get__((3, 4)))
print("index", _tuplegetter(Index(), "x").__get__((1, 2)), _tuplegetter(True, "x"))
for index in (-1, sys.maxsize):
    descriptor = _tuplegetter(index, "x")
    print("ordinal", descriptor.__reduce__()[1][0] == index)
    failure("range", lambda: descriptor.__get__((1,)))

failure("not a tuple", lambda: field.__get__([7]))
failure("no instance", lambda: field.__get__(None, None))
failure("no argument", lambda: field.__get__())
failure("three arguments", lambda: field.__get__(1, 2, 3))
failure("new none", lambda: _tuplegetter())
failure("new one", lambda: _tuplegetter(1))
failure("new three", lambda: _tuplegetter(1, 2, 3))
failure("new keyword", lambda: _tuplegetter(index=1, doc=2))
failure("new float", lambda: _tuplegetter(1.5, "x"))
failure("new wide", lambda: _tuplegetter(1 << 100, "x"))
failure("subclass", lambda: type("Sub", (_tuplegetter,), {}))
failure("set", lambda: setattr(Point((7,)), "field", 1))
failure("delete", lambda: delattr(Point((7,)), "field"))
failure("extra attribute", lambda: setattr(field, "other", 1))

print("repr", repr(field))
kind, arguments = field.__reduce__()
print("reduce", kind is _tuplegetter, arguments, kind(*arguments).__get__((42,)))
field.__doc__ = None
print("doc none", repr(field), None in gc.get_referents(field))
del field.__doc__
print("doc deleted", field.__doc__, repr(field), None in gc.get_referents(field))
failure("reduce without doc", field.__reduce__)
field.__doc__ = "again"
print("doc again", field.__doc__, repr(field))


def make_cycle():
    doc = Doc()
    descriptor = _tuplegetter(0, doc)
    doc.field = descriptor
    print("edge", doc in gc.get_referents(descriptor))
    return _weakref.ref(doc)


reference = make_cycle()
gc.collect()
print("cycle collected", reference() is None)
