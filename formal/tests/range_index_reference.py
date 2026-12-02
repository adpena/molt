"""Observe scalar range indexing without passing through host-sized length."""
import sys
from itertools import product


def cases():
    lo, hi, big = -(1 << 63), (1 << 63) - 1, 1 << 90
    spans = ((lo, hi, 1), (hi, lo, -1), (1, 14, 3), (11, -4, -4),
             (0, 0, 1), (big, -big, -1), (-big, big, 3), (big, big + 5, 1))
    bounds = (-big-1, -big, lo-1, lo, -9, -2, -1, 0, 1, 2, 9, hi, hi+1, big, big+1)
    for span in spans:
        for mode, idx in product(("int", "index"), bounds):
            yield dict(range=span, index=dict(mode=mode, value=idx))
        for mode in ("raise", "bad-return", "none"):
            yield dict(range=span, index=dict(mode=mode, value=0))


def observe(row):
    trace = []
    fault = LookupError("range scalar index")
    ambient = RuntimeError("ambient")
    mode, value = row["index"]["mode"], row["index"]["value"]

    class Key:
        def __index__(self):
            trace.append("index")
            if mode == "raise":
                raise fault
            return "invalid" if mode == "bad-return" else value

    try:
        raise ambient
    except RuntimeError:
        try:
            span = range(*row["range"])
            result = span[value if mode == "int" else None if mode == "none" else Key()]
        except (LookupError, TypeError, IndexError) as exc:
            return [trace, ["raise", type(exc).__name__, exc is fault, exc.__context__ is ambient]]
        assert type(result) is int
        return [trace, ["return", result, sys.exception() is ambient]]
