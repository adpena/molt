"""Observe the public import registry's get callback without leaking registry mutations."""

import builtins
import importlib
import itertools
import sys
import types


def observe(retained, api, action):
    name = "_molt_formal_public_module_get_probe"
    registry = sys.modules
    assert name not in registry
    retained_module, old, new = (types.ModuleType(name) for _ in range(3))
    events = []
    marker = ValueError("lookup failure")

    class Rebound(dict):
        def get(self, key, *args):
            events.append("rebound.get")
            return super().get(key, *args)

    class Visible(dict):
        def get(self, key, *args):
            events.append("visible.get")
            if action == "replace":
                sys.modules = Rebound({name: new})
            elif action == "hide":
                del sys.modules
            elif action == "fail":
                raise marker
            return old

    if retained:
        registry[name] = retained_module
    try:
        sys.modules = Visible({name: old})
        call = builtins.__import__ if api == "builtin" else importlib.import_module
        try:
            value = call(name)
        except (AttributeError, ValueError) as exc:
            outcome = "same-error" if exc is marker else type(exc).__name__
        else:
            matches = [(retained_module, "retained"), (old, "old"), (new, "new")]
            outcome = next((label for obj, label in matches if value is obj), "other")
        return [events, outcome]
    finally:
        sys.modules = registry
        registry.pop(name, None)


def scenarios():
    return [dict(retained=r, api=a, action=x) for r, a, x in itertools.product(
        (False, True), ("builtin", "importlib"), ("stable", "replace", "hide", "fail")
    )]


if __name__ == "__main__":
    import json
    print(json.dumps([[row, observe(**row)] for row in scenarios()], separators=(",", ":")))
