"""Observe exact range slicing without coercing through the host length."""
from itertools import islice, product
import sys


def cases():
    big = 1 << 70
    spans = ((0, 7, 2), (11, -2, -3), (2, 2, 1), (0, big, 1), (big, -big, -3))
    numeric = (("none", 0), ("int", 0), ("int", -1), ("index", 2),
               ("index", -big), ("index", big))
    steps = (("none", 0), ("int", 0), ("index", -1), ("index", 2), ("index", big))
    for span in spans:
        for fields in product(numeric, numeric, steps):
            yield dict(range=span, fields=[dict(mode=m, value=v) for m, v in fields])
        for position, mode in product(range(3), ("bad-return", "raise")):
            fields = [dict(mode="index", value=1) for _ in range(3)]
            fields[position]["mode"] = mode
            yield dict(range=span, fields=fields)


def observe(row):
    trace = []
    ambient = RuntimeError("ambient")
    fault = LookupError("range slice index")

    class Index:
        def __init__(self, name, mode, value):
            self.name, self.mode, self.value = name, mode, value

        def __index__(self):
            trace.append(self.name)
            if self.mode == "raise":
                raise fault
            return "invalid" if self.mode == "bad-return" else self.value

    def field(name, spec):
        mode, value = spec["mode"], spec["value"]
        if mode == "none":
            return None
        return value if mode == "int" else Index(name, mode, value)

    cursor = slice(*(field(name, spec) for name, spec in
                     zip(("start", "stop", "step"), row["fields"])))
    try:
        raise ambient
    except RuntimeError:
        try:
            result = range(*row["range"])[cursor]
        except (LookupError, TypeError, ValueError) as exc:
            return [trace, ["raise", type(exc).__name__, exc is fault, exc.__context__ is ambient]]
        assert type(result) is range
        return [trace, ["return", [result.start, result.stop, result.step],
                        list(islice(result, 3)), sys.exception() is ambient]]
