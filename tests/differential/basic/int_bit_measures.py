"""Exact integer bit length and population count share an absolute magnitude."""
import json

BOUNDARIES = (1, 7, 8, 29, 30, 31, 32, 47, 48, 59, 60, 61, 63, 64, 65, 127, 128, 191, 254, 255)
magnitudes = {0}
for width in BOUNDARIES:
    for offset in (-1, 0, 1):
        magnitudes.add((1 << width) + offset)
for magnitude in sorted(magnitudes | {-value for value in magnitudes}):
    print(json.dumps([
        {"value": magnitude},
        [int.bit_length(magnitude), int.bit_count(magnitude)],
    ]))
