"""Purpose: a holder class with no finalizer, whose field holds an instance of
a class that defines ``__del__``, releases unobservably only if nothing reads
the finalizer. Release observability judges a class from its fields, so if a
``__del__`` class's instance ever gets an exact type, the holder could look
quiet and its release could move. Each loop prints the finalizer events before
and after the holder dies; CPython runs ``__del__`` at the holder's last
reference. Shapes: held directly, built in the holder's ``__init__``, behind
``type(d) is D``, and inside a tuple."""

events = []


class D:
    def __init__(self, n: int) -> None:
        self.n = n

    def __del__(self) -> None:
        events.append(self.n)


class Holder:
    def __init__(self, d: D) -> None:
        self.d = d


class Owner:
    def __init__(self, n: int) -> None:
        self.d = D(n)


def held() -> None:
    for i in range(3):
        h = Holder(D(i))
        print("held made", i, list(events))
        h = None
        print("held after", i, list(events), h)


def owned() -> None:
    for i in range(10, 13):
        o = Owner(i)
        print("owned made", i, list(events))
        o = None
        print("owned after", i, list(events), o)


def guarded() -> None:
    for i in range(20, 23):
        d = D(i)
        if type(d) is D:
            g = Holder(d)
            d = None
            print("guarded made", i, list(events))
            g = None
            print("guarded after", i, list(events), g)


def in_tuple() -> None:
    for i in range(30, 33):
        t = (Holder(D(i)), i)
        print("tuple made", i, list(events))
        t = None
        print("tuple after", i, list(events), t)


held()
owned()
guarded()
in_tuple()
