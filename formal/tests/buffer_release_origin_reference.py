"""Observe PEP 688's directly called release without changing exporter ownership."""
import array
from itertools import product


def cases():
    return (dict(owner=owner, supplied=supplied)
            for owner, supplied in product(
                ("bytearray", "array", "view"),
                ("origin", "constructor", "foreign", "foreign-constructor", "slice",
                 "clone", "not-view", "already-released", "wrong-owner")))


def make(kind):
    if kind == "bytearray":
        return bytearray(b"abc")
    if kind == "array":
        return array.array("B", b"abc")
    return memoryview(bytearray(b"abc"))


def observe(row):
    def call(fn):
        try:
            return ["ok", fn()]
        except (TypeError, ValueError, BufferError) as exc:
            return ["error", type(exc).__name__]
    owner = make(row["owner"])
    other = make(row["owner"])
    direct = owner.__buffer__(0)
    mode = row["supplied"]
    release_owner = other if mode == "wrong-owner" else owner
    if mode == "foreign":
        supplied = other.__buffer__(0)
    elif mode == "constructor":
        supplied = memoryview(owner)
    elif mode == "foreign-constructor":
        # The payload is identical. Only exporter identity differs.
        supplied = memoryview(b"abc")
    elif mode == "slice":
        supplied = direct[1:]
    elif mode == "clone":
        supplied = memoryview(direct)
    elif mode == "not-view":
        supplied = b"x"
    else:
        supplied = direct
    if mode == "already-released":
        direct.release()
    results = [call(lambda: release_owner.__release_buffer__(supplied)),
               call(direct.tolist), call(lambda: list(supplied)),
               call(lambda: release_owner.__release_buffer__(supplied))]
    if isinstance(supplied, memoryview):
        supplied.release()
    direct.release()
    if isinstance(owner, memoryview):
        owner.release()
        other.release()
    return results


if __name__ == "__main__":
    import json
    print(json.dumps([[r, observe(r)] for r in cases()], separators=(",", ":")))
