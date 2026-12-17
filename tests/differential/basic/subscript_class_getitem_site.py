"""Purpose: an item-read site that calls a class's __getitem__ directly
(design 78 section 5.13) answers what CPython answers after the class, a
base class or the instance's class changes, and for every value kind the
special method can hold.

Each read goes through one shared function, so one compiled site sees every
receiver and every change below.
"""

from collections.abc import Sequence


def read(container, key):
    return container[key]


class Base:
    def __getitem__(self, key):
        return ("base", key)


class Child(Base):
    pass


class Other:
    def __getitem__(self, key):
        return ("other", key)


class Scaled:
    def __getitem__(self, key, scale=10):
        return key * scale


class Countdown:
    def __getitem__(self, key):
        if key <= 0:
            return 0
        return key + self[key - 1]


class Strict:
    def __getitem__(self, key):
        if key >= 3:
            raise IndexError(key)
        return key


class Ints(Sequence):
    def __init__(self, items):
        self._items = items

    def __len__(self):
        return len(self._items)

    def __getitem__(self, index):
        return self._items[index]


class Doubler:
    def __call__(self, key):
        return key * 2


def replaced(self, key):
    return ("replaced", key)


def base_replaced(self, key):
    return ("base replaced", key)


# The site fills for Base, then serves a subclass instance and another class.
base = Base()
child = Child()
print(read(base, 1), read(base, 2))
print(read(child, 3), read(base, 4))
print(read(Other(), 5), read(base, 6))

# A rebind on the class after the site hit.
Base.__getitem__ = replaced
print(read(base, 7), read(child, 8))

# A rebind on a base class after the site hit for a subclass instance.
print(read(child, 9))
Base.__getitem__ = base_replaced
print(read(child, 10), read(base, 11))

# A subclass overrides after the site filled for the parent.
Child.__getitem__ = lambda self, key: ("child", key)
print(read(child, 12), read(base, 13))

# __class__ assignment on an instance the site has seen.
moved = Base()
print(read(moved, 14))
moved.__class__ = Other
print(read(moved, 15))

# Values that are not plain functions: the site keeps the generic path.
Other.__getitem__ = staticmethod(lambda key: ("static", key))
print(read(Other(), 16))
Other.__getitem__ = Doubler()
print(read(Other(), 17))

# An instance attribute never intercepts the special method.
shadowed = Base()
shadowed.__getitem__ = lambda key: "instance"
print(read(shadowed, 18))

# Trailing defaults, recursion through the site, and an exception.
print(read(Scaled(), 4), read(Countdown(), 5))
try:
    read(Strict(), 3)
except IndexError as error:
    print("IndexError", error.args)

# The Sequence mixin reads self[i] per item through a stdlib body.
ints = Ints([3, 1, 4, 1, 5])
print(list(ints), ints.count(1), ints.index(4), 5 in ints, list(reversed(ints)))

# Builtin receivers at the same site keep their own behavior.
print(read([10, 20, 30], -1), read((1, 2), 0), read({"k": "v"}, "k"))
print(read("abc", 1), read(range(5), 2), read([1, 2, 3], slice(1, None)))
try:
    read([1], 5)
except IndexError as error:
    print("IndexError", error.args)
try:
    read(object(), 0)
except TypeError as error:
    print("TypeError", error.args)


# A site whose first receiver is an exact dict names the dict type and calls
# its own read. A dict subclass shares the type id but not the record; a
# missing key raises as before; other receivers keep the generic path.
def read_first_dict(container, key):
    return container[key]


class Defaulting(dict):
    def __getitem__(self, key):
        return ("subclass", key)


class Missing(dict):
    def __missing__(self, key):
        return ("missing", key)


table = {"a": 1, 2: "two"}
print(read_first_dict(table, "a"), read_first_dict(table, 2))
print(read_first_dict(Defaulting(a=1), "a"), read_first_dict(Missing(), "z"))
try:
    read_first_dict(table, "absent")
except KeyError as error:
    print("KeyError", error.args)
print(read_first_dict(base, 19), read_first_dict((5, 6), -1), read_first_dict(table, "a"))


# A tuple subclass too large for any size class keeps its class edge in a
# sidecar; a small one keeps it inline. One site serves both, with an int
# key and with a key that is not one.
class Window(tuple):
    def __getitem__(self, key):
        return ("window", key, len(self))


def read_window(container, key):
    return container[key]


small = Window(range(3))
large = Window(range(100_000))
print(read_window(small, 1), read_window(large, 2), read_window(small, 3))
print(read_window(large, "k"), read_window(large, -1), read_window((7, 8), 1))
