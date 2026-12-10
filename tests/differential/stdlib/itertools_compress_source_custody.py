import itertools
import json
from itertools import product


class SourceStop(StopIteration):
    pass


class Mark(Exception):
    pass


def observe(ds, ss, alias):
    events = []
    payloads = {role: object() for role in ("data", "selector")}
    stops = {role: SourceStop(marker) for role, marker in payloads.items()}
    markers = {role: Mark() for role in ("data", "selector", "truth")}

    class Value:
        def __init__(self, role, position, token):
            self.role, self.position, self.token = role, position, token

        def __bool__(self):
            events.append(("truth", self.role, self.position))
            if self.token == "truth_error":
                raise markers["truth"]
            return self.token != "false"

    class Source:
        def __init__(self, role, schedule):
            self.role, self.schedule, self.position = role, schedule, 0

        def __iter__(self):
            return self

        def __next__(self):
            i = self.position
            self.position += 1
            events.append(("pull", self.role, i))
            token = self.schedule[i] if i < len(self.schedule) else "end"
            if token == "end":
                raise stops[self.role]
            if token == "error":
                raise markers[self.role]
            return Value(self.role, i, token)

    data = Source("data", ds)
    selectors = data if alias else Source("selector", ss)
    wrapper = itertools.compress(data, selectors)
    steps = []
    for _ in range(5):
        events.clear()
        try:
            val = next(wrapper)
            result = ["yield", val.role, val.position]
        except StopIteration as exc:
            role = next((r for r, marker in stops.items() if exc is marker), "wrong")
            result = ["end", role, type(exc) is SourceStop, exc.value is payloads.get(role)]
        except Mark as exc:
            result = ["error", next((r for r, marker in markers.items() if exc is marker), "wrong")]
        steps.append([result, list(events)])
    return steps


def cases():
    data = list(product(("true", "end", "error"), repeat=3))
    selectors = list(product(("true", "false", "truth_error", "end", "error"), repeat=2))
    return itertools.chain(
        ((d, s, False) for d, s in product(data, selectors)),
        ((t, (), True) for t in product(("true", "false", "truth_error", "end", "error"), repeat=3)),
    )


if __name__ == "__main__":
    print(json.dumps([[*case, observe(*case)] for case in cases()], separators=(",", ":")))
