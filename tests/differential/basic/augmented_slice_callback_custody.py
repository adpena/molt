"""Augmented slice key custody, with actual CPython callback observations."""
from itertools import product


def cases():
    return product((False, True), (False, True), ("normal", "load", "rhs", "operator", "store"))


def observe(explicit, constant, failure):
    events = []
    load_key = None
    error = LookupError(failure)

    class Value:
        def __iadd__(self, other):
            events.append(["iadd", other])
            if failure == "operator":
                raise error
            return "new"

    class Box:
        def __getitem__(self, key):
            nonlocal load_key
            load_key = key
            events.append(["get", key.start, key.stop, key.step])
            if failure == "load":
                raise error
            return Value()

        def __setitem__(self, key, value):
            events.append(["set", key.start, key.stop, key.step, key is load_key, value])
            if failure == "store":
                raise error

    box = Box()
    def receiver():
        events.append("receiver")
        return box

    def stop():
        events.append("stop")
        return 5

    def rhs():
        events.append("rhs")
        if failure == "rhs":
            raise error
        return 2

    try:
        if constant and explicit:
            receiver()[:5:None] += rhs()
        elif constant:
            receiver()[:5] += rhs()
        elif explicit:
            receiver()[:stop():None] += rhs()
        else:
            receiver()[:stop()] += rhs()
        result = ["return"]
    except LookupError as exc:
        result = ["error", exc is error]
    return [events, result]


if __name__ == "__main__":
    import json
    print(json.dumps([[row, observe(*row)] for row in cases()], separators=(",", ":")))
