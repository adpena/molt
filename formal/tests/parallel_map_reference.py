"""map dispatches only complete argument rows; strict starts with Python 3.14."""
import sys


def rows():
    scenarios = [
        ("equal", [2, 2, 2], 3, 3), ("first-short", [0, 0, 1], 3, 3),
        ("early-short", [1, 0, 1], 3, 3), ("late-short", [1, 1, 0], 3, 3),
        ("probe-error", [0, 0, 0], 2, 0), ("pull-error", [1, 1, 1], 1, 0),
        ("call-error", [2, 2, 2], 3, 3), ("call-stop", [2, 2, 2], 3, 3),
    ]
    return [dict(mode=mode, lengths=lengths, fault=bad, when=when, keyword=keyword,
                 minor=sys.version_info.minor)
            for mode, lengths, bad, when in scenarios
            for keyword in ("omitted", "false", "true", "bool-error")]


def observe(mode, lengths, fault, when, keyword, minor):
    if minor != sys.version_info.minor:
        raise ValueError("wrong reference interpreter")
    trace = []
    ambient = RuntimeError("ambient")
    error = LookupError("callback failure")
    done = StopIteration("mapping result")

    class Switch:
        def __bool__(self):
            trace.append(["strict-bool"])
            raise error

    class Source:
        def __init__(self, index, length):
            self.index = index
            self.length = length
            self.read = 0

        def __iter__(self):
            trace.append(["iter", self.index])
            return self

        def __next__(self):
            step = self.read
            trace.append(["next", self.index, step])
            if self.index == fault and step == when:
                raise error
            if step == self.length:
                raise StopIteration
            self.read += 1
            return [self.index, step]

    def combine(a, b, c):
        trace.append(["call", a, b, c])
        if mode == "call-error":
            raise error
        if mode == "call-stop":
            raise done
        return a[1] + b[1] + c[1]

    sources = [Source(i, length) for i, length in enumerate(lengths)]
    outputs = []
    try:
        raise ambient
    except RuntimeError:
        try:
            if keyword == "omitted":
                cursor = map(combine, *sources)
            elif keyword == "bool-error":
                cursor = map(combine, *sources, strict=Switch())
            else:
                cursor = map(combine, *sources, strict=keyword == "true")
            trace.append(["ready"])
            while True:
                outputs.append(next(cursor))
        except StopIteration as failure:
            outcome = ["stop", failure is done]
        except (ValueError, TypeError, LookupError) as failure:
            outcome = ["raise", type(failure).__name__, failure is error,
                       failure.__context__ is ambient]
        return [trace, outputs, outcome, sys.exception() is ambient]


if __name__ == "__main__":
    for row in rows():
        print({key: val for key, val in row.items() if key != "minor"}, observe(**row))
