"""Actual CPython class base replacement and metaclass boundary observes identities."""
import itertools


class BaseFailure(Exception):
    pass


CHOICES = ("type", "replace", "empty", "list", "scalar", "none", "raises", "instance")


def cases():
    for left, right in itertools.product(CHOICES, repeat=2):
        yield dict(left=left, right=right)


def observe(row):
    events, originals, resolved = [], [], []
    fault = BaseFailure("mro")

    def trap(*args):
        events.append(["type-trap"])

    class Anchor:
        __mro_entries__ = trap

    class Left:
        __mro_entries__ = trap

    class Right:
        __mro_entries__ = trap

    def change(index, choice, replacement, original):
        same = original is originals[0] if originals else True
        originals.append(original)
        events.append(["entries", index, same,
                       len(original) == 3 and all(a is b for a, b in zip(original, initial))])
        if choice == "raises":
            raise fault
        if choice == "scalar":
            return 3
        if choice == "none":
            return None
        if choice == "list":
            return [replacement]
        if choice == "empty":
            return ()
        return (replacement,)

    class Provider:
        def __init__(self, index, choice, replacement):
            self.index, self.choice, self.replacement = index, choice, replacement
            if choice == "instance":
                self.__mro_entries__ = lambda original: change(index, choice, replacement, original)

        def __mro_entries__(self, original):
            if self.choice == "instance":
                events.append(["wrong-method"])
            return change(self.index, self.choice, self.replacement, original)

    first = Left if row["left"] == "type" else Provider(0, row["left"], Left)
    second = Right if row["right"] == "type" else Provider(1, row["right"], Right)
    initial = (Anchor, first, second)

    class Meta(type):
        @classmethod
        def __prepare__(cls, name, bases):
            resolved.append(bases)
            events.append(["prepare", [b.__name__ for b in bases]])
            return {}

        def __new__(cls, name, bases, namespace):
            original = namespace.get("__orig_bases__")
            events.append(["new", bases is resolved[0],
                           original is originals[0] if originals else original is None])
            return super().__new__(cls, name, bases, namespace)

    try:
        class Child(Anchor, first, second, metaclass=Meta):
            events.append(["body"])
    except (TypeError, BaseFailure) as exc:
        return [events, ["raise", type(exc).__name__, exc is fault]]
    original = Child.__dict__.get("__orig_bases__")
    return [events, ["return", Child.__bases__ == resolved[0],
                     original is originals[0] if originals else original is None]]
