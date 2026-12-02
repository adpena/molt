"""Actual pinned CPython's bounded mapping-pattern key stage."""
from collections.abc import Mapping
from itertools import product
from types import MappingProxyType


def cases():
    return (dict(receiver=receiver, first=first, second=second, small=small, literal=literal)
            for receiver, first, second, small, literal in product(
                ("plain", "proxy", "mapping", "dict-subclass", "unmarked"),
                ("a", "b", "x"), ("a", "b", "x"), (False, True), (False, True)))


def observe(row):
    events = []
    data = {"a": 1} if row["small"] else {"a": 1, "b": 2}

    class Keys:
        @property
        def first(self):
            events.append("key:first")
            return row["first"]

        @property
        def second(self):
            events.append("key:second")
            return row["second"]

    class PlainProtocol:
        def __len__(self):
            events.append("length")
            return len(data)

        def __iter__(self):
            return iter(data)

        def __getitem__(self, key):
            raise AssertionError(f"not item lookup: {key}")

        @property
        def get(self):
            events.append("acquire:get")

            def fetch(key, missing):
                events.append(f"get:{key}")
                return data.get(key, missing)
            return fetch

    class ProperMapping(PlainProtocol, Mapping):
        pass

    class DictOverride(dict):
        @property
        def get(self):
            events.append("acquire:get")

            def fetch(key, missing):
                events.append(f"get:{key}")
                return 7 if key == "a" else data.get(key, missing)
            return fetch

    keys = Keys()
    subject = {"plain": lambda: dict(data), "proxy": lambda: MappingProxyType(data),
               "mapping": ProperMapping, "dict-subclass": lambda: DictOverride(data),
               "unmarked": PlainProtocol}[row["receiver"]]()
    try:
        if row["literal"]:
            match subject:
                case {keys.first: 99, keys.second: second}:
                    outcome = ["match", 99, second]
                case _:
                    outcome = ["miss"]
        else:
            match subject:
                case {keys.first: first, keys.second: second}:
                    outcome = ["match", first, second]
                case _:
                    outcome = ["miss"]
    except ValueError:
        outcome = ["error", "ValueError"]
    return [events, outcome]


if __name__ == "__main__":
    import json
    print(json.dumps([[r, observe(r)] for r in cases()], separators=(",", ":")))
