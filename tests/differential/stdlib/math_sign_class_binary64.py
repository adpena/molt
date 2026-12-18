"""Binary64 sign and predicate cases observed through public math functions."""

import math
import random
import struct

SIGN = 1 << 63
INF = 0x7FF0000000000000
special = tuple(
    sign | magnitude
    for sign in (0, SIGN)
    for magnitude in (
        0, 1, (1 << 52) - 1, 1 << 52, (1 << 52) + 1,
        0x3FEFFFFFFFFFFFFF, 0x3FF0000000000000, INF - 1, INF,
        INF | (1 << 51), INF | (1 << 51) | 17, (1 << 63) - 1,
    )
)

def as_float(word):
    return struct.unpack(">d", struct.pack(">Q", word))[0]

def as_word(value):
    return struct.unpack(">Q", struct.pack(">d", value))[0]

def quiet(word):
    if word & (SIGN - 1) > INF:
        return word | (1 << 51)
    return word

def observations(full):
    rng = random.Random(3961)
    pairs = [(value, donor) for value in special for donor in special] if full else list(zip(special, reversed(special)))
    if full:
        pairs.extend((quiet((i << 52) | low | sign), special[(i + j) % len(special)])
                     for i in range(2048)
                     for j, (low, sign) in enumerate(((0, 0), (1, SIGN), ((1 << 52) - 1, 0))))
        pairs.extend((quiet(rng.getrandbits(64)), quiet(rng.getrandbits(64))) for _ in range(4096))
    for v, d in pairs:
        value, donor = as_float(v), as_float(d)
        yield {"value": v, "donor": d}, [
            as_word(math.fabs(value)), as_word(math.copysign(value, donor)),
            math.isfinite(value), math.isinf(value), math.isnan(value),
        ]


if __name__ == "__main__":
    for _, observed in observations(False):
        print(*observed)
