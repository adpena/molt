"""Purpose: a store of the bases that a class has succeeds and changes nothing."""


class Left:
    pass


class Right:
    side = "right"


class Both(Left, Right):
    pass


both = Both()
Both.__bases__ = (Left, Right)
Both.__bases__ = Both.__bases__
print([c.__name__ for c in Both.__mro__], both.side, isinstance(both, Left))
for other in ([Left, Right], (), (int,)):
    try:
        Both.__bases__ = other
    except TypeError as error:
        print(type(error).__name__)
print(Both.__bases__ == (Left, Right))
