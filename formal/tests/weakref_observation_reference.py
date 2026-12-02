"""Pinned CPython weakref target lifetime, hashing, and rich-result observations."""
import itertools
import json
import weakref


def observe(operation, aliases, lifetime, first):
    events = []
    payload = object()
    failure = ValueError("hook")
    hash_calls = 0

    class Target:
        def __init__(self, name):
            self.name = name

        def __hash__(self):
            nonlocal hash_calls
            hash_calls += 1
            events.append(["hash", self.name, hash_calls])
            if first == "raise" and hash_calls == 1:
                raise failure
            return 41 if hash_calls == 1 else 73

        def __eq__(self, other):
            events.append(["eq", self.name, other.name])
            if first == "raise":
                raise failure
            return payload

        def __ne__(self, other):
            events.append(["ne", self.name, other.name])
            if first == "raise":
                raise failure
            return payload

    def compare_liveness():
        return [left() is not None, right() is not None]

    def normalize(call):
        try:
            result = call()
        except (TypeError, ValueError) as exc:
            # Drop the traceback frame after observing identity so it cannot
            # retain the referent independently of its intended test lifetime.
            exc.__traceback__ = None
            return ["error", type(exc).__name__, exc is failure]
        if result is payload:
            return ["same-payload"]
        if result is NotImplemented:
            return ["NotImplemented"]
        return ["return", result]

    def callback(label):
        def on_clear(ref):
            events.append(["clear", label, ref() is None])
        return on_clear

    a = Target("a")
    b = a if aliases != "distinct-target" else Target("b")
    left = weakref.ref(a, callback("left"))
    right = left if aliases == "same-ref" else weakref.ref(b, callback("right"))
    prepared = None
    if operation == "hash" and first != "none":
        prepared = normalize(lambda: hash(left))
    if lifetime == "left-dead":
        a = None
        if aliases != "distinct-target":
            b = None
    if lifetime == "both-dead":
        a = b = None
    alive = compare_liveness()
    if operation == "hash":
        outcomes = [normalize(lambda: hash(left)), normalize(lambda: hash(left))]
    elif operation == "eq":
        outcomes = [normalize(lambda: left == right)]
    elif operation == "ne":
        outcomes = [normalize(lambda: left != right)]
    else:
        outcomes = [normalize(lambda: left.__eq__(None))]
    return [alive, prepared, outcomes, events[:]]


def cases():
    return itertools.product(
        ("hash", "eq", "ne", "eq-other"),
        ("same-ref", "same-target", "distinct-target"),
        ("live", "left-dead", "both-dead"),
        ("none", "success", "raise"),
    )


if __name__ == "__main__":
    print(json.dumps([[args, observe(*args)] for args in cases()], separators=(",", ":")))
