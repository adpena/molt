"""Observe range construction and exact iteration before host-sized len()."""
import sys
from itertools import islice, product


def cases():
    big = (1 << 70) + 1
    groups = [
        [(kind, n)] for kind, n in product(
            ("int", "index", "none", "raise", "bad-return"), (-2, 0, 3, big))
    ]
    groups += [[("index", 1), ("index", 5)], [("bool", 1), ("bool", 0)], [],
               [("raise", 9)] * 4]
    groups += [
        [(a, x), (b, y), (c, z)]
        for a, b, c in product(("int", "index", "raise", "bad-return"), repeat=3)
        for x, y, z in ((0, 9, 2), (9, 0, -2), (0, 9, 0),
                        (big, big + 3, 1), (0, -big, -1), (4, 2, 1), (0, 0, -1))
    ]
    groups += [[("int", x)] for x in (sys.maxsize - 1, sys.maxsize, sys.maxsize + 1)]
    for args in groups:
        yield dict(arguments=[dict(mode=mode, value=value) for mode, value in args],
                   keyword=False, maxLen=sys.maxsize)
    for args in ([], [("raise", 0)], [("index", 3), ("int", 5)]):
        yield dict(arguments=[dict(mode=mode, value=value) for mode, value in args],
                   keyword=True, maxLen=sys.maxsize)


def observe(row):
    trace = []
    ambient = RuntimeError("ambient")
    fault = LookupError("index callback")

    class Index:
        def __init__(self, position, mode, value):
            self.position, self.mode, self.value = position, mode, value

        def __index__(self):
            trace.append(["index", self.position])
            if self.mode == "raise":
                raise fault
            return "not an integer" if self.mode == "bad-return" else self.value

    def evaluate(i, spec):
        trace.append(["arg", i])
        mode, value = spec["mode"], spec["value"]
        if mode == "int":
            return value
        if mode == "none":
            return None
        if mode == "bool":
            return bool(value)
        return Index(i, mode, value)

    try:
        raise ambient
    except RuntimeError:
        try:
            args = [evaluate(i, spec) for i, spec in enumerate(row["arguments"])]
            span = range(*args, invalid=1) if row["keyword"] else range(*args)
            bounds = [span.start, span.stop, span.step]
            front = list(islice(span, 3))
            assert all(type(n) is int for n in bounds + front)
            try:
                size = ["len", len(span)]
            except OverflowError:
                size = ["overflow"]
            return [trace, ["return", bounds, front, size, sys.exception() is ambient]]
        except (LookupError, TypeError, ValueError) as exc:
            return [trace, ["raise", type(exc).__name__, exc is fault,
                            exc.__context__ is ambient]]
