"""Guarded reads of len, int and isinstance for the shadowing matrix.

Each pair reads the same binding in a direct and a suspended function.
The suspended client tests the builtin binding guard (HF-79).
``tests/test_frontend_builtin_binding_guards.py`` pins that. ``bind`` and
``unbind`` mutate this module's namespace through ``globals()`` with a key the
compiler cannot see.
"""


def size(value):
    return len(value)


def size_suspended(value):
    yield len(value)


def to_int(text):
    return int(text)


def to_int_suspended(text):
    yield int(text)


def is_int(value):
    return isinstance(value, int)


def is_int_suspended(value):
    yield isinstance(value, int)


def bind(name, value):
    globals()[name] = value


def unbind(name):
    del globals()[name]
