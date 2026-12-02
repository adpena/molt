"""Observe dictionary comparison restarting when a colliding key mutates storage."""
from itertools import product


def cases():
    return ({"operation": op, "mutation": mutation, "outcome": outcome}
            for op, mutation, outcome in product(
                ("getitem", "get", "contains", "setdefault", "assign", "pop"),
                ("none", "clear", "keep-key-change-value", "replace-key", "delete-key", "delete-other"),
                ("false", "true", "raises")))


def observe(row):
    trace = []
    error = RuntimeError("original comparison error")
    fired = False

    class Key:
        def __init__(self, name):
            self.name = name

        def __hash__(self):
            trace.append(["hash", self.name])
            return 19

        def __eq__(self, other):
            nonlocal fired
            trace.append(["eq", self.name, other.name])
            if not fired and self.name == "resident":
                fired = True
                action = row["mutation"]
                if action == "clear":
                    table.clear()
                elif action == "keep-key-change-value":
                    table[resident] = 33
                elif action == "replace-key":
                    table.clear()
                    table[replacement] = 44
                elif action == "delete-key":
                    del table[resident]
                elif action == "delete-other":
                    del table["ordinary"]
                if row["outcome"] == "raises":
                    raise error
                return row["outcome"] == "true"
            return self.name == "replacement"

    resident, query, replacement = (Key(name) for name in ("resident", "query", "replacement"))
    table = {resident: 11, "ordinary": 22}
    trace.clear()
    try:
        op = row["operation"]
        if op == "getitem":
            val = table[query]
        elif op == "get":
            val = table.get(query, "fallback")
        elif op == "contains":
            val = query in table
        elif op == "setdefault":
            val = table.setdefault(query, 66)
        elif op == "assign":
            table[query] = 66
            val = None
        else:
            val = table.pop(query)
        result = ["return", val]
    except (RuntimeError, KeyError) as exc:
        result = ["error", type(exc).__name__, exc is error]
    return [trace, result, [[key.name if isinstance(key, Key) else key, value]
                            for key, value in table.items()]]


if __name__ == "__main__":
    import json
    print(json.dumps([[r, observe(r)] for r in cases()], separators=(",", ":")))
