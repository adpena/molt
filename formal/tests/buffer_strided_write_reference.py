"""Observe overlap-safe writes through composed exact one-dimensional views."""
from itertools import product

BOUNDS = {
    "all": slice(None),
    "prefix": slice(0, -1),
    "suffix": slice(1, None),
    "reverse": slice(None, None, -1),
    "evens": slice(None, None, 2),
    "odds": slice(1, None, 2),
    "empty": slice(3, 2),
    "reverse-evens": slice(4, None, -2),
}


def wire(slice_obj):
    return dict(start=slice_obj.start, stop=slice_obj.stop, step=slice_obj.step)


def cases():
    bounds = [*BOUNDS.values(), slice(-90, 90, 3), slice(90, -90, -3), slice(-1, -1, -1)]
    return (dict(size=size, base=wire(base), destination=wire(dst), source=wire(src), alias=alias)
            for size, base, dst, src, alias in product(
                (0, 1, 2, 6, 9), (BOUNDS["all"], BOUNDS["reverse"]),
                bounds, bounds, (True, False)))


def observe(row):
    size = row["size"]
    def operator(name):
        return slice(*(row[name][key] for key in ("start", "stop", "step")))
    owner = bytearray(range(size))
    external = bytearray(range(32, 32 + size))
    root = memoryview(owner)[operator("base")]
    target = root[operator("destination")]
    source_root = root if row["alias"] else memoryview(external)
    source = source_root[operator("source")]
    before = [target.tolist(), source.tolist()]
    try:
        target[:] = source
    except (ValueError, TypeError) as caught:
        result = ["error", type(caught).__name__]
    else:
        result = ["ok"]
    return [before, result, list(owner), target.tolist(), source.tolist()]


if __name__ == "__main__":
    import json
    print(json.dumps([[r, observe(r)] for r in cases()], separators=(",", ":")))
