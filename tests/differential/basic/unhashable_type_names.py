"""Purpose: the unhashable-type error names a class as CPython does.

The prefix names the type in full (`%T`); the inner message has its tp_name.
"""


def show(label, fn):
    try:
        print(label, "ok", fn())
    except TypeError as exc:
        print(label, "TypeError", exc)


class Outer:
    class Inner:
        __hash__ = None


class Elsewhere:
    __hash__ = None
    __module__ = "elsewhere"


for label, value in (("nested", Outer.Inner()), ("module", Elsewhere())):
    show("hash_" + label, lambda: hash(value))
    show("dict_" + label, lambda: {value: 1})
    show("set_" + label, lambda: {value})
