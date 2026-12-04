"""Observe unvisited fixed-pattern values after comparison rejection or error."""
EVENTS = []


class Value:
    def __init__(self, position, behavior):
        self.position = position
        self.behavior = behavior

    def __eq__(self, other):
        EVENTS.append(("eq", self.position, other))
        if self.behavior == "error":
            raise LookupError("comparison witness")
        return self.behavior == "accept"

    def __del__(self):
        EVENTS.append(("drop", self.position))


class Subject(list):
    def __len__(self):
        EVENTS.append("len")
        return 3

    def __iter__(self):
        EVENTS.append("iter")
        return (Value(i, self.behavior) for i in range(3))


def left(subject):
    match subject:
        case [42, _, _]:
            EVENTS.append("body")
            return True
    return False


def middle(subject):
    match subject:
        case [_, 42, _]:
            EVENTS.append("body")
            return True
    return False


def cases():
    for position in (0, 1):
        for behavior in ("accept", "reject", "error"):
            yield {"pattern": "fixed-comparison-custody", "position": position, "behavior": behavior}


def observe(row):
    subject = Subject()
    subject.behavior = row["behavior"]
    EVENTS.clear()
    try:
        match = left if row["position"] == 0 else middle
        observed = match(subject)
    except LookupError as error:
        observed = [type(error).__name__, str(error)]
    return [observed, list(EVENTS)]


if __name__ == "__main__":
    for case in cases():
        print(case, observe(case))
