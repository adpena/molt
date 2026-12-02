"""Record PEP 688 callback identity and retirement at the Python boundary."""
from itertools import product
import sys


def cases():
    for child, release, order in product(
        ("none", "slice", "export"), ("normal", "raise"), ("root-first", "child-first")
    ):
        if child != "none" or order != "child-first":
            yield dict(child=child, release=release, order=order)


def observe(row):
    events = []
    payload = OSError("release callback failed")

    def call(fn):
        try:
            return ["ok", fn()]
        except (BufferError, ValueError) as exc:
            return ["error", type(exc).__name__]

    class Owner:
        def __init__(self):
            self.bytes = bytearray(b"abc")
            self.original = None
            self.root = None

        def __buffer__(self, flags):
            events.append(["acquire", flags])
            self.original = memoryview(self.bytes)
            return self.original

        def __release_buffer__(self, supplied):
            events.append(["release", supplied is self.original, supplied.tolist()])
            events.append(["reentry", call(self.root.release), call(self.root.tolist)])
            if row["release"] == "raise":
                raise payload

    owner = Owner()
    root = owner.root = memoryview(owner)
    child = (None if row["child"] == "none" else root[1:] if row["child"] == "slice"
             else root.__buffer__(0))
    order = [("root", root)]
    if child is not None:
        order.append(("child", child))
        if row["order"] == "child-first":
            order.reverse()
    old = sys.unraisablehook
    try:
        def report(info):
            events.append(["unraisable", info.exc_value is payload, type(info.exc_value).__name__])
        sys.unraisablehook = report
        for name, view in order + order:
            events.append(["attempt", name])
            events.append(["result", *call(view.release)])
        events.append(["after", call(root.tolist), call(owner.original.tolist)])
        # The exporter independently owns its Python view until it releases it.
        events.append(["grow-before", call(lambda: owner.bytes.append(100))])
        events.append(["exporter-release", call(owner.original.release)])
        events.append(["grow-after", call(lambda: owner.bytes.append(100))])
    finally:
        sys.unraisablehook = old
    return events


if __name__ == "__main__":
    import json
    print(json.dumps([[c, observe(c)] for c in cases()], separators=(",", ":")))
