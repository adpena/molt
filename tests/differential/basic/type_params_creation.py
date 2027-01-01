"""Purpose: PEP 695 objects as the compiler creates them, without typing helpers.

The first part must run before anything imports typing: a function or an alias
with type parameters leaves typing unimported, and a generic class imports it
while the class statement runs.
"""

import gc
import sys
import weakref


def recursive[T: list[T]](value: T) -> T:
    return value


type Plain = int
type Nested[K, V] = dict[K, list[V]]

(T,) = recursive.__type_params__
print("bound", T, T.__bound__, T.__bound__ is T.__bound__, T.__constraints__)
print("alias", Plain, Plain.__value__, Plain.__type_params__, Nested.__type_params__)
print("typing after function and alias", "typing" in sys.modules)


class First[A]:
    pass


print("typing after class", "typing" in sys.modules)
print(First.__orig_bases__, First.__type_params__, First.__parameters__, First[int])
print(First.__mro__, First.__type_params__[0].__module__)


# A bound that names its own parameter is a cycle through the evaluator.
def cycle():
    def local[C: list[C]]():
        pass

    (parameter,) = local.__type_params__
    parameter.__bound__
    return weakref.ref(parameter)


dead = cycle()
gc.collect()
print("cycle freed", dead() is None)


# Before 3.14 the compiler folds constants first. A tuple of constants is then
# one constant, so it is a bound and not a list of constraints.
def constants[
    A: ("A", "B"),
    B: (None, None),
    C: (1, 2),
    D: (),
    E: (int, "B"),
    F: (int, str),
    G: ((1, 2), "x"),
    H: (-1, +2.5),
    I: (not None, ~7),
    J: (__debug__, ...),
    K: ([1], 2),
    L: (int,),
    M: ("only",),
    N: "text",
    O: (f"{1}", "x"),
    P: (1, *(2, 3)),
    Q: (1 if 1 else 2, 3),
]():
    pass


for parameter in constants.__type_params__:
    print(parameter, repr(parameter.__bound__), repr(parameter.__constraints__))


# Names. The parameter and the alias keep the name of the source. The binding
# in the class is the private one.
class Owner:
    type __Hidden = int
    type Member[__U: list[__U]] = tuple[__U, int]

    def method[__T: list[__T]](self, value: __T) -> __T:
        return value

    class __Inner[__W]:
        seen = __W


hidden = Owner._Owner__Hidden
print("private alias", hidden, hidden.__name__, hidden.__value__, hidden.__module__)
print(Owner.Member, Owner.Member.__name__, Owner.Member.__type_params__)
(U,) = Owner.Member.__type_params__
print(U.__name__, U.__bound__, Owner.Member.__value__)
(T,) = Owner.method.__type_params__
print("private parameter", T, T.__name__, T.__bound__)
print(Owner.method.__annotations__)
inner = Owner._Owner__Inner
print(inner.__name__, inner.__type_params__, inner.seen, inner.__orig_bases__)


def function_alias():
    type Local = int
    return Local


print("function alias", function_alias(), getattr(function_alias(), "__qualname__", "none"))
print("class alias", Owner.Member, getattr(Owner.Member, "__qualname__", "none"))


# Variance is inferred for the syntax.
def kinds[X, **P, *Ts]():
    pass


for parameter in kinds.__type_params__:
    print(
        type(parameter).__name__,
        repr(parameter),
        getattr(parameter, "__infer_variance__", "none"),
        getattr(parameter, "__covariant__", "none"),
        getattr(parameter, "__contravariant__", "none"),
        parameter.__module__,
        hasattr(parameter, "__bound__") and parameter.__bound__,
    )


# The namespace of the class comes before the parameter in an alias value.
class Shadow:
    T = str
    type A[T] = T
    type B[T: T] = T


print("shadow", Shadow.A.__value__, Shadow.B.__value__, Shadow.B.__type_params__[0].__bound__)


# The base of a generic class. A star parameter is unpacked.
class Many[X, *Ts, **P](dict):
    own = __type_params__


print(Many.__orig_bases__, Many.__bases__)
print(Many.own is Many.__type_params__, Many.__parameters__)


def decorate(value):
    print("decorator sees", value.__type_params__)
    return value


@decorate
class Seen[T]:
    pass


@decorate
def seen[T]():
    pass


# The class statement calls the current typing._GenericAlias with the runtime's
# own Generic.
import typing

real = typing._GenericAlias


class Spy(real, _root=True):
    def __init__(self, origin, args):
        print("generic base", origin, args)
        super().__init__(origin, args)


typing._GenericAlias = Spy
try:

    class Spied[T, *Ts]:
        pass

finally:
    typing._GenericAlias = real
print(Spied.__orig_bases__, type(Spied.__orig_bases__[0]).__name__)

typing._GenericAlias = lambda origin, args: First
try:

    class Replaced[T]:
        pass

finally:
    typing._GenericAlias = real
print("replaced base", Replaced.__bases__)


# A failed evaluator runs again. A success stays.
attempts = []


def later():
    attempts.append(len(attempts))
    if len(attempts) == 1:
        raise LookupError("first")
    return bytes


def retry[T: later(), U: (int, later())]():
    pass


first, second = retry.__type_params__
for parameter, name in ((first, "__bound__"), (first, "__bound__"), (second, "__constraints__")):
    try:
        print(name, getattr(parameter, name), attempts)
    except LookupError as error:
        print(name, "failed", error, attempts)


try:

    class Deleting[T]:
        del T

except NameError as error:
    print("delete in the class", error)


# The module of an alias is the module of its evaluator.
print(Plain.__module__, Nested.__module__)
