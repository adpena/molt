"""Observe Python-defined power callbacks, separate from exact integer arithmetic."""
from itertools import product
import sys


def rows():
    for form, relation, forward, reflected in product(
        ("binary", "explicit-none", "ternary", "ternary-slot"),
        ("same", "inherits", "overrides", "unrelated"),
        ("return", "decline", "raise"),
        ("return", "decline", "raise"),
    ):
        yield dict(minor=sys.version_info.minor, form=form, relation=relation,
                   forward=forward, reflected=reflected)


def observe(row):
    events = []
    returned = object()
    signal = ValueError("callback")
    left = right = modulus = None

    def action(slot, selected, receiver, other, args):
        own, opposite = (left, right) if slot == "pow" else (right, left)
        events.append([slot, receiver is own, other is opposite, len(args),
                       len(args) == 1 and args[0] is modulus])
        if selected == "raise":
            raise signal
        if selected == "return":
            return returned
        return NotImplemented

    class Left:
        def __pow__(self, other, *args):
            return action("pow", row["forward"], self, other, args)

        def __rpow__(self, other, *args):
            return action("rpow", row["reflected"], self, other, args)

    class Inherits(Left):
        pass

    class Overrides(Left):
        def __rpow__(self, other, *args):
            return action("rpow", row["reflected"], self, other, args)

    class Unrelated:
        def __rpow__(self, other, *args):
            return action("rpow", row["reflected"], self, other, args)

    class Modulus:
        def __pow__(self, other, *args):
            events.append(["unexpected-modulus-pow"])
            return returned

        def __rpow__(self, other, *args):
            events.append(["unexpected-modulus-rpow"])
            return returned

    left = Left()
    right = {"same": Left, "inherits": Inherits, "overrides": Overrides,
             "unrelated": Unrelated}[row["relation"]]()
    form = row["form"]
    if form == "ternary":
        modulus = object()
    if form == "ternary-slot":
        modulus = Modulus()
    try:
        result = pow(left, right) if form == "binary" else pow(left, right, modulus)
    except ValueError as caught:
        return [events, ["callback-error", caught is signal]]
    except TypeError:
        return [events, ["unsupported"]]
    return [events, ["returned", result is returned]]
