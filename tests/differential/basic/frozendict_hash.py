"""Purpose: frozendict hashing (3.15, PEP 814) against CPython.

Defects caught: a hash that depends on insertion order; a hash algorithm
other than CPython's (exact values for integer keys, which CPython does not
randomize); an unhashable value refused at construction instead of at hash
time; a key hashed lazily; a hash recomputed on every call instead of cached;
CPython's dict-key error message for an unhashable frozendict.
"""

# MOLT_META: min_py=3.15

calls = []


class Counted:
    def __init__(self, n):
        self.n = n

    def __hash__(self):
        calls.append(self.n)
        return self.n

    def __eq__(self, other):
        return isinstance(other, Counted) and other.n == self.n


class Exploding:
    def __hash__(self):
        raise RuntimeError("boom")


ints = frozendict({1: 2, 3: 4})
print(hash(ints), hash(frozendict()), hash(frozendict({1: (2, 3)})))
print(hash(ints) == hash(frozendict({3: 4, 1: 2})))
print(hash(frozendict(a=1, b=2)) == hash(frozendict(b=2, a=1)))
print(hash(frozendict(k=frozendict(j=1))) == hash(frozendict(k=frozendict(j=1))))

# Values hash at hash time, once; the result is cached.
counted = frozendict(a=Counted(1), b=Counted(2))
print("after construction", calls)
first = hash(counted)
print("after first hash", sorted(calls))
print("after second hash", sorted(calls), hash(counted) == first)

unhashable = frozendict(a=[1])
print("built", type(unhashable).__name__, unhashable)
try:
    hash(unhashable)
except TypeError as exc:
    print("hash", exc)
try:
    {unhashable: 1}
except TypeError as exc:
    print("dict key", exc)
try:
    {unhashable}
except TypeError as exc:
    print("set member", exc)

lazy = frozendict(a=Exploding())
print("built", type(lazy).__name__)
try:
    hash(lazy)
except RuntimeError as exc:
    print("value hash", exc)
try:
    frozendict({Exploding(): 1})
except RuntimeError as exc:
    print("key hash", exc)

# A hashable frozendict is a key that matches an equal one.
table = {frozendict(x=1, y=2): "found"}
print(table[frozendict(y=2, x=1)], frozendict(x=1) in {frozendict(x=1)})
