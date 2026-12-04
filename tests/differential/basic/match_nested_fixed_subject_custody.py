"""Observe the lifetime of a nested pattern's sequence subject."""

EVENTS = []


class Value:
    def __init__(self, position, behavior):
        self.position = position
        self.behavior = behavior

    def __eq__(self, other):
        EVENTS.append(("eq", self.position, other))
        if self.behavior == "error":
            raise LookupError("nested comparison")
        return self.behavior == "accept"

    def __del__(self):
        EVENTS.append(("drop", self.position))


class Inner(list):
    def __len__(self):
        EVENTS.append("inner-len")
        return 1 if self.behavior == "length-mismatch" else 2

    def __iter__(self):
        EVENTS.append("inner-iter")
        return iter([Value(10, self.behavior), Value(11, "reject")])

    def __del__(self):
        EVENTS.append("inner-drop")


class Outer(list):
    def __len__(self):
        EVENTS.append("outer-len")
        return 2

    def __iter__(self):
        EVENTS.append("outer-iter")
        inner = Inner()
        inner.behavior = self.behavior
        return iter([inner, Value(20, "reject")])


def match_nested(subject):
    match subject:
        case [[42, _], _]:
            EVENTS.append("body")
            return True
    return False


def cases():
    for behavior in ("accept", "reject", "error", "length-mismatch"):
        yield {"pattern": "nested-fixed-subject-custody", "behavior": behavior}


def observe(row):
    subject = Outer()
    subject.behavior = row["behavior"]
    EVENTS.clear()
    try:
        result = match_nested(subject)
    except LookupError as error:
        result = [type(error).__name__, str(error)]
    return [result, list(EVENTS)]


if __name__ == "__main__":
    for case in cases():
        print(case, observe(case))
