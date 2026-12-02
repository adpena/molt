"""Real sum() admission, iterator pulls, and exact-to-generic dispatch."""
from itertools import product
import sys


def rows():
    tails = (
        [], ["three"], ["wide", "three"], ["three", "reflected", "wide"],
        ["wide", "reflected", "three", "reflected"], ["incompatible", "three"],
        ["three", "raises", "reflected"], ["reflected", "raises", "three"],
    )
    return [
        dict(minor=sys.version_info.minor, start=start, iterator=iterator,
             pulls=pulls, fail_add=fail_add, fail_reflected=fail_reflected)
        for start, iterator, pulls, fail_add, fail_reflected in product(
            ("omitted", "small", "wide", "custom", "str", "str-derived", "bytes", "bytearray"),
            ("ok", "raises", "invalid"), tails, (False, True), (False, True),
        )
    ]


def observe(*, minor, start, iterator, pulls, fail_add, fail_reflected):
    assert minor == sys.version_info.minor
    events = []

    class IteratorError(Exception):
        pass

    class PullError(Exception):
        pass

    class AddError(Exception):
        pass

    class ReflectedError(Exception):
        pass

    class Text(str):
        pass

    class Acc:
        def __add__(self, rhs):
            label = str(rhs) if type(rhs) is int else "right" if type(rhs) is Right else "incompatible"
            events.append("add:" + label)
            if fail_add:
                raise AddError
            return self

    class Right:
        def __radd__(self, lhs):
            assert type(lhs) is int
            events.append("radd:" + str(lhs))
            if fail_reflected:
                raise ReflectedError
            return custom

    custom = Acc()
    refs = iter(pulls)

    class Iter:
        def __iter__(self):
            events.append("iter")
            if iterator == "raises":
                raise IteratorError
            return object() if iterator == "invalid" else self

        def __next__(self):
            events.append("next")
            token = next(refs)
            if token == "raises":
                raise PullError
            return {"three": 3, "wide": 2**95, "reflected": Right(), "incompatible": object()}[token]

    starts = {
        "small": 9, "wide": 2**100, "custom": custom,
        "str": "", "str-derived": Text(""), "bytes": b"", "bytearray": bytearray(),
    }

    try:
        result = sum(Iter()) if start == "omitted" else sum(Iter(), starts[start])
    except (TypeError, IteratorError, PullError, AddError, ReflectedError) as exc:
        outcome = type(exc).__name__
    else:
        if type(result) is Acc:
            assert result is custom
            outcome = "original-custom"
        else:
            assert type(result) is int
            outcome = str(result)
    return {"trace": events, "outcome": outcome}
