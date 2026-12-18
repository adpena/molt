"""Observe signed special results and distinguish the delegated finite path."""
import cmath
import math
import random
import struct
from itertools import product


def floating(word):
    return struct.unpack(">d", word.to_bytes(8, "big"))[0]


def binary(value):
    return int.from_bytes(struct.pack(">d", value), "big")


def cases():
    atomic = [0, 1 << 63, 1, (1 << 63) + 1,
              0x3ff0000000000000, 0xbff0000000000000,
              0x7fefffffffffffff, 0xffefffffffffffff,
              0x7ff0000000000000, 0xfff0000000000000,
              0x7ff8000000000000, 0xfff8000000000000,
              0x7ff8000000000001, 0xfff8000000000001]
    yield from product(atomic, repeat=2)
    rnd = random.Random(413)
    count = 0
    while count < 1024:
        a = rnd.getrandbits(64)
        if not math.isfinite(floating(a)):
            continue
        b = atomic[8 + count % 6]
        count += 1
        yield a, b
        yield b, a


def observations():
    phases = {binary(q * math.pi / 4): "+" + str(q) for q in range(5)}
    phases.update({binary(-float(q) * math.pi / 4): "-" + str(q) for q in range(5)})
    for a, b in cases():
        x, y = floating(a), floating(b)
        if math.isfinite(x) and math.isfinite(y):
            answer = "finite"
        else:
            out = cmath.log(complex(x, y))
            real = "nan" if math.isnan(out.real) else "inf" if out.real == math.inf else out.real.hex()
            imag = "nan" if math.isnan(out.imag) else phases.get(binary(out.imag), out.imag.hex())
            answer = real + "," + imag
        yield {"re": a, "im": b}, answer


if __name__ == "__main__":
    for _, result in observations():
        print(result)
