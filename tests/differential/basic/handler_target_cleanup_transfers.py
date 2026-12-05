"""Bounded CPython traces for except-as target cleanup on control transfers."""
from itertools import product


def observe(mode, replace):
    events = []
    caught = ValueError("caught")
    outgoing = LookupError("outgoing")
    other = object()

    def run():
        e = "prior"

        def read():
            try:
                if e is caught:
                    return "caught"
                if e is other:
                    return "replacement"
                return e
            except NameError:
                return "closure-unbound"

        try:
            for _ in range(1):
                try:
                    raise caught
                except ValueError as e:
                    events.append(["entry", read()])
                    if replace:
                        e = other
                    events.append(["body", read()])
                    if mode == "return":
                        return read
                    if mode == "break":
                        break
                    if mode == "continue":
                        continue
                    if mode == "raise":
                        raise outgoing
                    if mode == "reraise":
                        raise
                events.append(["after-handler", read()])
        finally:
            events.append(["cleanup", read()])
        try:
            e
        except UnboundLocalError:
            events.append(["owner-unbound"])
        return read

    try:
        reader = run()
        result = ["return", reader()]
    except (LookupError, ValueError) as exc:
        result = ["raise", exc is outgoing, exc is caught, exc.__context__ is caught]
    return [events, result]


def cases():
    return product(("fallthrough", "return", "break", "continue", "raise", "reraise"),
                   (False, True))


if __name__ == "__main__":
    import json
    print(json.dumps([[c, observe(*c)] for c in cases()], separators=(",", ":")))
