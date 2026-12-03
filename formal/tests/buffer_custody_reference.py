"""Observe concrete ownership, independently of buffer format/stride arithmetic."""
import array
from itertools import product
from io import BytesIO


def cases():
    for owner, relation, first in product(
        ("bytearray", "array", "bytesio"),
        ("alias", "slice", "cast", "clone", "export", "export-of-child"),
        ("root", "child", "grandchild"),
    ):
        if first != "grandchild" or relation == "export-of-child":
            yield dict(owner=owner, relation=relation, first=first)
    for owner, first in product(
        ("bytearray", "array", "bytesio"),
        ("root", "child", "grandchild", "root-export", "cast-export"),
    ):
        yield dict(owner=owner, relation="cast-export-chain", first=first)


def observe(row):
    def call(f):
        try:
            return ["ok", f()]
        except (ValueError, BufferError) as e:
            return ["error", type(e).__name__]

    owner_kind = row["owner"]
    if owner_kind == "bytearray":
        owner = bytearray(b"abc")
        root = memoryview(owner)
        grow = lambda: owner.append(100)
        contents = lambda: list(owner)
    elif owner_kind == "array":
        owner = array.array("B", b"abc")
        root = memoryview(owner)
        grow = lambda: owner.append(100)
        contents = lambda: owner.tolist()
    else:
        owner = BytesIO(b"abc")
        root = owner.getbuffer()
        owner.seek(3)
        grow = lambda: owner.write(b"d")
        contents = lambda: list(owner.getvalue())
    relation = row["relation"]
    views = {"root": root}
    if relation == "alias":
        views["child"] = root
    elif relation in ("slice", "export-of-child", "cast-export-chain"):
        views["child"] = root[1:]
    elif relation == "cast":
        views["child"] = root.cast("B")
    elif relation == "clone":
        views["child"] = memoryview(root)
    else:
        views["child"] = root.__buffer__(0)
    if relation == "export-of-child":
        views["grandchild"] = views["child"].__buffer__(0)
    if relation == "cast-export-chain":
        cast = views["child"].cast("b")
        views["grandchild"] = cast
        views["root-export"] = root.__buffer__(0)
        views["cast-export"] = cast.__buffer__(0)
    events = []
    first = row["first"]
    order = [first] + [name for name in views if name != first] + list(reversed(views))
    for name in order:
        events.append([name, call(views[name].release),
                       [call(view.tolist) for view in views.values()], call(grow)])
    return [events, contents()]


if __name__ == "__main__":
    import json
    print(json.dumps([[r, observe(r)] for r in cases()], separators=(",", ":")))
