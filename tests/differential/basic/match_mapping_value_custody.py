from collections.abc import Mapping


def observe(case):
    trace = []
    mode, arity = case["custody"], case["arity"]
    last_key = "c" if arity == 3 else "d"
    marker = RuntimeError("getter failed")

    class Item:
        def __init__(self, key):
            self.key = key

        def __eq__(self, other):
            trace.append("compare:" + self.key)
            return mode != "reject" or self.key != "b"

        def __del__(self):
            trace.append("drop:" + self.key)

    class Subject(Mapping):
        def __iter__(self):
            raise AssertionError("not a rest match")

        def __getitem__(self, key):
            raise AssertionError("must use get")

        def __len__(self):
            trace.append("length")
            return arity

        @property
        def get(self):
            trace.append("bind")
            return self.lookup

        def lookup(self, key, default):
            trace.append("get:" + key)
            if key == last_key and mode == "missing":
                return default
            if key == last_key and mode == "error":
                raise marker
            return Item(key)

    class Keys:
        a, b, c = "a", "b", "c"
        duplicate = "b" if arity == 3 else "c"

    def match_subject(subject):
        if arity == 3 and mode == "duplicate":
            match subject:
                case {Keys.a: 1, Keys.b: 1, Keys.duplicate: 1}:
                    return "matched"
        elif arity == 4 and mode == "duplicate":
            match subject:
                case {Keys.a: 1, Keys.b: 1, Keys.c: 1, Keys.duplicate: 1}:
                    return "matched"
        elif arity == 3:
            match subject:
                case {"a": 1, "b": 1, "c": 1}:
                    return "matched"
        else:
            match subject:
                case {"a": 1, "b": 1, "c": 1, "d": 1}:
                    return "matched"
        return "miss"

    try:
        outcome = match_subject(Subject())
    except (RuntimeError, ValueError) as exc:
        outcome = [type(exc).__name__, exc is marker]
    return [trace, outcome]


def cases():
    return [
        {"custody": mode, "arity": arity}
        for arity in (3, 4)
        for mode in ("missing", "error", "duplicate", "reject", "normal")
    ]


if __name__ == "__main__":
    for row in cases():
        print(row, observe(row))
