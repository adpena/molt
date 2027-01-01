"""Purpose: a store of the bases that a class has succeeds and changes nothing."""

from typing import NamedTuple


class Pair(NamedTuple):
    name: str
    value: int = 7

    def total(self):
        return len(self.name) + self.value


class Left:
    pass


class Right:
    side = "right"


class Both(Left, Right):
    pass


pair = Pair("size")
print(pair, pair.total(), pair == ("size", 7), pair._replace(value=2))
print(Pair._fields, Pair._field_defaults, Pair.__bases__)

both = Both()
Both.__bases__ = (Left, Right)
Both.__bases__ = Both.__bases__
print([c.__name__ for c in Both.__mro__], both.side, isinstance(both, Left))
try:
    Both.__bases__ = [Left, Right]
except TypeError as error:
    print(type(error).__name__)
