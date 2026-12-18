"""Observe cmath.isclose branch outcomes without modeling the platform norm."""
import cmath
import itertools
import math
import struct
import sys

OPERATION = "cmath.isclose_before_norm"
OBSERVATION = "cmath.isclose-before-host-norm"


def word(value):
    return struct.unpack(">Q", struct.pack(">d", value))[0]


def observations():
    inf, nan, largest = math.inf, math.nan, sys.float_info.max
    operands = [
        complex(0.0, 0.0), complex(-0.0, -0.0), complex(1.0, 2.0),
        complex(-1.0, 2.0), complex(inf, 1.0), complex(inf, -1.0),
        complex(-inf, 1.0), complex(1.0, inf), complex(inf, nan),
        complex(nan, 1.0), complex(nan, largest), complex(0.0, -largest),
        complex(1.0, nan), complex(1.0, -inf),
    ]
    tolerances = [
        (1e-9, 0.0), (-0.0, -0.0), (-1.0, 0.0), (0.0, -1.0),
        (-inf, nan), (nan, -inf), (nan, 0.0), (0.0, nan),
        (0.0, inf), (inf, 0.0), (nan, nan), (0.0, largest),
    ]
    for (a, b), (rel, abs_) in itertools.product(
        itertools.product(operands, repeat=2), tolerances
    ):
        coord = (a.real, a.imag, b.real, b.imag, rel, abs_)
        row = dict(zip(("ar", "ai", "br", "bi", "rel", "abs"), map(word, coord), strict=True))
        try:
            result = cmath.isclose(a, b, rel_tol=rel, abs_tol=abs_)
        except ValueError as exc:
            assert rel < 0.0 or abs_ < 0.0
            assert str(exc) == "tolerances must be non-negative"
            yield row, "negative-tolerance"
        else:
            assert not (rel < 0.0 or abs_ < 0.0)
            if a.real == b.real and a.imag == b.imag:
                assert result is True
                yield row, "equal"
            elif any(map(math.isinf, coord[:4])):
                assert result is False
                yield row, "unequal-infinite"
            else:
                # Calling CPython confirms public acceptance. Its norm and
                # bool are not attributed to a modeled float implementation.
                assert type(result) is bool
                yield row, "needs-norm"


def nan_overflow():
    largest = sys.float_info.max
    a = complex(math.nan, largest)
    b = complex(0.0, -largest)
    return (
        cmath.isclose(a,b,abs_tol=math.inf),
        cmath.isclose(a,b,abs_tol=largest),
        cmath.isclose(a,b,rel_tol=math.inf),
        cmath.isclose(complex(math.nan,1.0),0j,abs_tol=math.inf),
    )


if __name__ == "__main__":
    events = [tag for _, tag in observations()]
    print([(tag, events.count(tag)) for tag in sorted(set(events))])
    print(nan_overflow())
