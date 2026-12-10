"""Observe reentrant dict.setdefault and distinguish key and value identity."""

import itertools
import json

ACTIONS = ("none", "clear", "change", "add-query", "add-noise", "raise")


class Witness(Exception):
    pass


def cases():
    return itertools.product(ACTIONS, ACTIONS, (False, True), (False, True))


def observe(hash_action, eq_action, subtype, omitted):
    events = []
    marker = Witness("callback")
    values = {label: object() for label in ("original", "changed", "default", "noise")}
    values["none"] = None
    armed = False
    fired_eq = False

    class Mapping(dict):
        def __missing__(self, key):
            raise AssertionError("setdefault must bypass __missing__")

        def __setitem__(self, key, value):
            raise AssertionError("setdefault must bypass overridden __setitem__")

        def __getitem__(self, key):
            raise AssertionError("setdefault must bypass overridden __getitem__")

    mapping = Mapping() if subtype else {}

    def modify(action):
        if action == "clear":
            mapping.clear()
        elif action == "change":
            dict.__setitem__(mapping, prior, values["changed"])
        elif action == "add-query":
            mapping.clear()
            dict.__setitem__(mapping, probe, values["changed"])
        elif action == "add-noise":
            for i in range(6):
                dict.__setitem__(mapping, str(i), values["noise"])
        elif action == "raise":
            dict.__setitem__(mapping, "side", values["noise"])
            raise marker

    class Key:
        def __init__(self, name):
            self.name = name

        def __hash__(self):
            if armed:
                events.append("hash:" + self.name)
            if armed and self is probe:
                action, self.action = self.action, "none"
                modify(action)
            return 17

        def __eq__(self, other):
            nonlocal fired_eq
            if not isinstance(other, Key):
                return NotImplemented
            if armed:
                events.append("eq:" + self.name + ":" + other.name)
            if armed and not fired_eq:
                fired_eq = True
                modify(eq_action)
            return True

    def value_name(value):
        return next(label for label, expected in values.items() if value is expected)

    prior, probe = Key("stored"), Key("probe")
    probe.action = hash_action
    dict.__setitem__(mapping, prior, values["original"])
    armed = True
    try:
        answer = mapping.setdefault(probe) if omitted else mapping.setdefault(probe, values["default"])
    except Witness as err:
        assert err is marker
        label = "same-error"
    else:
        label = value_name(answer)
    armed = False
    rows = [
        [key.name if isinstance(key, Key) else key, value_name(value)]
        for key, value in dict.items(mapping)
    ]
    return [hash_action, eq_action, subtype, omitted, events, label, rows]


if __name__ == "__main__":
    for case in cases():
        print(json.dumps(observe(*case), separators=(",", ":")))
