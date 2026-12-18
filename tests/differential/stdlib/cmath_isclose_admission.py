"""Observe conversion demand and error identity in the cmath.isclose clinic."""
import cmath
import math
import struct


class Marker(Exception):
    pass


class Operand:
    def __init__(self, name, value, trace):
        self.name, self.value, self.trace = name, value, trace

    def __complex__(self):
        self.trace.append(self.name)
        if isinstance(self.value, Marker):
            raise self.value
        return self.value


class Tolerance:
    def __init__(self, name, value, trace):
        self.name, self.value, self.trace = name, value, trace

    def __float__(self):
        self.trace.append(self.name)
        if isinstance(self.value, Marker):
            raise self.value
        return self.value


class NumericText(str):
    def __complex__(self):
        return 3 + 4j


def word(value):
    return struct.unpack(">Q", struct.pack(">d", value))[0]


def stage(value, operand=False):
    if isinstance(value, Marker):
        return {"kind": "raised", "error": str(value)}
    if value is None:
        return None
    if operand:
        return {"kind": "numeric", "real": word(value.real), "imag": word(value.imag)}
    return {"kind": "numeric", "word": word(value)}


def observations():
    err_a, err_b, err_rel, err_abs = (Marker(x) for x in ("a-error", "b-error", "rel-error", "abs-error"))
    infinity = complex(math.inf, -0.0)
    for av in (3 + 4j, infinity, err_a):
        for bv in (3 + 4j, 4 + 4j, infinity, err_b):
            for rv in (None, 0.5, -1.0, float("nan"), err_rel):
                for tv in (None, 1.0, -1.0, err_abs):
                    trace = []
                    a, b = Operand("a", av, trace), Operand("b", bv, trace)
                    # Reverse keyword insertion order so iteration order cannot
                    # accidentally become conversion order.
                    kwargs = {}
                    if tv is not None:
                        kwargs["abs_tol"] = Tolerance("abs_tol", tv, trace)
                    if rv is not None:
                        kwargs["rel_tol"] = Tolerance("rel_tol", rv, trace)
                    try:
                        result = cmath.isclose(b=b, a=a, **kwargs)
                    except Marker as exc:
                        assert exc is err_a or exc is err_b or exc is err_rel or exc is err_abs
                        outcome = ["conversion-error", str(exc)]
                    except ValueError as exc:
                        assert str(exc) == "tolerances must be non-negative"
                        outcome = ["numeric-route", "negative-tolerance"]
                    else:
                        if av == bv:
                            assert result is True
                            name = "equal"
                        elif av == infinity or bv == infinity:
                            assert result is False
                            name = "unequal-infinite"
                        else:
                            # The selected continuation is a norm; the
                            # callback-order spec does not certify its result.
                            assert isinstance(result, bool)
                            name = "needs-norm"
                        outcome = ["numeric-route", name]
                    yield ({"a": stage(av, True), "b": stage(bv, True),
                            "rel_tol": stage(rv), "abs_tol": stage(tv)},
                           {"attempts": trace, "outcome": outcome})


def controls():
    try:
        cmath.polar("3+4j")
    except TypeError as exc:
        assert str(exc) == "must be real number, not str"
    else:
        raise AssertionError("text parser is not a complex numeric conversion")
    assert cmath.polar(NumericText("not a complex literal"))[0] == 5.0
    assert cmath.isclose(0j, 0.1 + 0j, abs_tol=0.125)
    assert not cmath.isclose(0j, 0.1 + 0j)
    assert cmath.isclose(1 + 0j, 1.0000000005 + 0j)
    assert not cmath.isclose(1 + 0j, 1.0000000005 + 0j, rel_tol=0.0)
    assert cmath.isclose(1 + 0j, 2 + 0j, rel_tol=0.5)
    assert cmath.isclose(complex(math.inf, 1), complex(math.inf, 1))
    assert not cmath.isclose(complex(math.inf, 1), complex(-math.inf, 1))


if __name__ == "__main__":
    for _, observed in observations():
        print(observed)
    controls()
    print("cmath.isclose admission controls passed")
