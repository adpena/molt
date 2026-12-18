"""Observe cmath.rect exact exceptional values and explicitly deferred trig."""
import cmath
import math
import random
import struct
from itertools import product


def component(x):
    if math.isnan(x):
        return "nan"
    return x.hex()


def short_cases():
    inf = float("inf")
    nan = float("nan")
    return (
        ("negative_zero_and_infinite_angle", -0.0, inf),
        ("zero_and_nan_angle", 0.0, nan),
        ("finite_nonzero_and_infinite_angle", 1.0, -inf),
        ("infinite_radius_and_infinite_angle", -inf, inf),
        ("negative_infinite_radius_and_nan_angle", -inf, nan),
        ("negative_infinite_radius_and_negative_zero_angle", -inf, -0.0),
        ("positive_infinite_radius_and_negative_zero_angle", inf, -0.0),
        ("infinite_radius_and_negative_angle", inf, -1.0),
        ("negative_infinite_radius_and_negative_angle", -inf, -1.0),
        ("nan_radius_and_negative_zero_angle", nan, -0.0),
        ("nan_radius_and_infinite_angle", nan, inf),
        ("nan_radius_and_finite_angle", nan, 1.0),
        ("finite_nonzero_and_nan_angle", 1.0, nan),
        ("finite_signed_zero", -0.0, -0.0),
        ("finite_axis", -2.0, 0.0),
    )


def show(name, radius, angle):
    try:
        value = cmath.rect(radius, angle)
    except ValueError as error:
        print(name, type(error).__name__, str(error))
    else:
        print(name, component(value.real), component(value.imag))


def bits(x):
    return int.from_bytes(struct.pack(">d", x), "big")


def floating(x):
    return struct.unpack(">d", x.to_bytes(8, "big"))[0]


def exact(x):
    return None if math.isnan(x) else bits(x)


def inputs():
    atom = (0x0000000000000000, 0x8000000000000000,
            0x0000000000000001, 0x8000000000000001,
            0x3ff0000000000000, 0xbff0000000000000,
            0x7fefffffffffffff, 0xffefffffffffffff,
            0x7ff0000000000000, 0xfff0000000000000,
            0x7ff8000000000000, 0xfff8000000000000,
            0x7ff8000000000001, 0xfff8000000000001)
    yield from product(atom, repeat=2)
    rng = random.Random(19380)
    count = 0
    while count < 512:
        word = rng.getrandbits(64)
        angle = floating(word)
        if not math.isfinite(angle) or angle == 0.0:
            continue
        yield atom[8 + count % 2], word
        yield word, atom[count % 4]
        count += 1


def observations():
    for r, p in inputs():
        radius, angle = floating(r), floating(p)
        try:
            value = cmath.rect(radius, angle)
        except ValueError:
            result = "ValueError"
        else:
            if math.isfinite(angle) and angle != 0.0 and not math.isnan(radius):
                if math.isinf(radius):
                    assert math.isinf(value.real) and math.isinf(value.imag)
                    result = "negative_infinite_trig" if radius < 0 else "positive_infinite_trig"
                else:
                    result = "finite_trig"
            else:
                result = [exact(value.real), exact(value.imag)]
        yield {"r": r, "phi": p}, result


if __name__ == "__main__":
    for case in short_cases():
        show(*case)
