"""Retain the wrapper, not a terminal result from an earlier operation."""
import json


def advance(wrapper):
    try:
        return ["yield", next(wrapper)]
    except StopIteration as exc:
        return ["return", exc.value]
    except Exception as exc:
        return ["raise", type(exc).__name__, str(exc)]


class Native:
    async def __anext__(self):
        return "ready"


class Fresh:
    def __init__(self):
        self.events = []

    def __anext__(self):
        return self

    def __await__(self):
        cursor = len(self.events)
        self.events.append(["admit", cursor])

        def drive():
            self.events.append(["advance", cursor])
            if False:
                yield
            return cursor
        return drive()


class Failing:
    def __init__(self):
        self.events = []
        self.sentinel = StopAsyncIteration("admission")

    def __anext__(self):
        return self

    def __await__(self):
        self.events.append("admit")
        raise self.sentinel


def main():
    native = anext(Native(), "unused")
    print(json.dumps(["native", [type(native).__name__, iter(native) is native,
                                 native.__await__() is native], [advance(native), advance(native)]]))
    fresh = Fresh()
    wrapper = anext(fresh, "unused")
    print(json.dumps(["fresh", [advance(wrapper), advance(wrapper)], fresh.events]))
    failing = Failing()
    wrapper = anext(failing, "unused")
    errors = []
    for _ in range(2):
        try:
            next(wrapper)
        except Exception as exc:
            errors.append([type(exc).__name__, str(exc), exc is failing.sentinel])
        else:
            raise AssertionError("admission did not fail")
    print(json.dumps(["failing", errors, failing.events]))


if __name__ == "__main__":
    main()
