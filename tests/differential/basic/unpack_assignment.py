"""Purpose: differential coverage for unpack assignment."""

from __future__ import annotations


def capture(label: str, func) -> None:
    try:
        func()
    except Exception as exc:  # noqa: BLE001
        print(label, type(exc).__name__, str(exc))


a, b = [1, 2]
print("list", a, b)

a, b = (3, 4)
print("tuple", a, b)

a, b = iter([5, 6])
print("iter", a, b)

[] = []
() = iter(())
print("empty-targets")

pairs = [(1, 2), (3, 4)]
loop_out = []
for x, y in pairs:
    loop_out.append(x + y)
print("for", loop_out)

a, (b, c) = [1, (2, 3)]
print("nested", a, b, c)

a, *b, c = [1, 2, 3, 4, 5]
print("star_mid", a, b, c)

*a, b, c = [1, 2, 3]
print("star_start", a, b, c)

a, b, *c = [1, 2, 3, 4]
print("star_end", a, b, c)

a, *b, c = [1, 2]
print("star_exact", a, b, c)

(*a,) = [1, 2]
print("star_only", a)

a, *b, c = (1, 2, 3, 4)
print("star_tuple", a, b, c)

a, *b, c = (n for n in range(5))
print("star_gen", a, b, c)

*a, b = (n for n in range(3))
print("star_gen_start", a, b)

a, *b = (n for n in range(1))
print("star_gen_end", a, b)

source = [1, 2, 3]
a, *b = source
b.append(9)
print("star_fresh", source, b, type(b).__name__)

pairs = [(1, 2, 3), (4, 5, 6)]
loop_star_out = []
for x, *rest in pairs:
    loop_star_out.append((x, rest))
print("for_star", loop_star_out)


def unpack_too_few() -> None:
    a, b = [1]
    print(a, b)


def unpack_too_many() -> None:
    a, b = [1, 2, 3]
    print(a, b)


def unpack_star_too_few() -> None:
    a, *b, c = [1]
    print(a, b, c)


def unpack_star_tuple_too_few() -> None:
    a, b, *c, d = (1, 2)
    print(a, b, c, d)


def unpack_star_gen_too_few() -> None:
    a, *b, c = (n for n in range(1))
    print(a, b, c)


def unpack_star_non_iterable() -> None:
    a, *b = 5
    print(a, b)


def unpack_empty_too_many() -> None:
    [] = [1]


capture("too_few", unpack_too_few)
capture("too_many", unpack_too_many)
capture("star_too_few", unpack_star_too_few)
capture("star_tuple_too_few", unpack_star_tuple_too_few)
capture("star_gen_too_few", unpack_star_gen_too_few)
capture("star_non_iterable", unpack_star_non_iterable)
capture("empty_too_many", unpack_empty_too_many)


class RaisingIter:
    def __iter__(self):
        raise LookupError("iter sentinel")


def unpack_raising_iter() -> None:
    left, right = RaisingIter()
    print(left, right)


capture("raising_iter", unpack_raising_iter)
