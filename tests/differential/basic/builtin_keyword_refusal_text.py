"""Purpose: a native callable without keywords refuses one with the text of its
C parser, and an optional argument keeps the count of that parser.
"""

import operator
import types
import weakref


def show(label, call):
    try:
        print(label, call())
    except (TypeError, ValueError) as error:
        print(label, type(error).__name__, error)


class Items(list):
    pass


class Group(set):
    pass


class Real(float):
    pass


class Outer:
    class Inner:
        pass


# The method call names the declaring class. A bound method names its receiver.
index = Items().index
disjoint = Group().isdisjoint
show("list.index", lambda: [].index(value=1))
show("method call", lambda: Items().index(value=1))
show("bound subclass", lambda: index(value=1))
show("tuple.index", lambda: ().index(value=1))
show("no value", lambda: [].index())
show("four", lambda: ().index(1, 2, 3, 4))
show("start", lambda: [1, 2, 1].index(1, 1))
show("start and stop", lambda: (1, 2, 1).index(1, -2, 2))
show("bytes.maketrans", lambda: bytes.maketrans(b"a", to=b"b"))
show("bytearray.maketrans", lambda: bytearray.maketrans(frm=b"a", to=b"b"))
show("one table", lambda: bytes.maketrans(b"a"))
show("table", lambda: bytes.maketrans(b"a", b"b")[97])
show("isdisjoint", lambda: Group().isdisjoint(other=[]))
show("bound isdisjoint", lambda: disjoint(other=[]))
show("isdisjoint count", lambda: disjoint())
show("wrong receiver", lambda: set.isdisjoint([], []))
show("issubset", lambda: frozenset().issubset(other=[]))
show("symmetric_difference", lambda: set().symmetric_difference(1, 2))
show("union", lambda: frozenset().union(other=[]))
show("declared union", lambda: Group().union(other=[]))
show("packed", lambda: sorted({1}.union([2], [3])))
show("update", lambda: {}.update([], []))

# A class method always names its receiver.
hook = object.__dict__["__init_subclass__"]
show("hook keyword", lambda: Items.__init_subclass__(a=1))
show("hook count", lambda: Items.__init_subclass__(1))
show("explicit hook", lambda: hook(Items, 1))
show("subclass hook", lambda: Items.__subclasshook__())
show("nested subclass hook", lambda: Outer.Inner.__subclasshook__())
show("subclass hook of an instance", lambda: Outer.Inner().__subclasshook__())
show("fromhex", lambda: Real.fromhex())
show("explicit fromhex", lambda: float.__dict__["fromhex"](Real))
show("reduce", lambda: bytearray(b"a").__reduce_ex__())


def numbers():
    yield 1


# Callables that count their own arguments.
view = types.MappingProxyType({})
show("throw", lambda: numbers().throw())
show("throw keyword", lambda: numbers().throw(value=1))
show("get", lambda: view.get())
show("get three", lambda: view.get(1, 2, 3))
show("cell", lambda: types.CellType(1, 2))
show("method", lambda: types.MethodType(len))
show("filter", lambda: filter(None))
show("reversed", lambda: reversed())
show("range", lambda: range(1, 2, 3, 4))
show("itemgetter", lambda: operator.itemgetter())
show("attrgetter", lambda: operator.attrgetter())
show("methodcaller", lambda: operator.methodcaller())

# Functions of `builtins` take their parser from the same capture.
show("dir keyword", lambda: dir(other=1))
show("eval none", lambda: eval())
show("eval keyword", lambda: eval("1", other=1))
show("exec many", lambda: exec("", {}, {}, None, None))
show("sum none", lambda: sum())
show("sum keyword", lambda: sum([], other=1))
show("sum start", lambda: sum([1], start=2))
show("compile many", lambda: compile(1, 2, 3, 4, 5, 6, 7, 8, 9))
show("compile keyword", lambda: compile("1", "name", "eval", other=1))
show("open none", lambda: open())
show("cell keyword", lambda: types.CellType(value=1))
show("ref", lambda: weakref.ref())
show("ref three", lambda: weakref.ref(Items, 1, 2))
show("classmethod", lambda: classmethod())
show("super", lambda: super(1, 2, 3))
prop = property()
show("get slot", lambda: prop.__get__())
show("set slot", lambda: prop.__set__(1))
show("delete slot", lambda: prop.__delete__())
slot = types.FunctionType.__dict__["__code__"]
show("getset get", lambda: slot.__get__())
show("getset set", lambda: slot.__set__(1))
show("getset delete", lambda: slot.__delete__())
show("getset keyword", lambda: slot.__get__(a=1))
if hasattr(memoryview, "index"):
    window = memoryview(b"abcab")
    show("memoryview", lambda: window.index(97))
    show("memoryview start", lambda: window.index(97, -2))
    show("memoryview stop", lambda: window.index(97, 1, 3))
    show("memoryview clamp", lambda: window.index(97, -100, 100))
    show("memoryview bound", lambda: window.index(97, None))
