"""Observe callable custody when a getter changes its own fallback mid-read."""
from itertools import product


def cases():
    return (dict(dispatch=dispatch, original=original, edit=edit, result=result)
            for dispatch, original, edit, result in product(
                ("property", "override"), (False, True),
                ("install", "remove", "keep"), ("missing", "value", "failure")))


def observe(row):
    trace = []
    first = True

    def old(receiver, key):
        trace.append(["fallback", "old", key])
        return "old"

    def new(receiver, key):
        trace.append(["fallback", "new", key])
        return "new"

    class Receiver:
        pass

    def getter(receiver):
        nonlocal first
        trace.append(["getter", first])
        if first:
            first = False
            if row["edit"] == "install":
                Receiver.__getattr__ = new
            elif row["edit"] == "remove" and row["original"]:
                del Receiver.__getattr__
        if row["result"] == "missing":
            raise AttributeError("miss")
        if row["result"] == "failure":
            raise RuntimeError("fail")
        return "property"

    def override(receiver, key):
        if key == "x":
            return getter(receiver)
        return object.__getattribute__(receiver, key)

    if row["dispatch"] == "property":
        Receiver.x = property(getter)
    else:
        Receiver.__getattribute__ = override
    if row["original"]:
        Receiver.__getattr__ = old
    obj = Receiver()
    returns = []
    for _ in range(2):
        try:
            returns.append(["return", obj.x])
        except (AttributeError, RuntimeError) as e:
            returns.append(["error", type(e).__name__])
    return [trace, returns]


if __name__ == "__main__":
    import json
    print(json.dumps([[r, observe(r)] for r in cases()], separators=(",", ":")))
