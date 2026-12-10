"""Live iterator custody and equality order for itertools.groupby."""
from itertools import groupby


class Resuming:
    def __init__(self):
        self.tokens = iter((0, "end", 0, 1, "end", 2))

    def __iter__(self):
        return self

    def __next__(self):
        token = next(self.tokens)
        if token == "end":
            raise StopIteration("source payload")
        return token


outer = groupby(Resuming())
label, first = next(outer)
assert label == 0
assert next(first) == 0
assert next(first, "outer default") == "outer default"
assert next(first) == 0
label, second = next(outer)
assert label == 1
assert next(first, "stale") == "stale"
assert next(outer, "outer default") == "outer default"
assert next(second, "stale") == "stale"
label, third = next(outer)
assert label == 2
assert next(third) == 2

compared = []


class Key:
    def __init__(self, index):
        self.index = index

    def __eq__(self, other):
        compared.append((self.index, other.index))
        return self.index < other.index


a, b = Key(0), Key(1)
outer = groupby((a, b))
label, group = next(outer)
assert label is a
assert next(group) is a
assert compared == []
assert next(group) is b
assert compared == [(0, 1)]
assert next(group, "last") == "last"
print("groupby source resumption and comparison order ok")
