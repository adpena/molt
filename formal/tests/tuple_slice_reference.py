"""Reference for exact immutable slice reuse after evaluating index callbacks."""
from itertools import product


def cases():
    bounds = (None, -100, -1, 0, 1, 3, 100)
    for (exact, size, start, stop, step, wrapped) in product(
        (False, True), (0, 1, 3), bounds, bounds, (None, -2, -1, 0, 1, 2), (False, True),
    ):
        yield dict(exact=exact, size=size, start=start, stop=stop, step=step, wrapped=wrapped,
                   fault="none")
    for exact, size, step, fault in product(
        (False, True), (0, 1, 3), (-1, 0, 1), ("start", "stop", "step"),
    ):
        yield dict(exact=exact, size=size, start=0, stop=3, step=step, wrapped=True, fault=fault)


def observe(row):
    events = []
    original = LookupError("index failure")

    class Index:
        def __init__(self, name, value):
            self.name = name
            self.value = value

        def __index__(self):
            events.append(self.name)
            if self.name == row["fault"]:
                raise original
            return self.value

    class Child(tuple):
        def __iter__(self):
            events.append("iter")
            return iter(())

        def __len__(self):
            events.append("len")
            return 0

    def arg(name):
        v = row[name]
        return Index(name, v) if v is not None and row["wrapped"] else v

    storage = tuple(object() for _ in range(row["size"]))
    source = storage if row["exact"] else Child(storage)
    try:
        result = source[arg("start"):arg("stop"):arg("step")]
        status = [type(result).__name__, result is source, [storage.index(x) for x in result]]
    except LookupError as error:
        status = ["error", "same" if error is original else "replaced"]
    except ValueError:
        status = ["error", "ValueError"]
    return [events, status]
