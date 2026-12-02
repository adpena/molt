"""Compare optional lookup and required lookup under identity-bearing exceptions."""
from itertools import product
import sys


class Absent(AttributeError):
    pass


def cases():
    return (dict(operation=op, route=route, fallback=fall, active=active)
            for op, route, fall, active in product(
                ("required", "default", "hasattr"),
                ("value", "attribute", "subclass", "failure"),
                ("none", "value", "attribute", "failure"), (False, True)))


def observe(row):
    trace = []
    outer = KeyError("already handled")
    first_error = {"attribute": AttributeError("getter"),
                   "subclass": Absent("getter"),
                   "failure": RuntimeError("getter")}.get(row["route"])
    fallback_error = {"attribute": Absent("fallback"),
                      "failure": ValueError("fallback")}.get(row["fallback"])
    class Found:
        def __bool__(self):
            trace.append(["unexpected truth test"])
            raise AssertionError("presence lookup tested the value's truth")

    value, fallback_value, default = Found(), Found(), Found()

    class Receiver:
        @property
        def name(self):
            trace.append(["getter", sys.exception() is outer])
            if first_error is not None:
                raise first_error
            return value

    if row["fallback"] != "none":
        def miss(self, name):
            trace.append(["fallback", name, sys.exception() is outer,
                          sys.exception() is first_error and first_error is not None])
            if fallback_error is not None:
                raise fallback_error
            return fallback_value
        Receiver.__getattr__ = miss
    receiver = Receiver()

    def call():
        try:
            op = row["operation"]
            if op == "required":
                result = getattr(receiver, "name")
            elif op == "default":
                result = getattr(receiver, "name", default)
            else:
                result = hasattr(receiver, "name")
        except (AttributeError, RuntimeError, ValueError) as exc:
            return ["error", type(exc).__name__, exc is first_error, exc is fallback_error,
                    exc.__context__ is outer, exc.__context__ is first_error and first_error is not None]
        if result is value:
            return ["result", "getter"]
        if result is fallback_value:
            return ["result", "fallback"]
        if result is default:
            return ["result", "default"]
        return ["result", result]

    if row["active"]:
        try:
            raise outer
        except KeyError:
            result = call()
            still = sys.exception() is outer
    else:
        result = call()
        still = sys.exception() is outer
    return [trace, result, still]


if __name__ == "__main__":
    import json
    print(json.dumps([[c, observe(c)] for c in cases()], separators=(",", ":")))
