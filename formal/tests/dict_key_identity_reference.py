"""Measure insertion order, key custody, and pure key-probe failures on CPython."""
from itertools import product


def cases():
    return (
        dict(operation=op, relation=relation, failure=failure)
        for op, relation, failure in product(
            ("assign", "setdefault", "pop", "reinsert", "getitem", "get"),
            ("same", "equal", "collision", "absent"),
            ("none", "hash", "equality"),
        )
    )


def observe(row):
    events = []
    fault = ValueError("key hook")
    active = False

    class Key:
        def __init__(self, name, group, hash_value):
            self.name, self.group, self.hash_value = name, group, hash_value

        def __hash__(self):
            if active:
                events.append(["hash", self.name])
                if row["failure"] == "hash" and self is query:
                    raise fault
            return self.hash_value

        def __eq__(self, other):
            if active:
                events.append(["eq", self.name, other.name])
                if row["failure"] == "equality" and other is query:
                    raise fault
            return self.group == other.group

    first = Key("first", "existing", 7)
    other = Key("other", "other", 18)
    d = {first: 1, other: 2}
    query = {
        "same": first,
        "equal": Key("query", "existing", 7),
        "collision": Key("query", "new", 7),
        "absent": Key("query", "new", 29),
    }[row["relation"]]
    active = True

    try:
        op = row["operation"]
        result = None
        if op == "assign":
            d[query] = 9
        elif op == "setdefault":
            result = d.setdefault(query, 9)
        elif op == "pop":
            result = d.pop(query)
        elif op == "reinsert":
            result = d.pop(query)
            d[query] = 9
        elif op == "getitem":
            result = d[query]
        elif op == "get":
            result = d.get(query, "fallback")
    except (ValueError, KeyError) as exc:
        answer = ["raise", type(exc).__name__, exc is fault,
                  isinstance(exc, KeyError) and exc.args[0] is query]
    else:
        answer = ["return", result]

    return [events, answer, [[key.name, val] for key, val in d.items()]]
