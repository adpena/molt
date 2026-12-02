"""Observe ContextVar token ownership using real, independent Context objects."""

from __future__ import annotations

import contextvars
import itertools


def probe(steps):
    variables = [contextvars.ContextVar("same", default="default") for _ in range(2)]
    contexts = [contextvars.Context(), contextvars.Context()]
    tokens = []
    observers = []
    events = []
    for op, ctx, var, value in steps:
        context = contexts[ctx]
        variable = variables[var]

        def perform():
            if op == "set":
                token = variable.set(value)
                tokens.append(token)
                return ["set", len(tokens) - 1, token.var is variable,
                        None if token.old_value is contextvars.Token.MISSING else token.old_value]
            try:
                variable.reset(tokens[value])
            except (RuntimeError, ValueError, LookupError) as exc:
                reason = str(exc)
                if "different ContextVar" in reason:
                    reason = "variable"
                elif "different Context" in reason:
                    reason = "context"
                else:
                    reason = type(exc).__name__
                return ["raise", reason]
            return ["reset"]

        if op.startswith("watch-"):
            mode = op.removeprefix("watch-")
            iterator = iter(context) if mode == "iter" else getattr(context, mode)()
            observers.append((mode, iterator))
            event = ["watch"]
        elif op == "drain":
            mode, iterator = observers[value]
            if mode == "values":
                values = sorted(iterator)
            elif mode == "items":
                values = sorted((variables.index(key), val) for key, val in iterator)
                values = [list(item) for item in values]
            else:
                values = sorted(variables.index(key) for key in iterator)
            event = ["drain", values]
        elif op == "copy":
            contexts.append(context.run(contextvars.copy_context))
            event = ["copy"]
        else:
            event = context.run(perform)
        bindings = [[c.get(v) for v in variables] for c in contexts]
        events.append([event, bindings])
    return events


def cases():
    for first, second in itertools.product((0, 1), repeat=2):
        a, b = ("set", 0, 0, 11), ("set", 0, 0, 22)
        steps = [a, b]
        if first == second:
            steps += [("set", 1, 1, 33)]
        for locations in itertools.product(itertools.product((0, 1), repeat=2), repeat=2):
            invalid_then_valid = [
                ("reset", *locations[0], first),
                ("reset", 0, 0, first),
                ("reset", *locations[1], second),
                ("reset", 0, 0, second),
                ("reset", 1, 1, first),
            ]
            yield [list(step) for step in steps + invalid_then_valid]
    for origin, key, initial, order in itertools.product(
        range(2), range(2), (False, True), (False, True)
    ):
        steps = [("set", origin, key, 7)] if initial else []
        parent_token = len(steps)
        steps += [
            ("set", origin, key, 11),
            ("copy", origin, 0, 2),
            ("reset", 2, key, parent_token),  # Equal bindings do not confer ownership.
        ]
        copy_token = parent_token + 1
        steps += [("set", 2, key, 22)]
        parent_reset = ("reset", origin, key, parent_token)
        child_reset = ("reset", 2, key, copy_token)
        steps += [
            ("reset", 2, key, parent_token),
            ("reset", origin, key, copy_token),
            *([child_reset, parent_reset] if order else [parent_reset, child_reset]),
            ("set", origin, 1 - key, 33),
            ("set", 2, 1 - key, 44),
        ]
        yield [list(step) for step in steps]


def observer_cases():
    for mode, origin, bound, start in itertools.product(
        ("keys", "values", "items", "iter"), range(2), (False, True), (False, True)
    ):
        steps = [("set", origin, 0, 50)] if bound else []
        steps += [
            ("watch-" + mode, origin, 0, 0),
            ("set", origin, 1, 30),
            ("watch-" + mode, origin, 0, 1),
            ("copy", origin, 0, 2),
            ("set", 2, 0, 10),
            ("watch-" + mode, 2, 0, 2),
            ("set", origin, 0, 20),
            ("set", 2, 1, 20),
        ]
        if bound:
            steps += [("reset", origin, 0, 0)]
        order = (1, 0, 2) if start else (0, 2, 1)
        steps += [("drain", origin, 0, i) for i in (*order, *order)]
        yield [list(step) for step in steps]


if __name__ == "__main__":
    import json

    print(json.dumps([probe(steps) for steps in cases()], separators=(",", ":")))
