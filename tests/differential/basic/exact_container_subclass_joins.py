"""Purpose: an exact container proof never admits a subclass (HF-1141 part 1).

A field, a call result or a module global joins its writers. When one writer
stores a list, tuple, dict or set subclass that overrides iteration, length or
item access, the join is not an exact builtin container. Iteration, len() and
subscription must then call the overrides. A field that only builders write
keeps the exact kind; its results must match CPython too.
"""


class RevList(list):
    def __iter__(self):
        return iter(list.__reversed__(self))

    def __len__(self):
        return list.__len__(self) + 100

    def __getitem__(self, index):
        return ("item", list.__getitem__(self, index))


class PairTuple(tuple):
    def __iter__(self):
        for value in tuple.__iter__(self):
            yield value
            yield value

    def __len__(self):
        return 2 * tuple.__len__(self)


class UpperDict(dict):
    def __iter__(self):
        return (key.upper() for key in dict.__iter__(self))

    def __len__(self):
        return -1 + dict.__len__(self) + 1000

    def __getitem__(self, key):
        return ("got", key)


class LoudSet(set):
    def __iter__(self):
        return iter(sorted(set.__iter__(self), reverse=True))

    def __len__(self):
        return 7


class Holder:
    def __init__(self, flag):
        if flag:
            self.items = [1, 2, 3]
            self.pair = (4, 5)
            self.table = {"a": 1, "b": 2}
            self.bag = {3, 1, 2}
        else:
            self.items = RevList([1, 2, 3])
            self.pair = PairTuple((4, 5))
            self.table = UpperDict({"a": 1, "b": 2})
            self.bag = LoudSet({3, 1, 2})

    def report(self):
        out = []
        for value in self.items:
            out.append(value)
        out.append(len(self.items))
        out.append(self.items[0])
        for value in self.pair:
            out.append(value)
        out.append(len(self.pair))
        for key in self.table:
            out.append(key)
        out.append(len(self.table))
        out.append(self.table["a"])
        out.append(sorted(self.bag) if type(self.bag) is set else list(self.bag))
        out.append(len(self.bag))
        return out


class BuildersOnly:
    def __init__(self, n):
        self.items = [n, n + 1]
        self.pair = (n, n)

    def grow(self):
        self.items = [value * 2 for value in self.items]

    def total(self):
        acc = 0
        for value in self.items:
            acc += value
        for value in self.pair:
            acc += value
        return acc, len(self.items), self.items[1], type(self.items).__name__


class Replaced:
    def __init__(self):
        self.items = [1, 2]

    def replace(self, value):
        self.items = value

    def walk(self):
        return [value for value in self.items], len(self.items)


class Arity:
    """Every writer is a builder, but of tuples of different lengths: the
    field is exactly a tuple of unknown arity, never the empty tuple."""

    def __init__(self, n):
        if n == 0:
            self.t = ()
        elif n == 1:
            self.t = (10,)
        elif n == 2:
            self.t = (10, 20)
        else:
            self.t = (10, 20, 30)

    def probe(self):
        out = [len(self.t), bool(self.t), list(self.t)]
        try:
            out.append(self.t[0])
        except IndexError as error:
            out.append(("IndexError", str(error)))
        try:
            out.append(self.t[-1])
        except IndexError as error:
            out.append(("IndexError", str(error)))
        try:
            a, b = self.t
            out.append(("pair", a, b))
        except ValueError as error:
            out.append(("ValueError", str(error)))
        first, *rest = self.t or (None,)
        out.append((first, rest))
        return out


def make(kind, flag):
    if kind == "list":
        return [1, 2, 3] if flag else RevList([1, 2, 3])
    if kind == "tuple":
        return (1, 2) if flag else PairTuple((1, 2))
    return {"k": 1} if flag else UpperDict({"k": 1})


def consume(kind, flag):
    value = make(kind, flag)
    seen = [item for item in value]
    return seen, len(value), type(value).__name__


for flag in (True, False):
    print(Holder(flag).report())

builders = BuildersOnly(3)
print(builders.total())
builders.grow()
print(builders.total())

replaced = Replaced()
print(replaced.walk())
replaced.replace(RevList([7, 8]))
print(replaced.walk())
replaced.replace(PairTuple((9,)))
print(replaced.walk())

for n in (0, 1, 2, 3):
    print("arity", n, Arity(n).probe())

for kind in ("list", "tuple", "dict"):
    for flag in (True, False):
        print(kind, flag, consume(kind, flag))

xs = [10, 20, 30]
module_seen = [value for value in xs]
xs = RevList(xs)
module_seen.append([value for value in xs])
module_seen.append(len(xs))
module_seen.append(xs[2])
print(module_seen)
