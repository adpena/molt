import itertools
import json
from itertools import product


class Marker(Exception):
    pass


def check(start, stop, step, active, bad_iter):
    observed = []
    outer = Marker("outer")
    errors = {kind: Marker(kind) for kind in ("start", "stop", "step", "iter")}

    class Bound:
        def __init__(self, kind, behavior):
            self.kind, self.behavior = kind, behavior

        def __index__(self):
            observed.append(self.kind)
            if self.behavior == "raise":
                raise errors[self.kind]
            return self.behavior

    class Source:
        def __iter__(self):
            observed.append("iter")
            if bad_iter:
                raise errors["iter"]
            return iter((1, 2, 3))

    def wrap(kind, value):
        return None if value is None else Bound(kind, value)

    def invoke():
        try:
            result = itertools.islice(
                Source(), wrap("start", start), wrap("stop", stop), wrap("step", step)
            )
        except (ValueError, Marker) as exc:
            message = str(exc)
            reason = (
                "iterator" if isinstance(exc, Marker)
                else "stop" if message.startswith("Stop argument")
                else "indices" if message.startswith("Indices for")
                else "step" if message.startswith("Step for")
                else "unexpected"
            )
            return (
                type(exc).__name__,
                next((kind for kind, value in errors.items() if exc is value), None),
                exc.__context__ is outer,
                exc.__context__ is None,
                exc.__cause__ is None,
                reason,
            )
        assert isinstance(result, itertools.islice)
        return ("success",)

    if active:
        try:
            raise outer
        except Marker:
            actual = invoke()
    else:
        actual = invoke()

    expected_events = [
        name for name, value in (("start", start), ("stop", stop)) if value is not None
    ]
    failed_bounds = start in ("raise", -1, -2) or stop in ("raise", -1, -2)
    if not failed_bounds and step is not None:
        expected_events.append("step")
    if failed_bounds or step in ("raise", -1, 0):
        reason = "stop" if stop in ("raise", -1) else "indices" if failed_bounds else "step"
        expected = ("ValueError", None, active, not active, True, reason)
    else:
        expected_events.append("iter")
        expected = (
            ("Marker", "iter", active, not active, True, "iterator")
            if bad_iter else ("success",)
        )
    assert observed == expected_events and actual == expected, (
        start, stop, step, active, bad_iter, observed, actual, expected_events, expected
    )
    return {
        "events": observed,
        "reason": actual[0] if len(actual) == 1 else actual[5],
        "identity": 29 if len(actual) > 1 and actual[1] == "iter" else None,
        "outer": 11 if len(actual) > 1 and actual[2] else None,
    }



def cases():
    return product(
        (None, "raise", -2, -1, 0, 3),
        (None, "raise", -2, -1, 0, 3),
        (None, "raise", -1, 0, 1),
        (False, True),
        (False, True),
    )


if __name__ == "__main__":
    print(json.dumps([check(*args) for args in cases()], separators=(",", ":")))
