import cmath
import math
import sys


def token(x):
    if math.isnan(x):
        return "nan"
    return x.hex()


def evaluate(name, operator, z):
    try:
        value = operator(z)
    except OverflowError as error:
        print(name, type(error).__name__, str(error))
    else:
        print(name, token(value[0] if isinstance(value, tuple) else value))


max_float = sys.float_info.max
inf = float("inf")
nan = float("nan")
for label, z in (
    ("finite overflow", complex(max_float, max_float)),
    ("finite upper bound", complex(-max_float, -0.0)),
    ("finite small norm", complex(3.0, 4.0)),
    ("stored infinity dominates nan", complex(-inf, nan)),
    ("nan without infinity", complex(3.0, nan)),
    ("signed zero radius", complex(-0.0, -0.0)),
):
    evaluate("abs " + label, abs, z)
    evaluate("slot " + label, complex.__abs__, z)
    evaluate("polar " + label, cmath.polar, z)
print("unchecked math.hypot", token(math.hypot(max_float, max_float)))
for r, i in ((0.0, -0.0), (-0.0, -0.0), (-0.0, 0.0), (0.0, 0.0)):
    print("zero phase", r.hex(), i.hex(), token(cmath.polar(complex(r, i))[1]))
