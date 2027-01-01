"""Purpose: math.hypot and math.dist keep every digit from the smallest to the
largest float, for any number of coordinates."""

import math

TINY = 5e-324
SMALL = 2.2250738585072014e-308
LARGE = 1.7976931348623157e308

VECTORS = [
    (),
    (0.0,),
    (-0.0,),
    (-7.5,),
    (TINY,),
    (0.0, 0.0),
    (-0.0, -0.0, -0.0),
    (1e-200, 1e-200),
    (3e-320, 4e-320),
    (TINY, TINY),
    (TINY, TINY, TINY, TINY),
    (SMALL, SMALL),
    (SMALL / 2, SMALL / 2),
    (SMALL / 4, SMALL / 3, TINY),
    (SMALL, TINY),
    (1e200, 1e200),
    (3e307, 4e307),
    (LARGE, 1.0),
    (LARGE, LARGE),
    (1e308, 1e308, 1e308),
    (LARGE, TINY),
    (1e-200, 1e200),
    (1.0, 1e-8),
    (1.0, 1e-9, 1e-9, 1e-9),
    (0.1, 0.2),
    (0.1, 0.2, 0.3),
    (0.1, 0.2, 0.3, 0.4, 0.5),
    (1, 2, 3, True),
    (10**22, 1),
    (math.inf, 1.0),
    (-math.inf, math.nan),
    (math.nan, math.inf, 0.0),
    (math.nan, 1.0),
    (math.nan,),
    (math.nan, 0.0),
    tuple(1.0 / k for k in range(1, 18)),
    tuple((-1.0) ** k * 1e-180 * k for k in range(1, 34)),
    tuple(1e170 * k for k in range(1, 20)),
    (0.1,) * 1000,
]

for index, vector in enumerate(VECTORS):
    origin = (0.0,) * len(vector)
    print(index, len(vector), math.hypot(*vector).hex(), math.dist(origin, vector).hex())
    print(index, "reversed", math.hypot(*vector[::-1]).hex())

# Values over the whole exponent range, from a small generator with fixed seed.
state = 20270101


def draw():
    global state
    state = (state * 6364136223846793005 + 1442695040888963407) % 2**64
    return state >> 11


for count in (2, 3, 4, 5, 9):
    for exponent in range(-1126, 972, 131):
        p = [math.ldexp(draw() - 2**52, exponent + k % 3) for k in range(count)]
        q = [math.ldexp(draw() - 2**52, exponent) for k in range(count)]
        print(count, exponent, math.hypot(*p).hex(), math.dist(p, q).hex())

print(math.dist((math.inf,), (math.inf,)))
print(math.dist((math.inf, math.inf), (math.inf, 0.0)))
print(math.dist([LARGE], [-LARGE]))


class Point:
    def __init__(self, value):
        self.value = value

    def __float__(self):
        print("float", self.value)
        return self.value


print(math.dist((Point(1.0), Point(2.0)), (Point(4.0), Point(6.0))))


class StoredTuple(tuple):
    """The items that the tuple stores count, not what its methods say."""

    def __iter__(self):
        print("tuple iter")
        return iter((100.0, 200.0))

    def __len__(self):
        print("tuple len")
        return 7

    def __getitem__(self, index):
        print("tuple item", index)
        return 50.0


class ListedPoint(list):
    def __iter__(self):
        print("list iter")
        return iter((3.0, 4.0))


stored = StoredTuple((3.0, 4.0))
print(math.dist(stored, (0.0, 0.0)), math.dist((0.0, 0.0), stored))
print(math.dist(StoredTuple((Point(1.0), Point(2.0))), stored))
print(math.dist(ListedPoint((1.0, 1.0)), (0.0, 0.0)))
print(math.dist(iter((3.0, 4.0)), {0.0: 1, -0.0 + 1.0: 2}))
for call in (
    lambda: math.dist((Point(1.0), "a"), (1.0,)),
    lambda: math.dist((Point(1.0), "a"), (Point(2.0), Point(3.0))),
    lambda: math.dist(1, (1.0,)),
    lambda: math.hypot(1.0, "a"),
    lambda: math.hypot(math.inf, 10**400),
):
    try:
        print(call())
    except (TypeError, ValueError, OverflowError) as error:
        print(type(error).__name__, error)
