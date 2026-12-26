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
import operator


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
    return "default" if type(value) is str and " object at 0x" in value else value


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
]
for name, operation, namespace in OPERATIONS:
    for error in (AttributeError("descriptor"), ValueError("descriptor")):
        cls = type("Failing", (), {**namespace, name: failing(error)})
        print(name, type(error).__name__, outcome(lambda: operation(cls())))
print(outcome(lambda: unpack(object())), outcome(lambda: star(3)))

# CPython cuts a name at 200 bytes. From 3.14 a split character is dropped.
wide = type("a" + "\u00e9" * 150, (), {"__contains__": None})
for read in (lambda: 1 in wide(), lambda: iter(wide()), lambda: len(wide()), lambda: wide()[0]):
    text = outcome(read)
    print(len(text), ascii(text[-30:]))
