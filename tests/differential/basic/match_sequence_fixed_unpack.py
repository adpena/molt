"""Fixed sequence patterns validate unpacking before subpattern evaluation."""


class Observed(list):
    def __init__(self, values, items, late=False):
        list.__init__(self, values)
        self.items = items
        self.late = late

    def __len__(self):
        print("length")
        return list.__len__(self)

    def __iter__(self):
        print("iter")
        for value in self.items:
            print("yield", type(value).__name__)
            yield value
        if self.late:
            raise LookupError("iterator marker")

    def __getitem__(self, key):
        raise AssertionError("fixed patterns must not index subclasses")


def first(s):
    match s:
        case [a, b]:
            return "match", a, b
        case _:
            return ("miss",)


class Reject:
    def __eq__(self, other):
        print("comparison")
        return False


def with_literal(s):
    match s:
        case [1, _]:
            return "match"
        case _:
            return "miss"


def nested_miss(s):
    match s:
        case [1, [a, b]]:
            return "incorrect", a, b
        case _:
            return "miss"


def guard(a, b):
    print("guard", a, b)
    return False


def nested(s):
    match s:
        case [[a, b], last] if guard(a, b):
            return "match"
        case _:
            return a, b, last


print("success", first(Observed([1, 2], [10, 20])))
print("exact", first([1, 2]), first((3, 4)))
print("generic", first(range(5, 7)))
print("initial-length", first(Observed([1], [10, 20])))
for values, late in [([10], False), ([10, 20, 30], False), ([10, 20], True)]:
    try:
        print(first(Observed([1, 2], values, late)))
    except (LookupError, ValueError) as exc:
        print(type(exc).__name__, str(exc))
print("late-compare", with_literal(Observed([1, 2], [Reject(), 30])))
print("nested-miss", nested_miss(Observed([1, 2], [Reject(), Observed([1, 2], [41, 42])])))
print("nested", nested([Observed([1, 2], [41, 42]), 9]))


# collections.abc registers str, bytes and bytearray as Sequence; an
# immutable type keeps its flags, so none of them (nor a str subclass)
# matches a sequence pattern (PEP 634).
import collections.abc


class Text(str):
    pass


for subject in ("ab", b"ab", bytearray(b"ab"), Text("ab")):
    print(type(subject).__name__, first(subject))
