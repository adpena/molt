"""Purpose: Python classes over C types: reduction, operators, state, dispatch
and layout. Run it against the probe built for the selected CPython."""

import copy
import contextvars
import functools
import gc
import pickle
import types
import weakref
from collections.abc import Callable

import attribute_mutation_probe._native as probe


def outcome(action: Callable[[], object]) -> object:
    try:
        return action()
    except Exception as error:
        return f"{type(error).__name__}: {error}"


# Copy, pickle and __reduce_ex__ use the class of the C object.
class Open(probe.Plain):
    pass


class Slotted(probe.Plain):
    __slots__ = ("s", "__dict__")


class Arguments(probe.Probe):
    def __new__(cls, *args: object):
        self = super().__new__(cls)
        self.args = args
        return self

    def __getnewargs__(self):
        return (3, 4)

    def __getstate__(self):
        return {"k": 1}


class Default(probe.Probe):
    pass


class Reduced(probe.Probe):
    def __reduce__(self):
        return Reduced, (), {"reduced": True}


def state(value: object) -> tuple[object, ...]:
    return type(value).__name__, value.__dict__, getattr(value, "s", None)


opened = Open()
opened.a = 1
slotted = Slotted()
slotted.s = 1
slotted.d = 2
for value in (opened, slotted, Arguments(9), Reduced()):
    print("copy", state(copy.copy(value)), state(copy.deepcopy(value)))
    for protocol in range(2, 6):
        print("pickle", protocol, state(pickle.loads(pickle.dumps(value, protocol))))
print("pickle", 0, outcome(lambda: pickle.dumps(opened, 0)))
constructor, *rest = Arguments(9).__reduce_ex__(2)
print("newobj", constructor.__name__, rest)
for action in (copy.copy, pickle.dumps, lambda value: value.__reduce_ex__(2)):
    print("hidden", outcome(lambda: action(Default())))
print("class", pickle.loads(pickle.dumps(probe.Plain)) is probe.Plain)
many = pickle.loads(pickle.dumps([Arguments(n) for n in range(50)]))
print("many", {type(value) for value in many} == {Arguments}, many[7].args)


# Binary operators, reflected and in place, and comparisons.
class Operators(probe.Plain):
    def __add__(self, other: object):
        return "add", other

    def __radd__(self, other: object):
        return "radd", other

    def __iadd__(self, other: object):
        self.total = other
        return self

    def __mul__(self, other: object):
        return NotImplemented

    def __pow__(self, other: object, modulus: object = None):
        return "pow", other, modulus

    def __rpow__(self, other: object):
        return "rpow", other

    def __matmul__(self, other: object):
        return "matmul", other

    def __eq__(self, other: object):
        return other == "same"

    def __lt__(self, other: object):
        return "lt"

    __hash__ = None


class Derived(Operators):
    def __radd__(self, other: object):
        return "derived radd"


value = Operators()
print("binary", value + 1, 1 + value, value**2, 2**value, pow(value, 2, 3), value @ 1)
print("subclass", value + Derived())
print("missing", outcome(lambda: value * 2), outcome(lambda: value - 1))
print("compare", value == "same", value == 1, value != 1, value < 1, 1 > value)
same = value
value += 5
print("in place", value is same, value.total)


class NumberChild(probe.Number):
    pass


class JoinedChild(probe.Joined):
    def __radd__(self, other: object):
        return "joined radd"


class Right:
    def __radd__(self, other: object):
        return "right radd"

    def __rmul__(self, other: object):
        return "right rmul"


for kind in (probe.Number, NumberChild):
    value = kind()
    print(kind.__name__, value + 1, 1 + value, outcome(lambda: value + "text"))
    value += 2
    print(kind.__name__, value)
for kind in (probe.Joined, JoinedChild):
    value = kind()
    print(
        kind.__name__, value + 1, value * 3, 3 * value, value + Right(), value * Right()
    )
    print(kind.__name__, outcome(lambda: 1 + value), outcome(lambda: value * "x"))
    value += 2
    print(kind.__name__, value)


# The default state holds the dictionary and the slots.
class Empty(probe.Plain):
    __slots__ = ()


print("getstate", slotted.__getstate__(), opened.__getstate__(), Open().__getstate__())
print("getstate", Empty().__getstate__(), probe.Plain().__getstate__())
default = Default()
default.field = 7
print("getstate", default.__getstate__())


# A single dispatch reads the class of its first argument.
@functools.singledispatch
def dispatched(value: object) -> str:
    return "default"


dispatched.register(probe.Plain)(lambda value: "Plain")
dispatched.register(Slotted)(lambda value: "Slotted")
for value in (1, probe.Plain(), Open(), Slotted(), Default()):
    print("dispatch", type(value).__name__, dispatched(value))


# The dictionary is before the head, so a C subtype cannot reach it.
class Two(probe.Probe):
    __slots__ = ("a", "b", "__weakref__")


for kind in (
    Open,
    Two,
    probe.managed_type(),
    type("Child", (probe.managed_type(),), {}),
):
    wide = probe.widen(kind)()
    probe.fill_field(wide)
    print("layout", kind.__name__, getattr(wide, "__dict__", {}) == {})
    print("layout", probe.field_intact(wide))
    wide.name = [1]
    print("layout", wide.name, probe.field_intact(wide))
replaced = Open()
replaced.old = 1
replaced.__dict__ = {"new": 2}
print("layout", replaced.new, hasattr(replaced, "old"), vars(replaced))


# A variable-size base that the collector tracks.
class Vector(probe.Vector):
    pass


vector = Vector(1, "two", [3])
vector.own = vector
print("vector", len(vector), list(vector), vector.own is vector)
print("vector", outcome(lambda: vector.__reduce_ex__(2)))
print("vector", outcome(lambda: type("Bad", (probe.Vector,), {"__slots__": ("x",)})))
cycle = Vector([])
cycle[0].append(cycle)
ended = []
cycle.ender = weakref.finalize(type("Key", (), {})(), ended.append, "key")


class Finalized(probe.Vector):
    def __del__(self):
        ended.append(len(self))


looped = Finalized([], 2)
looped[0].append(looped)
looped.own = looped
del looped
gc.collect()
print("cycle", ended)


# A change of the class reads the layout of the C object.
class Other(probe.Plain):
    pass


changed = Open()
changed.kept = 1
changed.__class__ = Other
print("class", type(changed) is Other, changed.kept, isinstance(changed, Open))
print("class", outcome(lambda: setattr(changed, "__class__", Default)))
print("class", outcome(lambda: setattr(changed, "__class__", 1)))


# The default text of an object names its type, and so do the errors.
def text(value: object) -> tuple[str, bool]:
    default = object.__repr__(value)
    return default.partition(" at ")[0], repr(value) == default


managed = probe.managed_type()
print("name", text(probe.Plain()), text(Open()), text(managed()))
managed.__module__ = "elsewhere"
managed.__qualname__ = "Outer.Managed"
print("name", text(managed()), managed)
for value in (probe.Plain(), Open(), managed()):
    kind = type(value)
    print("name", kind.__name__, kind.__qualname__, kind.__module__)
    print("name", outcome(lambda: len(value)), outcome(lambda: value + 1))


# A class of these bases is right, or it is refused. It never exists with the
# metaclass `type`.
def right_metaclass(make: Callable[[], object]) -> bool:
    try:
        return type(make()) is probe.Meta
    except TypeError:
        return True


def statement() -> object:
    class Statement(probe.WithMeta):
        pass

    return Statement


def keyword() -> object:
    class Keyword(metaclass=probe.Meta):
        pass

    return Keyword


print("metaclass", type(probe.WithMeta) is probe.Meta)
print("metaclass", right_metaclass(lambda: type("Called", (probe.WithMeta,), {})))
print("metaclass", right_metaclass(statement), right_metaclass(keyword))
print("metaclass", right_metaclass(lambda: probe.Meta("Direct", (), {})))
print("metaclass", right_metaclass(lambda: type.__new__(probe.Meta, "New", (), {})))
print("metaclass", outcome(lambda: probe.Meta.__init__(probe.WithMeta)))


# A type without Py_TPFLAGS_BASETYPE is refused with this text, whatever its
# storage. A C type over float that makes its own instances is a base.
class Scaled(probe.Scaled):
    pass


print("base", outcome(lambda: type("Bad", (probe.Final,), {})))
scaled = Scaled(1.5)
scaled.own = 2
print("base", type(scaled) is Scaled, isinstance(scaled, float), vars(scaled))


# A C type gives its arguments to the constructor slots of its base. A list has
# its own C struct. Molt refuses the other two: the runtime makes those values.
def right_value(make: Callable[[], object], expected: object) -> bool:
    try:
        return make() == expected
    except TypeError:
        return True


class ListedChild(probe.Listed):
    pass


# This C type over list states no constructor, so it inherits both slots.
class ExtendedChild(probe.Extended):
    pass


class ExtendedNew(probe.Extended):
    def __new__(cls, *values: object):
        return super().__new__(cls, *values)


for kind in (probe.Listed, ListedChild, probe.Extended, ExtendedChild, ExtendedNew):
    chained = kind("ab")
    chained.append(3)
    print("chain", type(chained) is kind, isinstance(chained, list), list(chained))
    chained.__init__((4,))
    print("chain", list(chained), len(kind()), outcome(lambda: kind(1)))
print("chain", right_value(lambda: dict(probe.Mapped({"a": 1}, b=2)), {"a": 1, "b": 2}))
print("chain", right_value(lambda: float(probe.Measured("1.5")), 1.5))


# The constructor slots of a builtin type take the C-API arguments.
class ListChild(list):
    pass


class NumberOverInt(int):
    def __new__(cls, value: int):
        return super().__new__(cls, value + 1)


for kind, arguments, keywords in (
    (bool, (5,), {}),
    (bytearray, ("a", "utf-8"), {}),
    (bytes, ((1, 2),), {}),
    (complex, (1, 2), {}),
    (contextvars.Context, (), {}),
    (contextvars.Token, (), {}),
    (dict, (((1, 2),),), {"a": 3}),
    (float, ("1.5",), {}),
    (frozenset, ("a",), {}),
    (int, ("7",), {"base": 8}),
    (list, ("ab",), {}),
    (range, (1, 5, 2), {}),
    (set, ("a",), {}),
    (slice, (1, 2), {}),
    (str, (b"a", "ascii"), {}),
    (tuple, ("ab",), {}),
    (type(None), (), {}),
    (type(NotImplemented), (), {}),
    (type(...), (), {}),
    (types.GenericAlias, (list, int), {}),
    (types.MappingProxyType, ({"a": 1},), {}),
    (ListChild, ("ab",), {}),
    (NumberOverInt, (1,), {}),
    (int, ("x",), {}),
    (list, (1,), {}),
    (type(None), (1,), {}),
):
    made = outcome(lambda: probe.construct(kind, arguments, keywords))
    print("slots", kind.__name__, type(made) is kind, outcome(lambda: made == made))
    if kind is not contextvars.Context:
        print("slots", made)
print("slots", probe.construct(contextvars.ContextVar, ("name",)).name)
print("slots", probe.construct(memoryview, (b"ab",)).tolist())
print("slots", probe.construct(types.MethodType, (len, "abc"))())
print("slots", probe.construct(types.ModuleType, ("name", "doc")).__doc__)
print("slots", probe.construct(staticmethod, (len,)).__func__ is len)
print("slots", probe.construct(classmethod, (len,)).__func__ is len)
