"""Purpose: Python classes over C types: reduction, operators, state, dispatch
and layout. Run it against the probe built for the selected CPython."""

import copy
import functools
import gc
import pickle
import weakref
from collections.abc import Callable
from typing import Any

import attribute_mutation_probe as probe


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


def state(value: Any) -> tuple[object, ...]:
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
    grows = kind.__basicsize__ - kind.__base__.__basicsize__
    print("layout", kind.__name__, grows, kind.__dictoffset__)
    wide = probe.widen(kind)()
    probe.fill_field(wide)
    print("layout", getattr(wide, "__dict__", {}) == {}, probe.field_intact(wide))
    wide.name = [1]
    print("layout", wide.name, probe.field_intact(wide))


# A variable-size base that the collector tracks.
class Vector(probe.Vector):
    pass


vector = Vector(1, "two", [3])
vector.own = vector
print("vector", len(vector), list(vector), Vector.__itemsize__, Vector.__dictoffset__)
print("vector", outcome(lambda: vector.__reduce_ex__(2)))
print("vector", outcome(lambda: type("Bad", (probe.Vector,), {"__slots__": ("x",)})))
reference = weakref.ref(vector) if Vector.__weakrefoffset__ else None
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
