"""Purpose: how union members merge, and which hash and equality calls that costs."""

import types
import typing

Alias = types.GenericAlias
log = []


def show(label, call):
    log.clear()
    try:
        print(label, call(), log)
    except Exception as error:
        print(label, type(error).__name__, error, log)


class Plain(Alias):
    pass


class Logged(Alias):
    def __hash__(self):
        log.append("hash")
        return super().__hash__()

    def __eq__(self, other):
        log.append("eq")
        return super().__eq__(other)


class Unhashable(Alias):
    __hash__ = None


class Equal(type):
    def __hash__(self):
        log.append("hash")
        return 7

    def __eq__(self, other):
        log.append("eq")
        return True


class Failing(type):
    def __hash__(self):
        raise ValueError("no hash")


class NoHash(type):
    __hash__ = None


A, B = Equal("A", (), {}), Equal("B", (), {})
C = Failing("C", (), {})
D, E = NoHash("D", (), {}), NoHash("E", (), {})
alias = list[int]
plain, logged, unhashable = (kind(list, (int,)) for kind in (Plain, Logged, Unhashable))
bad = Alias(list, ([],))


def join(label, first, *others):
    def call():
        result = first
        for other in others:
            result = result | other
        return len(getattr(result, "__args__", (result,)))

    show(label, call)


join("alias subclass", alias, plain)
join("subclass alias", plain, alias)
join("two subclass", plain, Plain(list, (int,)))
join("two logged", logged, Logged(list, (int,)))
join("alias logged", alias, logged)
join("logged alias", logged, alias)
join("logged int logged", logged, int, Logged(list, (int,)), Logged(list, (int,)))
join("two unhashable", unhashable, Unhashable(list, (int,)))
join("alias unhashable", alias, unhashable)
join("equal classes", A, B)
join("int equal", int, A)
join("int equal equal", int, A, B, A)
join("one class", A, A)
join("failing hash", int, C)
join("failing twice", C, C)
join("no hash", int, D)
join("no hash twice", D, D)
join("unhashable arguments", bad, Alias(list, ([],)))
join("int unhashable arguments", int, bad, Alias(list, ([],)))
join("repeat", alias, int, list[int], alias)
join("two unions", int | str | alias, str | int | list[int])
join("typing aliases", typing.List[int], typing.List[int], int)
join("literals", typing.Literal[1], typing.Literal[True], int)
join("values", int | str, 1, True, 1.0)
join("lists", int | str, [], [])

left, right = int | logged, Logged(list, (int,)) | int
one, two, three = int | D, D | int, int | D | E
show("hash", lambda: hash(left) == hash(right))
show("hash again", lambda: hash(left) == hash(left))
show("eq", lambda: left == right)
show("ne", lambda: left != right)
show("self", lambda: left == left)
show("eq other", lambda: left == 3)
show("lt", lambda: left < right)
show("slot", lambda: left.__eq__(3))
show("order", lambda: (int | str) == (str | int))
show("hash no hash", lambda: hash(one))
show("eq no hash", lambda: one == two)
show("eq length", lambda: one == three)
show("hash bad", lambda: hash(int | bad))
show("eq bad", lambda: (int | bad) == (Alias(list, ([],)) | int))
show("parameters", lambda: (int | logged).__parameters__)
