"""Suspension preserves a binding until an actual handler exit."""
from itertools import product
import sys


def observe(ending, replace):
    events = []
    held = ValueError("held")
    outer = LookupError("external throw")
    replacement = object()

    def gen():
        alias = "prior"
        def read():
            try:
                if alias is held:
                    return "held"
                if alias is replacement:
                    return "replacement"
                return alias
            except NameError:
                return "unbound"
        try:
            try:
                raise held
            except ValueError as alias:
                if replace:
                    alias = replacement
                events.append(["before-yield", read(), sys.exception() is held])
                received = yield read
                events.append(["resumed", read(), sys.exception() is held, received])
        finally:
            current = sys.exception()
            events.append(["finally", read(), None if current is None else type(current).__name__])

    generator = gen()
    reader = next(generator)
    paused = reader()
    try:
        if ending == "next":
            next(generator)
        elif ending == "send":
            generator.send(19)
        elif ending == "close":
            generator.close()
        else:
            generator.throw(outer)
        ending_result = ["return"]
    except StopIteration as exc:
        ending_result = ["stop", exc.value is None]
    except LookupError as exc:
        ending_result = ["raise", exc is outer, exc.__context__ is held]
    return [events, paused, ending_result, reader()]


def cases():
    return product(("next", "send", "close", "throw"), (False, True))


if __name__ == "__main__":
    import json
    print(json.dumps([[case, observe(*case)] for case in cases()], separators=(",", ":")))
