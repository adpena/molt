"""Purpose: differential coverage for AttributeError name/context.

A required read records `name` and `obj` on an AttributeError that has neither,
also when Python code raised it. An error that has one of them keeps both.
"""

import types


class Named(AttributeError):
    pass


class Fallback:
    def __getattr__(self, name):
        raise Named("fallback")

    @property
    def prop(self):
        raise AttributeError("property")


class Override:
    def __getattribute__(self, name):
        raise AttributeError("override")


class Kept:
    def __getattr__(self, name):
        raise AttributeError("kept", name=None)


class Meta(type):
    def __getattr__(cls, name):
        raise AttributeError("meta")


class Klass(metaclass=Meta):
    pass


def module_getattr(name):
    raise AttributeError("module")


def show(label, call, owner):
    try:
        call()
    except AttributeError as exc:
        print(label, type(exc).__name__, exc, exc.name, exc.obj is owner)


def raised_by_python_code():
    module = types.ModuleType("probe")
    module.__getattr__ = module_getattr
    owners = [
        ("fallback", Fallback()),
        ("override", Override()),
        ("kept", Kept()),
        ("meta", Klass),
        ("module", module),
    ]
    for label, owner in owners:
        show(label + " getattr", lambda: getattr(owner, "missing"), owner)
        # CPython's `owner.name` and `owner.name()` skip the record on an
        # override in some versions; getattr() does not.
        if label != "override":
            show(label, lambda: owner.missing, owner)
            show(label + " call", lambda: owner.missing(), owner)
        print(label, hasattr(owner, "missing"), getattr(owner, "missing", 7))
    plain = Fallback()
    show("property", lambda: plain.prop, plain)
    show("direct", lambda: Fallback.__getattr__(plain, "missing"), plain)


def main():
    class Demo:
        pass

    demo = Demo()
    try:
        demo.missing
    except AttributeError as exc:
        print("attr", exc.name, exc.obj is demo)
        print("args", exc.args)
        print("str", str(exc))
    raised_by_python_code()


if __name__ == "__main__":
    main()
