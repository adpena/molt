"""Exact binary64 decomposition at binary exponent and significand boundaries."""
import json
import math
import struct

HIDDEN = 1 << 52
FRACTION_MASK = HIDDEN - 1
magnitudes = {0, 1, FRACTION_MASK, (2047 << 52), (2047 << 52) | (1 << 51), (2047 << 52) | FRACTION_MASK}
for width in range(52):
    for neighbor in (-1, 0, 1):
        value = (1 << width) + neighbor
        if 0 < value < HIDDEN:
            magnitudes.add(value)
for exponent in range(1, 2047):
    fraction = (exponent * 0x123456789ABCD) & FRACTION_MASK
    magnitudes.add((exponent << 52) | fraction)
for exponent in (1, 2, 1021, 1022, 1023, 1024, 2045, 2046):
    magnitudes.update((exponent << 52) | f for f in (0, 1, FRACTION_MASK))

for sign in (0, 1 << 63):
    for magnitude in sorted(magnitudes):
        bits = sign | magnitude
        value = struct.unpack(">d", struct.pack(">Q", bits))[0]
        mantissa, exponent = math.frexp(value)
        mantissa_bits = struct.unpack(">Q", struct.pack(">d", mantissa))[0]
        print(json.dumps([{"bits": bits}, [mantissa_bits, exponent]]))
