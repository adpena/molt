"""Observe the map reduction protocol without assuming general pickle support."""
import sys
from itertools import product


def rows():
    return [dict(minor=sys.version_info.minor, initial=initial, state=state,
                 shape=shape, callStop=call_stop)
            for initial, state, shape, call_stop in product(
                (False, True), ("skip", "false", "true", "error"),
                ("first-short", "late-short", "equal"), (False, True))]


def observe(minor, initial, state, shape, callStop):
    if minor != sys.version_info.minor:
        raise ValueError("wrong reference interpreter")
    events = []
    error = LookupError("map state")
    stop = StopIteration("map callback")
    lengths = {"first-short": (1, 2, 2), "late-short": (2, 1, 2),
               "equal": (2, 2, 2)}[shape]

    class State:
        def __bool__(self):
            events.append(["state-bool"])
            if state == "error":
                raise error
            return state == "true"

    class Source:
        def __init__(self, index, length):
            self.index, self.length, self.step = index, length, 0

        def __iter__(self):
            return self

        def __next__(self):
            events.append(["next", self.index, self.step])
            if self.step == self.length:
                raise StopIteration
            value = [self.index, self.step]
            self.step += 1
            return value

    def combine(*items):
        events.append(["call", *items])
        if callStop and items[0][1] != 0:
            raise stop
        return sum(item[1] for item in items)

    sources = tuple(Source(i, length) for i, length in enumerate(lengths))
    cursor = map(combine, *sources, strict=True) if initial and minor >= 14 else map(combine, *sources)
    assert next(cursor) == 0
    events.clear()

    def reduce():
        fields = cursor.__reduce__()
        constructor, arguments = fields[:2]
        return [len(fields), constructor is map and arguments[0] is combine,
                len(arguments) == len(sources) + 1 and
                all(actual is source for actual, source in zip(arguments[1:], sources)),
                len(fields) == 3 and fields[2] is True]

    before = reduce()
    outcome = "skipped"
    if state != "skip":
        setter = getattr(cursor, "__setstate__", None)
        if setter is None:
            outcome = "missing"
        else:
            try:
                outcome = "none" if setter(State()) is None else "non-none"
            except LookupError as failure:
                outcome = "same-error" if failure is error else "different-error"
    after = reduce()
    results = []
    try:
        while True:
            results.append(next(cursor))
    except StopIteration as failure:
        terminal = "same-stop" if failure is stop else "stop"
    except ValueError:
        terminal = "mismatch"
    return [before, outcome, after, events, results, terminal]
