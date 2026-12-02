"""Run real CPython sum and classify its binary64 observations."""
from itertools import product
import math
import struct
import sys


def encode(v):
    return str(int.from_bytes(struct.pack(">d", v), "big"))


def decode(raw):
    return struct.unpack(">d", int(raw).to_bytes(8, "big"))[0]


def real(x):
    return {"kind": "float", "re": encode(x)}


def pair(x, y):
    return {"kind": "complex", "re": encode(x), "im": encode(y)}


def integer(x):
    return {"kind": "int", "value": x}


def rows():
    a, b = 1e16, float.fromhex("0x1.fffffffffffffp+1023")
    inf, nan = float("inf"), float("nan")
    scalars = (0.0, -0.0, 1.0, -1.0, a, -a, b, -b, inf, -inf, nan, 5e-324)
    starts = [real(x) for x in scalars] + [
        pair(x, y) for x, y in ((0.0, -0.0), (a, -a), (inf, 1.0), (1.0, nan), (b, b))
    ]
    tails = [
        [], [integer(0)], [real(-0.0)], [real(0.0)], [real(5e-324)],
        [integer(1), real(-a)], [real(1), real(-a)], [integer(-1), real(a)],
        [real(a), real(1), real(-a)], [real(b), real(b)], [real(inf)],
        [real(-inf)], [real(nan)], [real(b), real(b), real(-inf)],
        [pair(0, -0.0), integer(1)], [pair(0, 0.0), integer(1)],
        [pair(a, a), pair(1, 1), pair(-a, -a)], [pair(b, -b), pair(b, b)],
        [pair(nan, -0.0), real(0.0)], [pair(0, inf), pair(1, -inf)],
        [real(a), integer(1), pair(-a, -0.0), real(1)],
        [integer(2**31 - 1), integer(-(2**31))],
    ]
    return [
        dict(minor=sys.version_info.minor, start=start, items=items)
        for start, items in product(starts, tails)
    ]


def value(row):
    if row["kind"] == "int":
        return row["value"]
    re = decode(row["re"])
    return re if row["kind"] == "float" else complex(re, decode(row["im"]))


def observe(*, minor, start, items):
    assert minor == sys.version_info.minor
    result = sum(map(value, items), value(start))
    project = lambda x: "nan" if math.isnan(x) else encode(x)
    if type(result) is float:
        return {"kind": "float", "re": project(result)}
    assert type(result) is complex
    return {"kind": "complex", "re": project(result.real), "im": project(result.imag)}
