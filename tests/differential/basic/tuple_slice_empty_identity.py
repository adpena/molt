"""Purpose: preserve exact and inherited tuple slice identity and index order."""
events = []
marker = LookupError("tuple slice index")
empty = tuple()


class Index:
    def __init__(self, name, value, fault):
        self.name = name
        self.value = value
        self.fault = fault

    def __index__(self):
        events.append(self.name)
        if self.name == self.fault:
            raise marker
        return self.value


class Child(tuple):
    def __len__(self):
        events.append("len")
        return 0

    def __iter__(self):
        events.append("iter")
        return iter(())


def exercise(label, exact, size, start, stop, step, wrapped, fault):
    del events[:]
    storage = tuple(object() for _ in range(size))
    receiver = storage if exact else Child(storage)

    def wrap(name, value):
        return Index(name, value, fault) if wrapped and value is not None else value

    try:
        out = receiver[wrap("start", start):wrap("stop", stop):wrap("step", step)]
    except LookupError as error:
        state = ["error", "same" if error is marker else "replaced"]
    except ValueError as error:
        if type(error) is not ValueError:
            raise
        state = ["error", "ValueError"]
    else:
        if not out and out is not empty:
            raise AssertionError("empty tuple result is not canonical")
        state = [type(out).__name__, out is receiver, [storage.index(x) for x in out]]
    print("tuple-slice", label, [events, state])


exercise("empty-reverse", True, 0, None, None, -1, True, "none")
exercise("empty-stride", True, 0, -100, 100, 2, True, "none")
exercise("subclass-empty", False, 0, 0, 3, -1, True, "none")
exercise("exact-nonempty", True, 3, -100, 100, 1, True, "none")
exercise("subclass-full", False, 3, -100, 100, 1, True, "none")
exercise("nonempty-to-empty", True, 3, 0, 0, 1, True, "none")
exercise("empty-zero-step", True, 0, 0, 3, 0, True, "none")
exercise("empty-index-error", True, 0, 0, 3, -1, True, "start")
