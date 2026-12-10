"""The gap is measured on abs(x); max finite must not advance to infinity."""
import math
import sys

for value in (
    0.0,
    -0.0,
    5e-324,
    -5e-324,
    sys.float_info.min,
    -sys.float_info.min,
    1.0,
    -1.0,
    2.0,
    -2.0,
    sys.float_info.max,
    -sys.float_info.max,
    math.inf,
    -math.inf,
    math.nan,
):
    print(value.hex(), math.ulp(value).hex())
