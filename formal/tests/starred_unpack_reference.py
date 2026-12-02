"""Extended unpack consumes the prefix before the iterator owns list length hints."""
from itertools import product


def cases():
    return (dict(form=form, behavior=behavior)
            for form, behavior in product(
                ("fixed", "bound-star", "star-only", "assign"),
                ("plain", "alternate", "hint-error", "tail-error", "short", "empty")))


def observe(row):
    trace = []
    fail = RuntimeError("unpack callback")
    mode = row["behavior"]
    source_values = {"empty": [], "short": [9]}.get(mode, [9, 8, 7])

    class It:
        def __init__(self, items, name):
            self.items = items
            self.name = name
            self.position = 0

        def __iter__(self):
            trace.append(f"iter:{self.name}")
            if self.name == "original" and mode == "alternate":
                return It([60, 50, 40], "alternate")
            return self

        def __length_hint__(self):
            trace.append(f"hint:{self.name}:{self.position}")
            if mode == "hint-error":
                raise fail
            return 100

        def __next__(self):
            index = self.position
            trace.append(f"next:{self.name}:{index}")
            if mode == "tail-error" and index == 1:
                raise fail
            if index == len(self.items):
                raise StopIteration
            self.position += 1
            return self.items[index]

    class Subject(list):
        def __len__(self):
            trace.append("length:subject")
            return 3

        def __iter__(self):
            trace.append("iter:subject")
            return It(source_values, "original")

        def __getitem__(self, index):
            raise AssertionError(f"must not index: {index}")

    subject = Subject([1, 2, 3])
    try:
        if row["form"] == "assign":
            a, *middle, last = subject
            ans = ["out", a, middle, last]
        elif row["form"] == "fixed":
            match subject:
                case [a, middle, last]:
                    ans = ["out", a, middle, last]
        elif row["form"] == "bound-star":
            match subject:
                case [a, *middle, last]:
                    ans = ["out", a, middle, last]
        else:
            match subject:
                case [*middle]:
                    ans = ["out", middle]
    except (RuntimeError, ValueError) as exc:
        ans = ["error", type(exc).__name__, exc is fail]
    return [trace, ans]


if __name__ == "__main__":
    import json
    print(json.dumps([[row, observe(row)] for row in cases()], separators=(",", ":")))
