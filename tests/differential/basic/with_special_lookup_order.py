"""Purpose: a `with` statement finds `__enter__` and `__exit__` by type-only
lookup, both before `__enter__` runs, in the target version's order.

CPython 3.12 and 3.13 look up `__enter__` first; 3.14 and later look up
`__exit__` first. Either one missing raises TypeError before `__enter__` runs,
with a versioned message. An instance attribute never intercepts the lookup,
and a metaclass `__getattribute__` is never consulted.
"""

events = []


class Logged:
    """A descriptor whose binding records the lookup order."""

    def __init__(self, name, function):
        self.name = name
        self.function = function

    def __get__(self, instance, owner=None):
        events.append("get " + self.name)
        return self.function.__get__(instance, owner)


def enter(self):
    events.append("enter ran")
    return self


def exit_(self, kind, value, traceback):
    events.append("exit ran " + (kind.__name__ if kind else "None"))
    return False


class Both:
    __enter__ = Logged("__enter__", enter)
    __exit__ = Logged("__exit__", exit_)


class NoExit:
    __enter__ = Logged("__enter__", enter)


class NoEnter:
    __exit__ = Logged("__exit__", exit_)


class Recording(type):
    def __getattribute__(cls, name):
        events.append("metaclass " + name)
        return super().__getattribute__(name)


class ViaMetaclass(metaclass=Recording):
    def __enter__(self):
        events.append("enter ran")
        return self

    def __exit__(self, kind, value, traceback):
        events.append("exit ran")
        return False


class Shadowed:
    def __enter__(self):
        events.append("class enter ran")
        return self

    def __exit__(self, kind, value, traceback):
        events.append("class exit ran")
        return False


def run(label, manager):
    events.clear()
    try:
        with manager:
            events.append("body")
    except TypeError as error:
        events.append("TypeError " + str(error))
    print(label, events)


run("both", Both())
run("no exit", NoExit())
run("no enter", NoEnter())
run("metaclass", ViaMetaclass())
shadowed = Shadowed()
shadowed.__enter__ = lambda: events.append("instance enter ran")
shadowed.__exit__ = lambda *args: events.append("instance exit ran")
run("instance attribute", shadowed)
