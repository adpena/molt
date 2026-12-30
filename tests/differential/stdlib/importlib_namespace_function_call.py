"""Purpose: a function taken from a class by a computed key, a mapping method,
a view or an attribute getter runs its pinned module when it is called."""

import sys

finder = sys.meta_path[2]
key = "_".join(["", "path", "hooks"])


def select(space, name):
    return space[name].__func__


print(type(select(vars(finder), key)(".")).__name__)
print(type(finder.__dict__.get(key).__func__(".")).__name__)
for name, member in vars(finder).items():
    if name == key:
        print(name, type(member.__func__(".")).__name__)
print(type(dict(vars(finder))[key].__func__(".")).__name__)

reduce = "_".join(["", "", "reduce", "ex", "", ""])
constructor, arguments, *_ = vars(object)[reduce](object(), 2)
print(constructor.__name__, arguments)


def through(get):
    return get(finder, key)(".")


print(type(type.__getattribute__(finder, key)(".")).__name__)
print(type(finder.__class__.__getattribute__(finder, "__dict__")[key].__func__(".")).__name__)
print(type(through(getattr)).__name__)
