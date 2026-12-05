"""Observe an exact filter recipe and original/rebuilt iterator custody."""

from itertools import product
import json
import sys


class Finished(StopIteration):
    pass


def observe(row):
    events = []
    same = {
        f"same-{boundary}-{kind}": (Finished(boundary) if kind == "stop" else LookupError(boundary))
        for boundary, kind in product(("acquire", "source", "predicate", "truth"), ("error", "stop"))
    }
    admitted = {}
    fallback = object()

    def thrown(boundary, kind):
        raise same[f"same-{boundary}-{kind}"]

    class Item:
        def __init__(self, i, action):
            self.i, self.action = i, action

        def __bool__(self):
            events.append(["truth", str(self.i)])
            if self.action == "truth-error":
                thrown("truth", "error")
            if self.action == "truth-stop":
                thrown("truth", "stop")
            return self.action != "drop"

    class Source:
        def __init__(self):
            self.cursor = 0

        def __iter__(self):
            events.append(["iter"])
            if row.get("acquire", "ok") != "ok":
                thrown("acquire", row["acquire"])
            return self

        def __next__(self):
            index = self.cursor
            events.append(["pull", str(index)])
            if index == len(row["trials"]):
                raise StopIteration()
            self.cursor += 1
            action = row["trials"][index]
            if action in ("source-error", "source-stop"):
                thrown("source", action.split("-")[1])
            if action == "none-item":
                return None
            value = Item(index, action)
            admitted[index] = value
            return value

    def choose(value):
        index = source.cursor - 1
        action = row["trials"][index]
        events.append(["predicate", str(index)])
        assert (value is None and action == "none-item") or admitted[index] is value
        if action in ("predicate-error", "predicate-stop"):
            thrown("predicate", action.split("-")[1])
        return Item(index, action)

    def raised(error):
        identity = next((name for name, original in same.items() if error is original), None)
        return ["raise", type(error).__name__, identity or ("empty" if not error.args else str(error))]

    source = Source()
    try:
        fn = {"none": None, "bool": bool, "custom": choose}[row["predicate"]]
        stream = filter(fn, source)
    except Exception as error:
        return [events, raised(error), []]
    setup, events[:] = events[:], []
    def take(which, default, rebuilt=None):
        try:
            value = next(which, fallback) if default else next(which)
            if value is fallback:
                witness = "default"
            elif value is None:
                witness = "None"
            else:
                assert admitted[value.i] is value
                witness = f"item:{value.i}"
            outcome = ["return", witness]
        except Exception as error:
            outcome = raised(error)
        effects, events[:] = events[:], []
        step = [effects, outcome]
        return step if rebuilt is None else [which is rebuilt, *step]

    if "restored" not in row:
        return [setup, None, [take(stream, default) for default in row["defaults"]]]
    pre = take(stream, False) if row["warm"] else None
    kind, args = stream.__reduce__()
    identity = [kind is filter, args[0] is fn, args[1] is source,
                filter.__reduce__.__text_signature__]
    reduced, events[:] = events[:], []
    recreated = kind(*args)
    reconstructed, events[:] = events[:], []
    assert recreated is not stream
    turns = [
        take(recreated if which else stream, default, recreated)
        for which, default in zip(row["restored"], row["defaults"], strict=True)
    ]
    return [setup, pre, identity, reduced, reconstructed, turns]


def linked_rows(minor):
    # The asymmetric direction choices make alias-label mistakes observable.
    # Exhaustion may be resumed, unlike a permanently exhausted cursor.
    return [
        {"minor": minor, "predicate": pred, "trials": trials, "warm": warm,
         "restored": selectors, "defaults": defaults}
        for pred, trials, warm, selectors, defaults in (
            ("none", ["drop","accept","source-stop","accept","truth-error","accept"],
             False, [True,False,False,True,True,False], [False,False,True,False,True,False]),
            ("bool", ["accept","drop","truth-stop","accept","source-error","accept"],
             True, [False,False,True,False,True,False], [True,False,True,False,False,True]),
            ("custom", ["predicate-error","accept","predicate-stop","none-item","truth-error","accept"],
             False, [False,True,True,True,False,True], [False,False,True,False,False,True]),
            ("custom", ["drop","accept","truth-stop","accept","source-stop","accept"],
             True, [True,False,True,True,False,False], [False,True,False,True,True,False]),
        )
    ]


if __name__ == "__main__":
    inputs = linked_rows(sys.version_info.minor)
    print(json.dumps([[row, observe(row)] for row in inputs], ensure_ascii=True))
