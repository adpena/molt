"""Purpose: membership (`in` / `not in`) dispatch over hash + sequence containers.

Regression for the MEMBERSHIP-FAMILY cluster:

  * #43 (P0 SIGSEGV, native): a `set`/`dict`/`list`/`tuple` built by a
    constructor op (`set_new`/`list_new`/`dict_new`/`tuple_new`/`frozenset_new`)
    was lifted to a type-aliasing `OpCode::Copy` passthrough, so the
    representation plan mistyped the container as its first *element* (e.g. the
    first `str` of a `set`). The native `contains` dispatch then called the wrong
    specialized intrinsic — `molt_str_contains` on a set/dict — which read the
    container's bytes as a string and faulted. `x not in {"raise", "ignore"}`
    (the `csv.DictWriter` `extrasaction` check) was the original crash.
  * #52 (P0 wrong-result, native): the same mistyping made a `dict` `in` for an
    absent key return the wrong value instead of crashing, depending on which
    wrong intrinsic the mistype selected.
  * #53 (P1 wrong-result, LLVM): `emit_containment` passed the membership
    operands swapped — `3 in [1, 2, 3]` called `molt_contains(3, [1,2,3])` and
    raised "argument of type 'int' is not iterable".

Must be byte-identical to CPython 3.14 on BOTH the native and llvm targets.
Covers the {const/runtime str, const/runtime int} item × {set/dict/list/tuple
literal + constructed} container × {present, absent} × {in, not in} matrix, plus
the const-string-set membership in a class `__init__` (the csv shape) and
frozenset membership.
"""


# ── String item over string set (the #43 crash shape: const-str item). ──
print("raise" in {"raise", "ignore"})  # True
print("raise" not in {"raise", "ignore"})  # False
print("zzz" in {"raise", "ignore"})  # False
print("zzz" not in {"raise", "ignore"})  # True

# Module-scope const-str variable item (also crashed pre-fix).
mx = "raise"
print(mx in {"raise", "ignore"})  # True
print(mx not in {"raise", "ignore"})  # False

# Runtime (non-const) string item.
rx = "ra" + "ise"
print(rx in {"raise", "ignore"})  # True
print(rx not in {"raise", "ignore"})  # False


# ── Function-parameter string item over a set literal (the always-worked path,
#    kept as a regression guard so the fix does not perturb it). ──
def member(item):
    return item in {"raise", "ignore"}


print(member("raise"))  # True
print(member("zzz"))  # False


# ── String item over a constructed set. ──
cs = set(["raise", "ignore"])
print("raise" in cs)  # True
print("zzz" not in cs)  # True

# ── Int item over int set (regression guard — never mistyped). ──
print(1 in {1, 2})  # True
print(5 in {1, 2})  # False
print(1 not in {1, 2})  # False

# ── String / int keys over dict literals and constructed dicts (#52). ──
sd = {"a": 1, "b": 2}
print("a" in sd)  # True
print("zzz" in sd)  # False  (the absent-key #52 case)
print("zzz" not in sd)  # True
id_ = {1: 10, 2: 20}
print(1 in id_)  # True
print(99 in id_)  # False
sd2 = dict([("a", 1), ("b", 2)])
print("a" in sd2)  # True
print("zzz" in sd2)  # False

# ── List / tuple membership (the #53 LLVM-swap shape + #43 string-elem list). ──
print(3 in [1, 2, 3])  # True  (#53: was "argument of type 'int' is not iterable")
print(5 in [1, 2, 3])  # False
print("raise" in ["raise", "ignore"])  # True (string-elem list crashed pre-fix)
print("zzz" not in ["raise", "ignore"])  # True
print(2 in (1, 2, 3))  # True
print("raise" in ("raise", "ignore"))  # True
print("zzz" not in ("raise", "ignore"))  # True

# NOTE: frozenset membership is exercised on the native target by the
# `frozenset_new`-typing fix (its element-string set-probe was a #43 crash), but
# is intentionally NOT asserted in this cross-target differential: the LLVM
# backend's `frozenset(...)` builtin currently returns None (a separate,
# construction-level bug — `len(frozenset({...}))` raises "object of type
# 'NoneType' has no len()" on LLVM), which is unrelated to the membership
# dispatch fixed here. Asserting frozenset membership would gate this regression
# on that distinct LLVM bug.


# ── const-string set membership inside a class __init__ (the csv.DictWriter
#    extrasaction validation shape that triggered the original crash). ──
class Validated:
    def __init__(self, action):
        self.action = action.lower()
        if self.action not in {"raise", "ignore"}:
            raise ValueError(f"action ({action}) must be 'raise' or 'ignore'")


print(Validated("RAISE").action)  # raise
print(Validated("IGNORE").action)  # ignore
try:
    Validated("nope")
except ValueError as exc:
    print(type(exc).__name__, str(exc))  # ValueError action (nope) ...

# A search over an object that is no container, or whose `__iter__` fails.
import math
import operator
import sys


class NoContains:
    __contains__ = None

    def __iter__(self):
        return iter([1])


class OnlyContains:
    def __contains__(self, value):
        return True


class RaisesTypeError:
    def __iter__(self):
        raise TypeError("mine")


class RaisesValueError:
    def __iter__(self):
        raise ValueError("mine")


class NoIterator:
    def __iter__(self):
        return 5


class NoIter:
    __iter__ = None

    def __getitem__(self, index):
        return index


class DictWithoutContains(dict):
    __contains__ = None


for search in (operator.contains, operator.countOf, operator.indexOf):
    for value in (
        NoContains(),
        OnlyContains(),
        RaisesTypeError(),
        RaisesValueError(),
        NoIterator(),
        NoIter(),
        DictWithoutContains(a=1),
        int,
        5,
        None,
        [3, 1, 1],
        (value for value in (3, 1, 1)),
        "31",
        range(3),
    ):
        try:
            print(search.__name__, type(value).__name__, search(value, 1))
        except Exception as error:
            print(search.__name__, type(value).__name__, type(error).__name__, error)


# A slot whose descriptor fails. The version decides which errors mean "absent".
class TypeErrorSubclass(TypeError):
    pass


def failing(error):
    def read(self):
        raise error

    return property(read)


for error in (AttributeError("a"), ValueError("v"), TypeErrorSubclass("t")):

    class FailingContains:
        __contains__ = failing(error)

        def __iter__(self):
            return iter([1])

    class FailingIter:
        __iter__ = failing(error)

    class FailingIterWithItems(FailingIter):
        def __getitem__(self, index):
            return (1,)[index]

    class FailingNext:
        def __iter__(self):
            return self

        __next__ = failing(error)

    for value in (FailingContains(), FailingIter(), FailingIterWithItems(), FailingNext()):
        for label, read in (("in", lambda: 1 in value), ("iter", lambda: list(value))):
            try:
                print(type(value).__name__, label, read())
            except Exception as raised:
                print(type(value).__name__, label, type(raised).__name__, raised)

# CPython cuts the name of the class at 200 bytes here.
long_name = type("L" * 250, (), {"__contains__": None})()
for search in (operator.contains, operator.countOf):
    try:
        search(long_name, 1)
    except TypeError as raised:
        print(len(str(raised)))


# A special method whose descriptor fails. The slot of each operation decides
# whether the class then counts as one without the method.
def failing(error):
    def read(self):
        raise error

    return property(read)


def unpack(value):
    first, second = value
    return first, second


def star(value):
    first, *rest = value
    return first, rest


def outcome(read):
    try:
        value = read()
    except Exception as error:
        return f"{type(error).__name__}: {error}"
    return value.split(" at 0x")[0] if type(value) is str else value


def drive(coroutine):
    try:
        coroutine.send(None)
    except StopIteration as stop:
        return stop.value
    finally:
        coroutine.close()


async def awaits(value):
    return await value


async def iterates(value):
    async for item in value:
        return item


def enters(value):
    with value:
        return "entered"


class Reflected:
    def __radd__(self, other):
        return "reflected"


OPERATIONS = [
    ("__bool__", bool, {}),
    ("__bool__", bool, {"__len__": lambda self: 0}),
    ("__len__", bool, {}),
    ("__len__", len, {}),
    ("__hash__", hash, {}),
    ("__hash__", lambda value: {value}, {}),
    ("__repr__", repr, {}),
    ("__repr__", str, {}),
    ("__str__", str, {}),
    ("__eq__", lambda value: value == 1, {}),
    ("__eq__", lambda value: value != 1, {}),
    ("__lt__", lambda value: value < 1, {}),
    ("__add__", lambda value: value + 1, {}),
    ("__radd__", lambda value: 1 + value, {}),
    ("__iter__", unpack, {}),
    ("__iter__", star, {}),
    ("__iter__", list, {}),
    ("__iter__", lambda value: [*value], {}),
    ("__iter__", list, {"__getitem__": lambda self, index: (1, 2)[index]}),
    ("__iter__", unpack, {"__getitem__": lambda self, index: (1, 2)[index]}),
    ("__iter__", list, {"__getitem__": failing(ZeroDivisionError("item"))}),
    ("__getitem__", list, {}),
    ("__contains__", lambda value: 1 in value, {"__iter__": lambda self: iter([1])}),
    ("__next__", next, {}),
    ("__call__", lambda value: value(), {}),
    ("__init__", lambda value: value, {}),
    ("__index__", operator.index, {}),
    ("__int__", int, {}),
    ("__float__", float, {}),
    ("__complex__", complex, {}),
    ("__bytes__", bytes, {}),
    ("__format__", format, {}),
    ("__round__", round, {}),
    ("__round__", lambda value: round(value, 1), {}),
    ("__trunc__", math.trunc, {}),
    ("__floor__", math.floor, {}),
    ("__ceil__", math.ceil, {}),
    ("__neg__", operator.neg, {}),
    ("__abs__", abs, {}),
    ("__reversed__", reversed, {}),
    ("__length_hint__", operator.length_hint, {}),
    ("__dir__", dir, {}),
    ("__enter__", enters, {"__exit__": lambda self, *details: None}),
    ("__exit__", enters, {"__enter__": lambda self: self}),
    ("__await__", lambda value: drive(awaits(value)), {}),
    ("__aiter__", lambda value: drive(iterates(value)), {}),
    ("__anext__", anext, {}),
    ("__setitem__", lambda value: operator.setitem(value, 0, 1), {}),
    ("__delitem__", lambda value: operator.delitem(value, 0), {}),
    ("__iadd__", lambda value: operator.iadd(value, 1), {}),
    ("__iadd__", lambda value: operator.iadd(value, 1), {"__add__": lambda self, other: "add"}),
    ("__ipow__", lambda value: operator.ipow(value, 1), {}),
    ("__add__", lambda value: value + 1, {}),
    ("__add__", lambda value: value + Reflected(), {}),
    ("__radd__", lambda value: 1 + value, {}),
    ("__pow__", lambda value: pow(value, 1, 5), {}),
    ("__rpow__", lambda value: pow(1, value), {}),
    ("__rpow__", lambda value: pow(1, value, 5), {}),
    ("__getattr__", lambda value: value.missing, {}),
    ("__setattr__", lambda value: setattr(value, "name", 1), {}),
    ("__instancecheck__", lambda value: isinstance(1, value), {}),
]
# `str.__mod__` is a wrapper of another class. Its call checks the receiver,
# and its binding does too, with another text.
for name, operation, namespace in OPERATIONS:
    for label, method in (
        ("AttributeError", failing(AttributeError("descriptor"))),
        ("ValueError", failing(ValueError("descriptor"))),
        ("wrapper", str.__mod__),
    ):
        cls = type("Failing", (), {**namespace, name: method})
        print(name, label, outcome(lambda: operation(cls())))

# An exception and a type run `__init__` through paths of their own.
for base, arguments in ((Exception, ("text",)), (list, ([1],)), (int, (1,))):
    for method in (failing(AttributeError("descriptor")), str.__mod__):
        cls = type("Made", (base,), {"__init__": method})
        print(base.__name__, "__init__", outcome(lambda: type(cls(*arguments)).__name__))

# A method that is absent on the object does not open the storage of its base.
for base, argument in (
    (list, [1, 2]),
    (tuple, (1, 2)),
    (set, [1]),
    (frozenset, [1]),
    (dict, {1: 2}),
    (str, "ab"),
    (bytes, b"ab"),
):
    for error in (AttributeError("descriptor"), ValueError("descriptor")):
        for name, operation in (
            ("__contains__", lambda value: (1 in value, [] in value)),
            ("__repr__", repr),
            ("__hash__", hash),
            ("__bool__", bool),
            ("__len__", bool),
        ):
            cls = type("Stored", (base,), {name: failing(error)})
            print(base.__name__, name, outcome(lambda: operation(cls(argument))))
        cls = type("Stored", (base,), {"__iter__": failing(error)})
        # The text of the SystemError for a dict names a line of CPython.
        print(base.__name__, "__iter__", outcome(lambda: list(cls(argument))).__str__()[:11])
        other = {"__contains__": failing(error), "__iter__": lambda self: iter([9])}
        cls = type("Stored", (base,), other)
        print(base.__name__, "both", outcome(lambda: (9 in cls(argument), "a" in cls(argument))))

# `bool` takes a length that is absent on the object only after `__bool__`.
for error in (AttributeError("length"), ValueError("length")):
    both = {"__bool__": failing(AttributeError("bool")), "__len__": failing(error)}
    print("bool and len", outcome(lambda: bool(type("Both", (), both)())))


# Each operation reads the descriptor once.
class Counting:
    def __init__(self):
        self.reads = 0

    def __get__(self, instance, owner=None):
        self.reads += 1
        raise AttributeError("counted")


for name, operation in (
    ("__contains__", lambda value: 1 in value),
    ("__iter__", list),
    ("__hash__", hash),
    ("__repr__", repr),
    ("__bool__", bool),
    ("__round__", round),
):
    counting = Counting()
    outcome(lambda: operation(type("Counted", (), {name: counting})()))
    print(name, "reads", counting.reads)


# The equality of a stored key can change the class during an attribute access.
class Key(str):
    __hash__ = str.__hash__

    def __eq__(self, other):
        self.owner.__class__ = Plain
        return False


class Plain:
    pass


for change in (lambda value: setattr(value, "name", 1), lambda value: delattr(value, "name")):
    holder = type("Holder", (), {})()
    key = Key("name")
    key.owner = holder
    holder.__dict__[key] = 1
    print("changed class", outcome(lambda: change(holder)), type(holder).__name__)
print(outcome(lambda: unpack(object())), outcome(lambda: star(3)))

# CPython cuts a name at 200 bytes. From 3.14 a split character is dropped.
wide = type("a" + "\u00e9" * 60, (), {"__await__": failing(AttributeError("descriptor"))})
print(ascii(outcome(lambda: drive(awaits(wide())))))
wide = type("a" + "\u00e9" * 150, (), {"__contains__": None})
for read in (lambda: 1 in wide(), lambda: iter(wide()), lambda: len(wide()), lambda: wide()[0]):
    text = outcome(read)
    print(len(text), ascii(text[-30:]))


# A declared method can remove itself while the operation binds it. The
# operation reads the class once, so the method stays declared.
class Once:
    def __init__(self, name):
        self.name = name

    def __get__(self, instance, owner=None):
        for klass in type(instance).__mro__:
            if klass.__dict__.get(self.name) is self:
                delattr(klass, self.name)
        raise AttributeError("gone")


def once(name, bases=(), **names):
    return type("Once", bases, {name: Once(name), **names})()


absent = failing(AttributeError("descriptor"))
print("once bool", outcome(lambda: bool(once("__bool__", __len__=absent))))
print("once contains", outcome(lambda: 1 in once("__contains__", __iter__=lambda self: iter([1]))))
print("once list", outcome(lambda: 1 in once("__contains__", (list,), __iter__=lambda self: iter([1]))))
print("once repr", outcome(lambda: repr(once("__repr__")).split(" at 0x")[0]))
print("once iter", outcome(lambda: iter(once("__iter__"))))
print("once items", outcome(lambda: list(once("__iter__", __getitem__=lambda self, i: [1, 2][i]))))
print("once hash", outcome(lambda: hash(once("__hash__"))))
print("once await", outcome(lambda: drive(awaits(once("__await__")))))


# A slot function passes the receiver as an argument. The error of a native
# method names its own class then, and the class of the receiver when it is bound.
class Listing(list):
    pass


def listing(name, value=list.copy):
    return type("Listing", (list,), {name: value})


def leave():
    with type("Listing", (list,), {"__enter__": list.copy, "__exit__": list.copy})():
        pass


stored = Listing().copy
for label, operation in (
    ("stored", lambda: stored(0)),
    ("explicit", lambda: list.copy(Listing(), 0)),
    ("descriptor", lambda: list.copy.__get__(Listing())(0)),
    ("method", lambda: type(Once("name").__get__)(list.copy, Listing())(0)),
    ("getitem", lambda: listing("__getitem__")()[0]),
    ("call", lambda: listing("__call__")()(0)),
    ("contains", lambda: 0 in listing("__contains__")()),
    ("init", lambda: listing("__init__")(0)),
    ("add", lambda: listing("__add__")() + 1),
    ("equal", lambda: listing("__eq__")() == 1),
    ("round", lambda: round(listing("__round__")(), 1)),
    ("exit", leave),
):
    print("noargs", label, outcome(operation))


# The class of the new object selects `__init__`, also for a metaclass.
class Meta(type):
    def __new__(cls, name, bases, names):
        return type.__new__(SubMeta, name, bases, names)

    def __init__(self, *args):
        print("Meta.__init__")


class SubMeta(Meta):
    def __init__(self, *args):
        print("SubMeta.__init__", len(args))


print(type(Meta("Made", (), {})).__name__)


class Stated(metaclass=Meta):
    pass


class Binding:
    def __get__(self, instance, owner=None):
        return lambda *args: print("binding", len(args))


for label, value in (
    ("absent", absent),
    ("binding", Binding()),
    ("static", staticmethod(lambda *args: print("static", len(args)))),
    ("wrapper", int.__repr__),
    ("None", None),
):
    metaclass = type("Metaclass", (type,), {"__init__": value})
    print("metaclass", label, outcome(lambda: type(metaclass("Made", (), {})).__name__))


# The class of a new exception also selects its keywords.
class Outer(Exception):
    def __new__(cls, *args, **keywords):
        return Exception.__new__(Inner)


class Inner(Outer):
    pass


class Import(ImportError):
    def __new__(cls, *args, **keywords):
        return ImportError.__new__(SubImport, "message")


class SubImport(Import):
    pass


def imported(**keywords):
    error = Import("text", **keywords)
    return type(error).__name__, error.args, error.name, error.path, error.msg


print(outcome(lambda: Outer(1, name=2)))
print(outcome(lambda: imported(name="n")), outcome(lambda: imported(other=1)))


# A finalizer that does not bind is silent. One that fails is reported.
def unraisable(report):
    print("unraisable", report.exc_type.__name__, report.exc_value)


sys.unraisablehook = unraisable
for label, value in (
    ("absent", absent),
    ("failing", failing(ValueError("descriptor"))),
    ("wrapper", int.__repr__),
    ("method", list.copy),
    ("None", None),
):
    print("finalizer", label)
    finalized = type("Finalized", (), {"__del__": value})()
    del finalized
sys.unraisablehook = sys.__unraisablehook__
