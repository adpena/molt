"""min/max keep the first tie and never ask for extra iterator elements."""
import sys


def rows():
    return [
        {"kind": kind, "mode": mode}
        for kind in ("min", "max")
        for mode in (
            "normal", "empty", "default", "iter-fails", "next-fails",
            "key-fails", "compare-fails", "truth-fails", "variadic-default",
        )
    ]


def observe(kind, mode):
    trace = []
    payload = [(label, score) for label, score in (("A", 2), ("B", 2), ("C", 1), ("D", 3))]
    default = object()
    failure = LookupError("callback")
    ambient = RuntimeError("ambient")

    class Result:
        def __init__(self, label, value):
            self.label = label
            self.value = value

        def __bool__(self):
            trace.append("truth:" + self.label)
            if mode == "truth-fails":
                raise failure
            return self.value

    class Key:
        def __init__(self, item):
            self.label, self.score = item

        def __lt__(self, other):
            trace.append("lt:" + self.label + ":" + other.label)
            if mode == "compare-fails":
                raise failure
            return Result(self.label, self.score < other.score)

        def __gt__(self, other):
            trace.append("gt:" + self.label + ":" + other.label)
            if mode == "compare-fails":
                raise failure
            return Result(self.label, self.score > other.score)

    class Source:
        def __init__(self):
            self.index = 0

        def __iter__(self):
            trace.append("iter")
            if mode == "iter-fails":
                raise failure
            return self

        def __next__(self):
            idx = self.index
            if mode == "next-fails" and idx == 1:
                trace.append("next:failure")
                raise failure
            if mode in ("empty", "default") or idx == len(payload):
                trace.append("next:stop")
                raise StopIteration
            self.index += 1
            item = payload[idx]
            trace.append("next:" + item[0])
            return item

    def key(item):
        trace.append("key:" + item[0])
        if mode == "key-fails" and item[0] == "B":
            raise failure
        return Key(item)

    extreme = min if kind == "min" else max
    try:
        raise ambient
    except RuntimeError:
        try:
            if mode == "default":
                result = extreme(Source(), key=key, default=default)
            elif mode == "variadic-default":
                result = extreme(payload[0], payload[1], key=key, default=default)
            else:
                result = extreme(Source(), key=key)
        except (TypeError, ValueError, LookupError) as error:
            outcome = ["raise", type(error).__name__, error is failure, error.__context__ is ambient]
        else:
            outcome = ["return", "default" if result is default else result[0],
                       result is default or any(result is item for item in payload)]
        return [trace, outcome, sys.exception() is ambient]


if __name__ == "__main__":
    for row in rows():
        print(row["kind"], row["mode"], observe(**row))
