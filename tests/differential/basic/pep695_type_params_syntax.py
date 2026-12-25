"""Purpose: differential coverage for PEP 695 type parameter syntax."""

from typing import Callable


class Box[T]:
    def __init__(self, value: T) -> None:
        self.value = value


def ident[T](value: T) -> T:
    return value


type Pair[T] = tuple[T, T]


boxed = Box[int](1)
print(boxed.value)
print(ident("ok"))
print(Pair[int])
print(getattr(Box, "__type_params__", None))
print(getattr(ident, "__type_params__", None))


events = []


def mark(name, value):
    events.append(name)
    return value


type LaterAlias = mark("alias", LaterValue)
print("alias before", events)
LaterValue = int
print("alias value", LaterAlias.__value__, events)
print("alias cached", LaterAlias.__value__, events)


class AliasOwner:
    type Member = LaterMember
    LaterMember = str


print("class alias", AliasOwner.Member.__value__)


class ConditionalAliasOwner:
    if True:
        type Member[T] = tuple[T, T]


print(
    "class control alias",
    ConditionalAliasOwner.Member[int],
    ConditionalAliasOwner.Member[int].__parameters__,
)


def local_alias_value():
    type LocalAlias = LaterLocal
    LaterLocal = float
    return LocalAlias.__value__


print("local alias", local_alias_value())

attempts = 0


def retry_value():
    global attempts
    attempts += 1
    if attempts == 1:
        raise ValueError("first")
    return bytes


type RetryAlias = retry_value()
for index in range(3):
    try:
        print("retry value", index, RetryAlias.__value__, attempts)
    except Exception as exc:
        print("retry error", index, type(exc).__name__, str(exc), attempts)


type Bounded[T: int, U: (str, bytes)] = tuple[T, U]
print("type param bound", Bounded.__type_params__[0].__bound__)
print("type param constraints", Bounded.__type_params__[1].__constraints__)

bound_attempts = 0


def retry_bound():
    global bound_attempts
    bound_attempts += 1
    if bound_attempts == 1:
        raise ValueError("bound first")
    return memoryview


type RetryBound[T: retry_bound()] = T
retry_parameter = RetryBound.__type_params__[0]
for index in range(3):
    try:
        print("retry bound", index, retry_parameter.__bound__, bound_attempts)
    except Exception as exc:
        print("retry bound error", index, type(exc).__name__, str(exc), bound_attempts)

type Variadic[*Ts] = tuple[*Ts]
type Callback[**P] = Callable[P, int]
print(
    "typevar kind",
    type(Pair.__type_params__[0]).__name__,
    type(Pair.__type_params__[0]).__qualname__,
)
print(
    "typevartuple kind",
    type(Variadic.__type_params__[0]).__name__,
    type(Variadic.__type_params__[0]).__qualname__,
)
print(
    "paramspec kind",
    type(Callback.__type_params__[0]).__name__,
    type(Callback.__type_params__[0]).__qualname__,
)


def variadic_generic():
    class Row[*Fields]:
        pass

    (fields,) = Row.__type_params__
    (base,) = Row.__orig_bases__
    (packed,) = base.__args__
    print("variadic generic", packed.__args__[0] is fields, packed is fields)


variadic_generic()


def scoped_alias():
    type Family[T: [lambda: T for T in (3, 4)]] = (T, [lambda: T for T in (1, 2)], T)
    (T,) = Family.__type_params__
    assert [read() for read in T.__bound__] == [4, 4]
    before, readers, after = Family.__value__
    assert before is T and after == 2
    assert [read() for read in readers] == [2, 2]
    print("alias cell", before is after, readers[0]())


scoped_alias()


# Applied aliases: repr lists the arguments; parameters are the residual ones.
type Pair[T] = tuple[T, T]
type Two[K, V] = dict[K, V]
print("applied repr", repr(Pair[int]), repr(Two[int, str]))
(parameter,) = Pair.__type_params__
print("applied parameters", Pair.__type_params__ == (parameter,), Pair[int].__parameters__,
      Pair[parameter].__parameters__ == (parameter,))


# A value that reads its own alias: the error is not cached and the next read retries.
depth = 0


def self_reading():
    global depth
    depth += 1
    if depth == 1:
        return SelfAlias.__value__
    return "recovered"


type SelfAlias = self_reading()
for index in range(2):
    try:
        print("reentrant read evaluates twice", index, SelfAlias.__value__, depth)
    except RecursionError:
        print("self read", index, "RecursionError")


# An evaluate_* callable remains live after caching. A failed constraint
# evaluation must not discard the callable or make the other fields eager.
import sys

if sys.version_info >= (3, 15):
    events.clear()

    def constraint():
        events.append("constraint")
        if len(events) == 1:
            raise LookupError("retry")
        return bytes

    type Deferred[T: (int, constraint()), U: mark("bound", str) = mark("default", None)] = mark("value", tuple[T, U])
    first, second = Deferred.__type_params__
    print("pending", first.has_default(), second.has_default(), events)
    try:
        print(first.__constraints__)
    except LookupError as exc:
        print(str(exc), events)
    print(first.__constraints__, first.__constraints__, events)
    print(second.__default__, second.__default__, second.__bound__, events)
    print(Deferred.__value__, Deferred.__value__, events)
    print(first.evaluate_constraints(), second.evaluate_bound(), second.evaluate_default())
    print(Deferred.evaluate_value(), events)
