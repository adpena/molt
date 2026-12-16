"""Purpose: iterators that reuse their result tuple follow CPython's two rules.

CPython reuses a result tuple only while the iterator is its sole owner
(HF-1207, HF-1210). Rule F (zip, enumerate, dict items forward and reversed,
pairwise, zip_longest): the constructor creates the tuple, a shared tuple stays
unchanged while the step returns a fresh one, and the tuple lives until the
iterator dies. Rule S (product, combinations, combinations_with_replacement,
permutations): the first step creates the tuple and a shared tuple is copied
and replaced. Each section prints what those rules decide: finalization order
when an iterator dies with or without a step, the identity of the next result
after the last one is dropped or held, the cache after a shared step, the
cache after exhaustion, and enumerate's start conversion.
"""

import itertools


class T:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        print("  finalized", self.name)

    def __hash__(self):
        return hash(self.name)

    def __eq__(self, other):
        return self is other


def items(names):
    return [T(name) for name in names]


def fresh(names):
    for name in names:
        yield T(name)


KINDS = [
    ("zip", lambda src: zip(src("ab"), src("vw"))),
    ("enumerate", lambda src: enumerate(src("ab"))),
    ("dict-items", lambda src: iter(dict(zip("xy", src("ab"))).items())),
    ("dict-items-reversed", lambda src: reversed(dict(zip("xy", src("ab"))).items())),
    ("pairwise", lambda src: itertools.pairwise(src("abc"))),
    ("zip_longest", lambda src: itertools.zip_longest(src("ab"), src("v"))),
    ("product", lambda src: itertools.product(src("ab"), src("vw"))),
    ("combinations", lambda src: itertools.combinations(src("abc"), 2)),
    ("combinations_with_replacement", lambda src: itertools.combinations_with_replacement(src("ab"), 2)),
    ("permutations", lambda src: itertools.permutations(src("abc"), 2)),
]


print("== release order")
for name, make in KINDS:
    for step in (False, True):
        it = make(items)
        if step:
            first = next(it)
            del first
        print(name, "step" if step else "plain", "del")
        del it
        print(name, "after")

INTS = {
    "zip": lambda: zip([1, 2, 3, 4], [5, 6, 7, 8]),
    "enumerate": lambda: enumerate([1, 2, 3, 4]),
    "dict-items": lambda: iter({1: 2, 3: 4, 5: 6, 7: 8}.items()),
    "dict-items-reversed": lambda: reversed({1: 2, 3: 4, 5: 6, 7: 8}.items()),
    "pairwise": lambda: itertools.pairwise([1, 2, 3, 4, 5]),
    "zip_longest": lambda: itertools.zip_longest([1, 2, 3, 4], [5]),
    "product": lambda: itertools.product([1, 2], [3, 4]),
    "combinations": lambda: itertools.combinations([1, 2, 3, 4], 2),
    "combinations_with_replacement": lambda: itertools.combinations_with_replacement([1, 2, 3], 2),
    "permutations": lambda: itertools.permutations([1, 2, 3], 2),
}

# A filler takes a freed result's memory, so an equal id means a kept cache.
print("== identity")
for name, make in INTS.items():
    it = make()
    first = next(it)
    first_id = id(first)
    del first
    filler = (object(), object())
    second = next(it)
    print(name, "after drop reused", id(second) == first_id)
    del filler, second
    held = next(it)
    snapshot = tuple(held)
    following = next(it)
    print(name, "held kept", held is not following and tuple(held) == snapshot)
    del held, following

# Rule F leaves a shared cache alone; rule S stores a copy that the next
# step reuses once the caller drops it.
print("== after a shared step")
for name, make in INTS.items():
    it = make()
    first = next(it)
    second = next(it)
    second_id = id(second)
    del second
    filler = (object(), object())
    third = next(it)
    print(name, "copy kept", id(third) == second_id)
    del first, filler, third

print("== exhaustion")
for name, make in KINDS:
    it = make(fresh)
    for result in it:
        pass
    print(name, "drop last")
    del result
    print(name, "del")
    del it
    print(name, "after")


class Index:
    def __index__(self):
        return 5


class Iterable:
    def __iter__(self):
        print("  __iter__ called")
        return iter([10, 20])


print("== enumerate start")
start = next(enumerate([7], True))
print("bool", start, type(start[0]).__name__)
print("index", next(enumerate([7], Index())))
print("big", next(enumerate([7], 2**70)))
for bad in ("x", 1.5):
    try:
        enumerate(Iterable(), bad)
    except TypeError as exc:
        print(type(bad).__name__, "TypeError", exc)
print("valid", list(enumerate(Iterable(), 3)))
