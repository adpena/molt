from collections.abc import Mapping
from itertools import product


def cases():
    return (dict(mode=mode, getter=getter, copier=copier)
            for mode, getter, copier in product(
                ("whole", "capture", "literal-miss"),
                ("present", "missing", "deletes", "raises"),
                ("normal", "keys-fail", "item-fail")))


def observe(row):
    data = {"a": 1, "b": 2}
    trace = []
    failure = RuntimeError("callback")

    class Subject(Mapping):
        def __len__(self):
            trace.append("length")
            return len(data)

        def __iter__(self):
            raise AssertionError("use the keys protocol")

        def __getitem__(self, key):
            trace.append("item:" + key)
            if row["copier"] == "item-fail":
                raise failure
            return data[key]

        def keys(self):
            trace.append("keys")
            if row["copier"] == "keys-fail":
                raise failure
            return list(data)

        def get(self, key, missing):
            trace.append("get:" + key)
            if row["getter"] == "raises":
                raise failure
            if row["getter"] == "missing":
                return missing
            if row["getter"] == "deletes":
                return data.pop(key)
            return data.get(key, missing)

    subject = Subject()
    try:
        if row["mode"] == "whole":
            match subject:
                case {**remaining}:
                    ans = ["match", None, [list(pair) for pair in remaining.items()]]
                case _:
                    ans = ["miss"]
        elif row["mode"] == "capture":
            match subject:
                case {"a": item, **remaining}:
                    ans = ["match", item, [list(pair) for pair in remaining.items()]]
                case _:
                    ans = ["miss"]
        else:
            match subject:
                case {"a": 99, **remaining}:
                    ans = ["unexpected"]
                case _:
                    ans = ["miss"]
    except (RuntimeError, KeyError) as e:
        ans = ["error", type(e).__name__, e is failure]
    return [trace, ans]


if __name__ == "__main__":
    import json
    print(json.dumps([[r, observe(r)] for r in cases()], separators=(",", ":")))
