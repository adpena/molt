"""Observe the live list around iterator admission, hints, and each pull."""

import itertools


def observe(entry, hint, pulls):
    events = []
    visible = [90]
    marker = LookupError("marker")

    class Iterator:
        position = 0

        def __iter__(self):
            events.append(["unexpected-iterator-admission", visible[:]])
            return self

        def __length_hint__(self):
            events.append(["unexpected-iterator-hint", visible[:]])
            return 0

        def __next__(self):
            events.append(["next", visible[:]])
            i = self.position
            self.position += 1
            action = pulls[i] if i < len(pulls) else "stop"
            if action == "stop":
                raise StopIteration
            if action == "error":
                raise marker
            if action == "clear":
                visible.clear()
            return i

    class Source:
        def __iter__(self):
            events.append(["iter", visible[:]])
            if entry == "error":
                raise marker
            return Iterator()

        def __length_hint__(self):
            events.append(["hint", visible[:]])
            if hint == "error":
                raise marker
            if hint == "type-error":
                raise TypeError("use default hint")
            if hint == "clear":
                visible.clear()
            return 0

    try:
        result = visible.extend(Source())
    except LookupError as exc:
        outcome = "same-error" if exc is marker else "different-error"
    else:
        outcome = "none" if result is None else "different-result"
    return [events, outcome, visible]


def scenarios():
    actions = ("yield", "clear", "stop", "error")
    plans = [list(p) for k in range(4) for p in itertools.product(actions, repeat=k)]
    return [dict(entry=e, hint=h, pulls=p) for e, h, p in itertools.product(
        ("plain", "error"), ("plain", "clear", "error", "type-error"), plans
    )]


if __name__ == "__main__":
    import json
    print(json.dumps([[row, observe(**row)] for row in scenarios()], separators=(",", ":")))
