"""NaN inputs suppress fmod's domain error after both conversions."""
import math


def check(label, x, y):
    try:
        value = math.fmod(x, y)
    except (RuntimeError, ValueError) as error:
        print(label, type(error).__name__)
    else:
        print(label, "nan" if math.isnan(value) else value.hex())


check("nan-over-zero", math.nan, -0.0)
check("infinite-over-nan", math.inf, math.nan)
check("finite-over-zero", 2.0, -0.0)
check("infinite-over-finite", -math.inf, 2.0)
check("negative-zero", -0.0, 2.0)
check("negative-remainder-zero", -2.0, 2.0)
check("infinite-divisor", -0.0, math.inf)

events = []
sentinel = RuntimeError("right conversion sentinel")


class Operand:
    def __init__(self, name, value):
        self.name, self.value = name, value

    def __float__(self):
        events.append(self.name)
        if self.value is sentinel:
            raise sentinel
        return self.value


check("both-converted", Operand("left", math.nan), Operand("right", 0.0))
print(events)
events.clear()
try:
    math.fmod(Operand("left", math.nan), Operand("right", sentinel))
except RuntimeError as error:
    print("conversion-precedes-nan", error is sentinel, events)
else:
    raise AssertionError("right conversion did not run")
