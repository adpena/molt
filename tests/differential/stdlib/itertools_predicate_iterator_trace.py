import itertools
import json
import weakref
from itertools import product


class Mark(Exception):
    pass


def observe(operation, schedule, predicates):
    events = []
    marker = Mark()
    end_payload = object()

    class Value:
        def __init__(self, name):
            self.name = name

    class Source:
        def __init__(self):
            self.position = 0

        def __iter__(self):
            return self

        def __next__(self):
            n = self.position
            self.position += 1
            events.append(("pull", n))
            kind = schedule[n] if n < len(schedule) else "end"
            if kind == "end":
                raise StopIteration(end_payload)
            if kind == "error":
                raise marker
            return Value(n)

    class Truth:
        def __init__(self, kind):
            self.kind = kind

        def __bool__(self):
            events.append(("truth", self.kind))
            if self.kind == "truth_error":
                raise marker
            return self.kind == "keep"

    class Predicate:
        def __call__(self, value):
            events.append(("predicate", value.name))
            kind = predicates[value.name] if value.name < len(predicates) else "stop"
            if kind == "call_error":
                raise marker
            return Truth(kind)

    source, pred = Source(), Predicate()
    get_source, get_pred = weakref.ref(source), weakref.ref(pred)
    adapter = getattr(itertools, operation)(pred, source)
    del source, pred

    traces = []
    for _ in range(5):
        events.clear()
        try:
            result = ["value", next(adapter).name]
        except StopIteration as exc:
            result = ["end", exc.value is end_payload]
        except Mark as exc:
            result = ["error", exc is marker]
        traces.append([result, list(events), get_source() is not None, get_pred() is not None])
    return traces


def cases():
    return product(
        ("takewhile", "dropwhile"),
        product(("value", "end", "error"), repeat=3),
        product(("keep", "stop", "call_error", "truth_error"), repeat=3),
    )


if __name__ == "__main__":
    rows = [[op, schedule, predicates, observe(op, schedule, predicates)]
            for op, schedule, predicates in cases()]
    print(json.dumps(rows, separators=(",", ":")))
