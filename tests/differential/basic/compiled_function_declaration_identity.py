events = []


def evaluated(value):
    events.append(("default", value))
    return [value]


def decorate(value):
    events.append(("decorator", value))

    def apply(function):
        events.append(("apply", function.__defaults__[0][0]))
        return function

    return apply


def factory(value):
    @decorate(value)
    def nested(left, /, right=evaluated(value), *items, scale=2, **extras):
        """The source declaration's immutable documentation."""
        return value, left, right, items, scale, extras

    return nested


first = factory(3)
second = factory(8)
assert first is not second
assert first.__code__ is second.__code__
assert first.__closure__[0] is not second.__closure__[0]
assert first.__defaults__[0] is not second.__defaults__[0]
assert first.__kwdefaults__ is not second.__kwdefaults__
assert first.__dict__ is not second.__dict__
assert first.__code__.co_argcount == 2
assert first.__code__.co_posonlyargcount == 1
assert first.__code__.co_kwonlyargcount == 1
assert first.__code__.co_varnames[:5] == ("left", "right", "scale", "items", "extras")
assert first.__code__.co_freevars == ("value",)
assert first.__doc__ == "The source declaration's immutable documentation."
first.__defaults__[0].append(10)
first.__kwdefaults__["scale"] = 7
first.__name__ = "changed"
assert second.__name__ == "nested"
assert first(2) == (3, 2, [3, 10], (), 7, {})
assert second(2, [5], 11, x=6) == (8, 2, [5], (11,), 2, {"x": 6})
assert events == [
    ("decorator", 3), ("default", 3), ("apply", 3),
    ("decorator", 8), ("default", 8), ("apply", 8),
]


class Namespace(dict):
    def __setitem__(self, key, value):
        events.append(("store", key))
        return super().__setitem__(key, value)


class Monitor(type):
    @classmethod
    def __prepare__(mcls, name, bases):
        return Namespace()


def refuse(function):
    events.append(("raise", function.__name__))
    raise ValueError("before namespace store")


try:
    class Observed(metaclass=Monitor):
        @refuse
        def rejected(self, argument=evaluated(13)):
            return argument
except ValueError as error:
    assert str(error) == "before namespace store"
else:
    raise AssertionError("callback did not refuse declaration")
assert events[-2:] == [("default", 13), ("raise", "rejected")]
assert ("store", "rejected") not in events
print("compiled callable declarations preserve code identity and Python effects")


def class_factory():
    import sys

    class Body:
        code = sys._getframe().f_code

    return Body


first_class = class_factory()
second_class = class_factory()
assert first_class is not second_class
assert first_class.code is second_class.code
assert first_class.code.co_qualname == "class_factory.<locals>.Body"
assert first_class.code.co_name == "Body"
assert first_class.code.co_varnames == ()
assert "f_code" in first_class.code.co_names
