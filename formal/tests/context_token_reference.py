"""Observe ContextVar token ownership using real, independent Context objects."""

from __future__ import annotations

import contextvars
import itertools


def probe(steps):
    variables = [contextvars.ContextVar("same", default="default") for _ in range(2)]
    contexts = [contextvars.Context(), contextvars.Context()]
    tokens = []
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


if __name__ == "__main__":
    import json

    print(json.dumps([probe(steps) for steps in cases()], separators=(",", ":")))
