"""Equal ranges must share the same hash, even beyond platform length."""
pairs = [
    (range(0), range(10, 0, 2)),
    (range(5, 6), range(5, 10, 10)),
    (range(0, 10, 3), range(0, 11, 3)),
    (range(-1, -99, -3), range(-1, -100, -3)),
    (range(0, 10**100, 2), range(0, 10**100 - 1, 2)),
    (range(-9223372036854775808, 9223372036854775807),
     range(-9223372036854775808, 9223372036854775807, 1)),
]
for left, right in pairs:
    mapping = {left: "found"}
    print(left == right, hash(left) == hash(right), right.__hash__() == hash(right),
          mapping.get(right, "miss"), len({left, right}))
print(range.__hash__ is object.__hash__)
try:
    range.__hash__(())
except TypeError:
    print("wrong-receiver")
