"""Compare zip's resumable, externally visible child-step protocol."""

from itertools import product


def inputs():
    # Exercise all declared shape bounds with live, aliased child state.
    yield {
        "strict": True,
        "routes": [0] * 8,
        "streams": [["item:bound"] * 16] + [[] for _ in range(7)],
        "calls": 16,
    }
    patterns = [
        [],
        ["item:a"],
        ["item:a", "item:b"],
        ["stop:s", "item:b"],
        ["error:e", "item:b"],
        ["item:a", "end", "item:c"],
    ]
    for strict in (False, True):
        for left, right in product(patterns, repeat=2):
            yield {
                "strict": strict,
                "routes": [0, 1],
                "streams": [left, right],
                "calls": 4,
            }
        for routes, streams in (
            ([], []),
            ([0], [["stop:first", "item:a", "error:user", "item:b"]]),
            ([0, 1, 2], [["item:a"], ["item:b"], ["stop:last"]]),
            ([0, 1, 2], [[], ["stop:middle"], ["item:extra", "item:extra2"]]),
            ([0, 1, 2], [[], ["stop:middle"], ["error:identity", "item:resume"]]),
            ([0, 1, 2], [[], ["item:extra"], ["error:not-observed"]]),
            ([0, 0], [["item:a", "item:b", "item:c"]]),
            (
                [0, 0, 1],
                [["stop:first", "item:alias-probe", "item:alias-resume"], ["item:b"]],
            ),
            ([0, 1], [["error:first", "item:a"], ["error:second", "item:b"]]),
        ):
            yield {"strict": strict, "routes": routes, "streams": streams, "calls": 5}


def observe(case):
    trace = []
    labels = {}

    class Script:
        def __init__(self, coordinate, steps):
            self.coordinate = coordinate
            self.steps = iter(steps)

        def __iter__(self):
            return self

        def __next__(self):
            trace.append(self.coordinate)
            token = next(self.steps, "end")
            kind, _, label = token.partition(":")
            if kind == "item":
                return label
            if kind == "end":
                # Public no-argument exhaustion, not a C slot-level NULL test.
                raise StopIteration
            # Match identity, not just class and message; reconstruction now
            # yields a different observation from rethrowing the stored object.
            text = "source-message:" + label
            error = StopIteration(text) if kind == "stop" else RuntimeError(text)
            labels[id(error)] = (error, label)
            raise error

    streams = [Script(i, tokens) for i, tokens in enumerate(case["streams"])]
    zipped = zip(*(streams[index] for index in case["routes"]), strict=case["strict"])
    outcomes = []
    for _ in range(case["calls"]):
        trace.clear()
        try:
            items = next(zipped)
        except (StopIteration, RuntimeError, ValueError) as error:
            original = labels.get(id(error))
            if original is not None and original[0] is error:
                witness = original[1]
            elif isinstance(error, StopIteration) and not error.args:
                witness = "empty"
            else:
                witness = str(error)
            result = ["raise", type(error).__name__, witness]
        else:
            result = ["return", *items]
        outcomes.append([trace.copy(), result])
    return outcomes


if __name__ == "__main__":
    for row in inputs():
        print(observe(row))
