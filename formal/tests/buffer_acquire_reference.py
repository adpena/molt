"""Observe PEP 688 acquisition admission, true special lookup, and error transfer."""
from itertools import product


def cases():
    return (dict(kind=kind, return_kind=ret)
            for kind, ret in product(
                ("ordinary", "descriptor", "descriptor-raises", "instance", "noncallable"),
                ("view", "released-view", "bytes", "raises")))


def observe(row):
    events = []
    original = OSError("acquire failure")
    kind, ret = row["kind"], row["return_kind"]

    def acquire(self, flags):
        events.append(["acquire", flags])
        if ret == "raises":
            raise original
        if ret == "bytes":
            return b"not-a-view"
        view = memoryview(bytearray(b"abc"))
        if ret == "released-view":
            view.release()
        return view

    class Descriptor:
        def __get__(self, instance, owner):
            events.append(["bind", instance is not None])
            if kind == "descriptor-raises":
                raise original
            return acquire.__get__(instance, owner)

    class Owner:
        def __getattribute__(self, key):
            if key == "__buffer__":
                events.append(["unexpected ordinary lookup"])
            return super().__getattribute__(key)

        def __release_buffer__(self, view):
            events.append(["release", view.tolist()])

    if kind == "ordinary":
        Owner.__buffer__ = acquire
    elif kind.startswith("descriptor"):
        Owner.__buffer__ = Descriptor()
    elif kind == "noncallable":
        Owner.__buffer__ = 7
    owner = Owner()
    if kind == "instance":
        owner.__buffer__ = lambda flags: events.append(["unexpected instance dispatch"])
    try:
        view = memoryview(owner)
    except (OSError, TypeError, ValueError) as caught:
        result = ["error", type(caught).__name__, caught is original]
    else:
        result = ["ok", view.tolist()]
        view.release()
    return [events, result]


if __name__ == "__main__":
    import json
    print(json.dumps([[r, observe(r)] for r in cases()], separators=(",", ":")))
