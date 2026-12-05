"""Exact int math.factorial results and bounded-cost negative errors."""

import math


def observe_factorial(n):
    try:
        value = math.factorial(n)
    except (ValueError, OverflowError) as exc:
        return {"raise": type(exc).__name__, "message": str(exc)}
    if type(value) is not int:
        raise TypeError("math.factorial did not return an exact int")
    return {"return": value}


for n in (-(2**255), -(2**127), -(2**63) - 1, -(2**63), *range(-16, 257)):
    result = observe_factorial(n)
    if "capture_factorial" in globals():
        capture_factorial(n, result)
    print(n, result)
