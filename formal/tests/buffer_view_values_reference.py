"""Compare typed memoryview values without conflating storage bytes with elements."""
from array import array
from itertools import product


def descriptor(fmt, values, *, shape=(), bounds=(None, None, None)):
    return dict(format=fmt, items=list(values), shape=list(shape),
                slice=dict(zip(("start", "stop", "step"), bounds)))


def cases():
    layouts = [
        descriptor("B", [255, 97, 98]),
        descriptor("b", [-1, 97, 98]),
        descriptor("c", [255, 97, 98]),
        descriptor("H", [255, 97, 98]),
        descriptor("H", [300, 700]),
        descriptor("B", [98, 97, 255], bounds=(None, None, -1)),
        descriptor("B", [98, 91, 97, 92, 255], bounds=(None, None, -2)),
        descriptor("q", [2**60 + 1, -(2**60 + 1)]),
        descriptor("q", [2**60, -(2**60 + 1)]),
        descriptor("Q", [2**64 - 1]),
        descriptor("B", [97, 98, 99, 100], shape=(2, 2)),
        descriptor("B", [97, 98, 99, 100], shape=(1, 4)),
        descriptor("B", [97, 98, 99, 100]),
        descriptor("B", [97, 98], bounds=(1, 1, 1)),
        descriptor("c", []),
        descriptor("B", [97, 98, 99], bounds=(-8, 20, 2)),
    ]
    for left, right in product(layouts, repeat=2):
        yield dict(kind="compare", view=left, other=right)
    needles = [dict(kind="integer", value=n) for n in
               (-1, 97, 98, 255, 300, 700, 2**60, 2**60 + 1, 2**64 - 1, 2**64)]
    needles += [dict(kind="character", value=n) for n in (97, 98, 255)]
    for view, needle in product((v for v in layouts if not v["shape"]), needles):
        yield dict(kind="contains", view=view, needle=needle)


def observe(row):
    def view(description):
        fmt, items = description["format"], description["items"]
        if fmt == "c":
            root = memoryview(bytes(items)).cast("c")
        else:
            root = memoryview(array(fmt, items))
        if description["shape"]:
            # CPython requires casting via bytes for non-byte source layouts;
            # the bounded model admits only the B format here.
            return root.cast("B", description["shape"])
        bounds = description["slice"]
        return root[slice(bounds["start"], bounds["stop"], bounds["step"])]

    left = view(row["view"])
    if row["kind"] == "compare":
        right = view(row["other"])
        return [left == right, left != right]
    needle = row["needle"]
    value = needle["value"]
    if needle["kind"] == "character":
        value = bytes([value])
    return value in left
