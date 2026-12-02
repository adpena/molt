from itertools import product

def run(reverse, mode, scores):
    a = [list(pair) for pair in zip("ABCD", scores)]
    events = []
    error = LookupError("key failure")

    class Key:
        def __init__(self, label, score):
            self.label, self.score = label, score

        def __lt__(self, other):
            return self.score < other.score

        def __del__(self):
            events.append(("drop", self.label, tuple(a)))
            if mode == "drop-mutation" and self.label == "A":
                a.append("temporary")

    def key(item):
        label, score = item
        events.append(("key", label, tuple(a)))
        if label == "B":
            if mode in ("append-pop", "mutate-fail"):
                a.append("temporary")
                a.pop()
            if mode == "mutate-fail":
                raise error
            if mode == "empty-clear":
                a.clear()
        return Key(label, score)

    try:
        a.sort(key=key, reverse=reverse)
        result = "ok"
    except LookupError as exc:
        result = "same" if exc is error else "replaced"
    except ValueError:
        result = "mutated"
    return [[list(event[:2]) + [list(event[2])] for event in events],
            result, [row[0] for row in a]]


def cases():
    for reverse, mode, scores in product(
        (False, True), ("plain","append-pop","mutate-fail","drop-mutation","empty-clear"),
        ([2,1,2,1], [1,1,1,1], [4,3,2,1], [1,2,1,2]),
    ):
        yield dict(reverse=reverse, mode=mode, scores=scores)


def observe(row):
    return run(**row)
