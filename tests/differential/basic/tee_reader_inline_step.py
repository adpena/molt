"""`next` on an itertools.tee reader steps inline while the readers share
one buffer (call_anatomy 4.5a, "Tee readers").

Each case drives readers whose `next` the compiler proves is a tee step:
lockstep reads, one reader far ahead across a 57-value block boundary, a
generator source that re-enters its own tee, a non-sequence source,
exhaustion, and copy.copy of a reader. Values are shared objects, so
identity holds between readers.
"""

import copy
import itertools


def lockstep(n: int) -> int:
    a, b = itertools.tee(range(n))
    total = 0
    for _ in range(n):
        left = next(a)
        right = next(b)
        total += left + right
    return total


def far_ahead(n: int) -> tuple[int, int, list[int]]:
    a, b = itertools.tee(range(n))
    lead = 0
    for _ in range(130):
        lead += next(a)
    trail = 0
    for _ in range(130):
        trail += next(b)
    tail = [next(a) for _ in range(5)]
    return lead, trail, tail


def shared_identity() -> bool:
    items = [object() for _ in range(70)]
    a, b = itertools.tee(items)
    same = True
    for _ in range(70):
        same = same and next(a) is next(b)
    return same


def tuple_source() -> list[tuple[str, str]]:
    a, b = itertools.tee(("x", "y", "z"))
    return [(next(a), next(b)) for _ in range(3)]


def exhaustion() -> list[str]:
    a, b = itertools.tee(range(2))
    seen = []
    for reader in (a, a, a, b, b, b):
        try:
            seen.append(str(next(reader)))
        except StopIteration:
            seen.append("stop")
    return seen


def generator_source() -> list[int]:
    def numbers():
        for k in range(3):
            yield k * 10

    a, b = itertools.tee(numbers())
    out = []
    for _ in range(3):
        out.append(next(a))
        out.append(next(b))
    return out


def reentrant() -> str:
    holder = []

    def source():
        yield 1
        try:
            next(holder[0])
        except RuntimeError as exc:
            yield f"RuntimeError {exc}"

    a, b = itertools.tee(source())
    holder.append(a)
    first = next(a)
    second = next(a)
    return f"{first} {second} {next(b)}"


def copied_reader() -> tuple[list[int], list[int], list[int]]:
    a, b = itertools.tee(range(6))
    next(a)
    next(a)
    c = copy.copy(a)
    from_a = [next(a), next(a)]
    from_c = [next(c), next(c), next(c)]
    from_b = [next(b) for _ in range(6)]
    return from_a, from_c, from_b


def mutated_list_source() -> list[int]:
    data = [1, 2, 3]
    a, b = itertools.tee(data)
    out = [next(a)]
    data.append(4)
    out.extend(next(a) for _ in range(3))
    out.extend(next(b) for _ in range(4))
    return out


print(lockstep(100_000))
print(far_ahead(200))
print(shared_identity())
print(tuple_source())
print(exhaustion())
print(generator_source())
print(reentrant())
print(copied_reader())
print(mutated_list_source())
