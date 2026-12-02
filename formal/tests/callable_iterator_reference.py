"""Observe actual two-argument iter and next, including recursive advancement."""
from itertools import product


def rows():
    return [
        dict(callable=callable_, producer=producer, equality=equality, default=default)
        for callable_, producer, equality, default in product(
            (True, False), ("value", "stop", "fail", "reenter"),
            ("identity", "equal", "unequal", "reflected", "unhandled", "fail",
             "stop", "reenter"), (True, False)
        )
    ]


def observe(callable, producer, equality, default):
    current = 0
    inner = False
    events = []
    fallback = object()

    class Truth:
        def __bool__(self):
            events.append("truth")
            return current == 1 and equality == "equal"

    class Value:
        def __eq__(self, other):
            events.append("value-eq")
            return NotImplemented if equality == "unhandled" else False

    class Sentinel:
        def __eq__(self, other):
            events.append("sentinel-eq")
            if current == 1:
                if equality == "fail":
                    raise ValueError("equality")
                if equality == "stop":
                    raise StopIteration("equality")
                if equality in ("reflected", "unhandled"):
                    return NotImplemented
                if equality == "reenter":
                    stop_inside()
                    return False
            return Truth()

    def stop_inside():
        nonlocal inner
        inner = True
        try:
            assert next(iterator, fallback) is fallback
        finally:
            inner = False

    sentinel = Sentinel()

    def produce():
        if inner:
            events.append("inner-produce")
            raise StopIteration("inner")
        events.append("produce")
        if current == 1:
            if producer == "stop":
                class End(StopIteration):
                    pass
                raise End("producer")
            if producer == "fail":
                raise ValueError("producer")
            if producer == "reenter":
                stop_inside()
            return sentinel if equality == "identity" else Value()
        if current == 3:
            raise StopIteration("producer")
        return Value()

    try:
        iterator = iter(produce if callable else object(), sentinel)
    except TypeError:
        return {"construct": "TypeError"}
    assert iter(iterator) is iterator
    creation_trace = events[:]
    steps = []
    for current in range(1, 5):
        events.clear()
        try:
            value = next(iterator, fallback) if default else next(iterator)
            assert value is fallback or isinstance(value, Value)
            label = "default" if value is fallback else "item"
        except (StopIteration, ValueError) as exc:
            label = type(exc).__name__
        steps.append([label, events[:]])
    return {"construct": "iterator", "creation_trace": creation_trace, "steps": steps}
