"""Nested assignment publishes prior targets without rolling them back."""
from itertools import product


def observe(starred, phase):
    events = []
    saved = {}
    original = LookupError(phase)
    nested = [21, 22, 23] if starred else [21, 22]

    class Box:
        def __setattr__(self, key, value):
            events.append(["store", key, value])
            if phase == key:
                raise original
            saved[key] = value
            if phase == "grow" and key == "head":
                nested.insert(0, 20)

    def inner_values():
        events.append("inner-start")
        n = 1 if phase == "inner-short" else len(nested)
        for i in range(n):
            if phase == "inner-raise" and i == 1:
                events.append("inner-error")
                raise original
            v = nested[i]
            events.append(["inner", v])
            yield v
        events.append("inner-end")

    def outer_values():
        events.append("outer-start")
        yield 10
        events.append("outer-inner")
        yield inner_values()
        if phase == "outer-short":
            events.append("outer-end")
            return
        events.append("outer-tail")
        yield 40
        if phase == "outer-long":
            events.append("outer-extra")
            yield 50
        events.append("outer-end")

    box = Box()
    try:
        if starred:
            box.head, (box.left, *box.rest, box.right), box.tail = outer_values()
        else:
            box.head, (box.left, box.right), box.tail = outer_values()
        outcome = ["returned"]
    except LookupError as error:
        outcome = ["raised", error is original]
    except ValueError as error:
        outcome = ["arity", "too many" in str(error)]
    return [events, [[k, v] for k, v in saved.items()], outcome]


def cases():
    return ((starred, p) for starred, p in product(
        (False, True),
        ("none", "outer-short", "outer-long", "inner-short",
         "inner-raise", "head", "left", "rest", "right", "tail", "grow"))
            if starred or p != "rest")


if __name__ == "__main__":
    import json
    print(json.dumps([[row, observe(*row)] for row in cases()], separators=(",", ":")))
