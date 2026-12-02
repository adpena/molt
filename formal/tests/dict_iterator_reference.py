"""Observe live dict iterator custody, exhaustion, and two kinds of mutation."""
from itertools import product
import sys


def cases():
    for direction, view, prefix, action in product(
        ("forward", "reverse"), ("direct", "keys", "values", "items"),
        (0, 1, 3, 4), ("none", "overwrite", "insert", "delete",
                       "replace-first", "replace-last", "replace-middle", "clear")):
        yield dict(direction=direction, view=view, prefix=prefix, action=action,
                   minor=sys.version_info.minor, layout="regular")
    for view, layout in product(("direct", "keys", "values", "items"),
                                ("repacked-extra", "repacked-short")):
        yield dict(direction="reverse", view=view, prefix=1, action="repack",
                   minor=sys.version_info.minor, layout=layout)


def observe(row):
    layout = row["layout"]
    if layout == "regular":
        d = dict(a=11, b=22, c=33)
    else:
        d = dict(x=1, y=2, a=11, b=22)
        del d["x"], d["y"]
    source = d if row["view"] == "direct" else getattr(d, row["view"])()
    it = iter(source) if row["direction"] == "forward" else reversed(source)

    def pull():
        try:
            value = next(it)
        except StopIteration:
            return ["stop"]
        except RuntimeError as ex:
            return ["error", str(ex)]
        return ["value", list(value) if isinstance(value, tuple) else value]

    before = [pull() for _ in range(row["prefix"])]
    action = row["action"]
    if action == "repack":
        d.clear()
        d["a"] = 11
        if layout == "repacked-extra":
            d["unused"] = 33
        d["b"] = 22
        if layout == "repacked-extra":
            del d["unused"]
    elif action == "overwrite":
        d["b"] = 99
    elif action == "insert":
        d["z"] = 77
    elif action == "delete":
        del d["b"]
    elif action.startswith("replace-"):
        key = {"replace-first": "a", "replace-middle": "b", "replace-last": "c"}[action]
        del d[key]
        d["z"] = 77
    elif action == "clear":
        d.clear()
    return [before, [pull() for _ in range(6)], list(map(list, d.items()))]


if __name__ == "__main__":
    import json
    print(json.dumps([[r, observe(r)] for r in cases()], separators=(",", ":")))
