"""Observe variadic gcd and lcm for exact integers of arbitrary magnitude."""
import itertools
import json
import math

capture = globals().get("capture_gcd_lcm")
small = (-10, -5, -3, -1, 0, 1, 2, 3, 4, 5, 10)
rows = [(), *((x,) for x in small), *itertools.product(small, repeat=2)]
rows.extend(itertools.product((-8, -3, 0, 2, 9), repeat=3))
for width in (30, 31, 53, 63, 64, 65, 127, 255, 512, 1024):
    n = 1 << width
    rows.extend([(n,), (-n,), (n, n + 1), (-(n + 1), n), (2 * n, -3 * n),
                 (n + 3, n - 9, n + 21), (0, -n, n + 1), (n, 0, 1, -n)])
rows.extend([(36, -14, 25, 9) * 8, (0,) * 64, (1, -1) * 32])
for args in rows:
    g, l = math.gcd(*args), math.lcm(*args)
    if type(g) is not int or type(l) is not int or min(g, l) < 0:
        raise AssertionError("noncanonical gcd/lcm result")
    if any((g == 0 and value != 0) or (g != 0 and value % g != 0) for value in args):
        raise AssertionError("gcd is not a common divisor")
    if any((value == 0 and l != 0) or (value != 0 and l % value != 0) for value in args):
        raise AssertionError("lcm is not a common multiple")
    result = {"gcd": g, "lcm": l}
    if capture is not None:
        capture(list(args), result)
    print(json.dumps(result, sort_keys=True))
