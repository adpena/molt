"""Observe deferred annotation publication after user callbacks change the cache."""

import json
import sys
from types import ModuleType


class Witness(Exception):
    pass


ACTIONS = (
    "assign-value",
    "assign-evaluator",
    "assign-none",
    "assign-value-then-fail",
    "fail-then-retry",
    "return-nondict",
)


def observe(kind, action):
    if kind == "function":
        def owner():
            pass
    elif kind == "class":
        class owner:
            pass
    elif kind == "module":
        owner = ModuleType("annotation_custody_probe")
    else:
        raise ValueError("unknown annotation owner")

    calls = []
    error = Witness()
    generated = {"marker": "generated"}
    assigned = {"marker": "assigned"}
    later = {"marker": "later"}

    def replacement(requested):
        calls.append(["later", requested])
        return later

    def evaluator(requested):
        calls.append(["initial", requested])
        if action in ("assign-value", "assign-value-then-fail"):
            owner.__annotations__ = assigned
        elif action == "assign-evaluator":
            owner.__annotate__ = replacement
        elif action == "assign-none":
            owner.__annotate__ = None
        elif action == "return-nondict":
            return []
        if action == "assign-value-then-fail" or (
            action == "fail-then-retry" and len(calls) == 1
        ):
            raise error
        return generated

    def read():
        try:
            result = owner.__annotations__
        except (Witness, TypeError) as exc:
            return [type(exc).__name__, exc is error]
        for label, value in (("generated", generated), ("assigned", assigned), ("later", later)):
            if result is value:
                return [label, True]
        return ["other", type(result).__name__]

    owner.__annotate__ = evaluator
    reads = [read(), read(), read()]
    selected = owner.__annotate__
    if selected is evaluator:
        retained = "initial"
    elif selected is replacement:
        retained = "later"
    elif selected is None:
        retained = "none"
    else:
        retained = "other"
    return [kind, action, reads, retained, calls]


def observations():
    return [observe(kind, action) for kind in ("function", "class", "module") for action in ACTIONS]


if __name__ == "__main__":
    if sys.version_info >= (3, 14):
        for row in observations():
            print(json.dumps(row))
    else:
        print("not-applicable")
