"""Observe constructor callback priority and exact enumerate cursor custody."""
from itertools import product


def rows():
    indices = [0, -1, 2**46-1, 2**63-2, -2**63-1, 2**95]
    starts = [("omitted", 0), ("non-int", 0), ("fail", 0)] + [
        (kind, n) for kind in ("exact", "indexed") for n in indices
    ]
    sequences = (
        (),
        (("item", 10), ("item", 11), ("item", 12)),
        (("fail", 0), ("item", 10), ("stop", 41), ("item", 11)),
        (("stop", 42), ("stop", 43), ("item", 10), ("fail", 0), ("item", 11)),
    )
    return [dict(start=start, index=n, source=source,
                 pulls=[dict(kind=kind, payload=p) for kind,p in pulls])
            for (start,n), source, pulls in product(
                starts, ("iterator", "non-iterator", "fail"), sequences)]


def observe(start, index, source, pulls):
    trace = []

    class Index:
        def __index__(self):
            trace.append("index")
            if start == "non-int":
                return "wrong"
            if start == "fail":
                raise ValueError("start")
            return index

    class Cursor:
        def __iter__(self):
            return self

        def __next__(self):
            trace.append("next")
            row = next(schedule)
            if row["kind"] == "item":
                return row["payload"]
            if row["kind"] == "stop":
                raise StopIteration(row["payload"])
            raise RuntimeError("source next")

    class Source:
        def __iter__(self):
            trace.append("iter")
            if source == "fail":
                raise LookupError("source iter")
            if source == "non-iterator":
                return []
            return Cursor()

    schedule = iter(pulls)
    try:
        it = enumerate(Source()) if start == "omitted" else enumerate(
            Source(), index if start == "exact" else Index())
    except (ValueError, TypeError, LookupError) as exc:
        return dict(trace=trace, construct=type(exc).__name__)

    assert iter(it) is it
    steps, held = [], []
    for _ in pulls:
        try:
            pair = next(it)
        except StopIteration as exc:
            steps.append(dict(stop=exc.value))
        except RuntimeError as exc:
            steps.append(dict(raise_=type(exc).__name__))
            steps[-1]["raise"] = steps[-1].pop("raise_")
        else:
            assert type(pair) is tuple and type(pair[0]) is int
            assert all(pair is not older for older, _ in held)
            frozen = list(pair)
            held.append((pair, frozen))
            steps.append(dict(item=frozen))
    assert all(list(pair) == old for pair, old in held)
    return dict(trace=trace, construct="enumerate", steps=steps)
