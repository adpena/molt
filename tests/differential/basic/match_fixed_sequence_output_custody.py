"""CPython observations for fixed sequence unpack and observer ordering."""

EVENTS = []


class Subject(list):
    def __init__(self, mode):
        list.__init__(self, [91, 92])
        self.mode = mode

    def __len__(self):
        EVENTS.append("len")
        return 1 if self.mode == "length-mismatch" else 2

    def __getitem__(self, i):
        EVENTS.append(("index", i))
        return list.__getitem__(self, i)

    def __iter__(self):
        EVENTS.append("iter")
        return Cursor(self.mode)


class Cursor:
    def __init__(self, mode):
        self.mode = mode
        self.i = 0

    def __iter__(self):
        return self

    def __next__(self):
        i = self.i
        self.i += 1
        EVENTS.append(("next", i))
        if self.mode == "raise" and i == 1:
            raise RuntimeError("iterator witness")
        limit = 1 if self.mode == "short" else 3 if self.mode == "long" else 2
        if i == limit:
            raise StopIteration
        return Value(i)


class Value:
    def __init__(self, i):
        self.i = i

    def __eq__(self, other):
        EVENTS.append(("eq", self.i, other))
        return True

    def __del__(self):
        EVENTS.append(("drop", self.i))


def left(subject):
    match subject:
        case [42, _]:
            EVENTS.append("body")
            return True
    return False


def right(subject):
    match subject:
        case [_, 42]:
            EVENTS.append("body")
            return True
    return False


def cases():
    for position in (0, 1):
        for mode in ("success", "length-mismatch", "short", "long", "raise"):
            yield {"pattern": "fixed-custody", "position": position, "behavior": mode}


def observe(row):
    EVENTS.clear()
    try:
        result = (left if row["position"] == 0 else right)(Subject(row["behavior"]))
    except Exception as exc:
        result = [type(exc).__name__, str(exc)]
    return [result, list(EVENTS)]


if __name__ == "__main__":
    for case in cases():
        print(case, observe(case))
