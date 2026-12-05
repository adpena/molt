"""An ordinary CPython witness for exact float versus int comparisons."""
import json
import struct

P53 = 2**53
P63 = 2**63
P1023 = 2**1023
LOW_BIT = 1
NEG = 1 << 63
INF = 0x7ff0000000000000
MAX = INF - 1
HALF = 0x3fe0000000000000
MIN_NORMAL = 0x0010000000000000
TIERS = [
    (0, [-1, 0, 1]), (NEG, [-1, 0, 1]),
    (LOW_BIT, [0, 1]), (NEG | LOW_BIT, [-1, 0]),
    (MIN_NORMAL, [0, 1]), (HALF, [0, 1]), (NEG | HALF, [-1, 0]),
    (0x433fffffffffffff, [P53 - 2, P53 - 1, P53]),
    (0x4340000000000000, [P53 - 1, P53, P53 + 1]),
    (0x4340000000000001, [P53 + 1, P53 + 2, P53 + 3]),
    (0xc340000000000000, [-P53 - 1, -P53, -P53 + 1]),
    (0x43e0000000000000, [P63 - 1, P63, P63 + 1]),
    (0xc3e0000000000000, [-P63 - 1, -P63, -P63 + 1]),
    (0x7fe0000000000000, [P1023 - 1, P1023, P1023 + 1]),
    (MAX, [2**1024 - 2**971 - 1, 2**1024 - 2**971, 2**1024 - 2**971 + 1, 2**1024]),
    (NEG | MAX, [-2**1024, -2**1024 + 2**971]),
    (INF, [0, 2**4096]), (NEG | INF, [-2**4096, 0]),
    (INF | (1 << 51), [0, -2**4096, 2**4096]),
    (NEG | INF | (1 << 51) | 1, [0, 1]),
]
def comparisons(lhs, rhs):
    return [lhs == rhs, lhs != rhs, lhs < rhs, lhs <= rhs, lhs > rhs, lhs >= rhs]

def rows():
    for bits, integers in TIERS:
        f = struct.unpack(">d", bits.to_bytes(8, "big"))[0]
        for i in integers:
            yield {"bits": bits, "integer": i}, [comparisons(f, i), comparisons(i, f)]

for request, expected in rows():
    print(json.dumps([request, expected], separators=(",", ":")))
