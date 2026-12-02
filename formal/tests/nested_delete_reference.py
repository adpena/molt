"""Delete target ordering, surviving partial effects and exception identity."""
from itertools import product


def cases():
    return product(("scalar", "slice"), ("none", "recv-head", "head-before", "head-after",
        "recv-item", "key", "item-before", "item-after", "recv-tail", "tail-before",
        "tail-after", "recv-final", "final-before", "final-after"))


def observe(access, failure):
    events = []
    live = ["head", "item", "tail", "final"]
    exception = LookupError(failure)

    def perform(kind, name, arg):
        events.append([kind, name, arg])
        if failure == name + "-before":
            raise exception
        live.remove(name)
        if failure == name + "-after":
            raise exception

    class Box:
        def __delattr__(self, name):
            perform("attr", name, None)

        def __delitem__(self, key):
            value = [key.start, key.stop, key.step] if isinstance(key, slice) else key
            perform("subscript", "item", value)

    box = Box()

    def receiver(name):
        events.append(["receiver", name])
        if failure == "recv-" + name:
            raise exception
        return box

    def key():
        events.append(["key", access])
        if failure == "key":
            raise exception
        return 7

    try:
        if access == "scalar":
            del receiver("head").head, (receiver("item")[key()], [receiver("tail").tail]), receiver("final").final
        else:
            del receiver("head").head, (receiver("item")[:key()], [receiver("tail").tail]), receiver("final").final
        result = ["return"]
    except LookupError as caught:
        result = ["error", caught is exception]
    return [events, live, result]


if __name__ == "__main__":
    import json
    print(json.dumps([[row, observe(*row)] for row in cases()], separators=(",", ":")))
