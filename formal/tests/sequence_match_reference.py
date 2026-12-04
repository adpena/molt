"""Bounded structural sequence unpacking with observable, different protocols."""
from itertools import product


def cases():
    for p, n, it, s in product(
        ("fixed", "capture-rest", "drop-rest", "all-wildcards"), (1, 2, 3, 4),
        ("normal", "short", "long", "fail"), (False, True),
    ):
        yield dict(pattern=p, length=n, iterator=it, shrinks=s)
    for n, it in product(range(5), ("normal", "fail")):
        yield dict(pattern="sole-discard", length=n, iterator=it, shrinks=False)
    for n, first, second, fault in product(
        range(4), (0, 1, 4), (0, 1, 4),
        ("none", "admission", "length-first", "item-first", "length-second", "item-second"),
    ):
        yield dict(pattern="two-live-suffixes", initial=n, first=first, second=second, fault=fault)


def observe_live_suffix_pair(row):
    events = []
    failure = RuntimeError("length or item")
    lengths = iter((
        ("admission", row["initial"]), ("first", row["first"]), ("second", row["second"]),
    ))
    item_positions = iter(("first", "second"))

    class Subject(list):
        def __len__(self):
            position, length = next(lengths)
            events.append(f"length:{position}")
            if row["fault"] in (position, f"length-{position}"):
                raise failure
            events.append(f"length:{length}")
            return length

        def __getitem__(self, index):
            position = next(item_positions)
            events.append(f"item:{index}")
            if row["fault"] == f"item-{position}":
                raise failure
            return 100 + index

    subject = Subject()
    answer = ["miss"]
    try:
        match subject:
            case [*_, first, second]:
                answer = ["live-suffix", first, second]
    except RuntimeError as reason:
        answer = ["error", type(reason).__name__, reason is failure]
    return [events, answer]


def observe(row):
    if row["pattern"] == "two-live-suffixes":
        return observe_live_suffix_pair(row)
    events = []
    underlying = [1, 2, 3, 4][:row["length"]]
    error = RuntimeError("iterator")
    length_error = RuntimeError("length")

    class Subject(list):
        def __len__(self):
            if row["pattern"] == "sole-discard":
                events.append("length:unexpected")
                raise length_error
            size = list.__len__(self)
            events.append(f"length:{size}")
            return size

        def __iter__(self):
            events.append("iterator")
            if row["iterator"] == "fail":
                raise error
            return iter({"short": [9], "normal": [9, 8, 7], "long": [9, 8, 7, 6]}[row["iterator"]])

        def __getitem__(self, idx):
            events.append(f"item:{idx}")
            got = super().__getitem__(idx)
            if idx == 0 and row["shrinks"]:
                self.pop()
            return got

    mode = row["pattern"]
    subject = Subject(underlying)
    ans = ["miss"]
    try:
        if mode == "fixed":
            match subject:
                case [a, b, c]:
                    ans = ["fixed", a, b, c]
        elif mode == "capture-rest":
            match subject:
                case [a, *mid, z]:
                    ans = ["capture-rest", a, mid, z]
        elif mode == "drop-rest":
            match subject:
                case [a, *_, z]:
                    ans = ["drop-rest", a, z]
        elif mode == "sole-discard":
            match subject:
                case [*_]:
                    ans = ["sole-discard"]
        else:
            match subject:
                case [_, *_, _]:
                    ans = ["all-wildcards"]
    except (RuntimeError, ValueError, IndexError) as exc:
        ans = ["error", type(exc).__name__, exc is error]
    return [events, ans]


if __name__ == "__main__":
    import json
    print(json.dumps([[row, observe(row)] for row in cases()], separators=(",", ":")))
