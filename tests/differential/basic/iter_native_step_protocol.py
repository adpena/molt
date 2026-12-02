# MOLT_META: stderr=exact
"""Purpose: differential coverage for the native iterator step (tp_iternext).

Builtin and itertools iterators advance through one native step. These cases
pin the observable protocol around it: StopIteration values, error
propagation, zip's advance order, reused result tuples, and itertools types
that are immutable, so their native `__next__` cannot be rebound.
"""

import itertools


def returns(value):
    yield 1
    return value


def delegate(wrap):
    result = yield from wrap(returns("ret"))
    print("result", repr(result))


for name, wrap in (
    ("enumerate", enumerate),
    ("map", lambda it: map(lambda v: v, it)),
    ("filter", lambda it: filter(None, it)),
    ("zip", lambda it: zip(it)),
    ("zip-first", lambda it: zip(it, "ab")),
    ("zip-strict", lambda it: zip(it, strict=True)),
    ("reversed", lambda it: reversed(list(it))),
    ("chain", lambda it: itertools.chain(it)),
    ("tee", lambda it: itertools.tee(it)[0]),
):
    print(name, list(delegate(wrap)))

stopped = returns(5)
next(stopped)
try:
    next(stopped)
except StopIteration as exc:
    print("stop value", exc.args, exc.value)
try:
    next(iter([]))
except StopIteration as exc:
    print("stop empty", exc.args, exc.value)
print(next(iter(()), "default"), next(returns(0), "unused"))


class StopNow:
    def __init__(self, error):
        self.error = error

    def __iter__(self):
        return self

    def __next__(self):
        raise self.error


# Direct next must preserve an input's actual exception where the native type
# propagates it; loops/defaults normalize it. CPython supplies the oracle for
# the types (such as chain and tee) that consume the inner exception themselves.
for name, wrap in (
    ("plain", lambda it: it),
    ("enumerate", enumerate),
    ("map", lambda it: map(str, it)),
    ("filter", lambda it: filter(None, it)),
    ("zip", lambda it: zip(it)),
    ("zip-strict", lambda it: zip(it, strict=True)),
    ("chain", lambda it: itertools.chain(it)),
    ("tee", lambda it: itertools.tee(it)[0]),
):
    original = StopIteration("same")
    try:
        next(wrap(StopNow(original)))
    except StopIteration as exc:
        print("stop identity", name, exc is original, exc.args, exc.value)
    print("stop default", name, next(wrap(StopNow(original)), "default"))
    print("stop loop", name, list(wrap(StopNow(original))))

try:
    next(5)
except TypeError as exc:
    print("TypeError", exc)


class NoBool:
    def __bool__(self):
        raise ValueError("no bool")


for predicate in (None, lambda item: item):
    try:
        list(filter(predicate, [NoBool()]))
    except ValueError as exc:
        print("ValueError", exc)


class Boom:
    def __iter__(self):
        return self

    def __next__(self):
        raise KeyError("boom")


for name, wrap in (
    ("enumerate", enumerate),
    ("zip", lambda it: zip(it)),
    ("map", lambda it: map(str, it)),
    ("filter", lambda it: filter(None, it)),
    ("chain", lambda it: itertools.chain(it)),
    ("tee", lambda it: itertools.tee(it)[0]),
):
    try:
        list(wrap(Boom()))
    except KeyError as exc:
        print(name, "KeyError", exc)

seen = []


def tracked(name, count):
    for index in range(count):
        seen.append((name, index))
        yield index


print(list(zip(tracked("a", 1), tracked("b", 3))), seen)
seen.clear()
try:
    list(zip(tracked("a", 1), tracked("b", 2), tracked("c", 3), strict=True))
except ValueError as exc:
    print("ValueError", exc)
print(seen)
seen.clear()
try:
    list(zip(tracked("a", 3), tracked("b", 1), tracked("c", 3), strict=True))
except ValueError as exc:
    print("ValueError", exc)
print(seen)

print(list(map(lambda x, y=10: x + y, [1, 2])), list(map(pow, [2, 3], [3, 2])))
print(list(map(lambda a, b, c: a + b + c, [1], [2], [3])))
print(list(map(lambda *parts: sum(parts), [1, 2], [3, 4], [5, 6], [7, 8])))

pairs = zip("ab", "xy")
first = next(pairs)
second = next(pairs)
print(first, second, list(zip(range(3), "abc")))
numbered = enumerate("pq")
first = next(numbered)
second = next(numbered)
print(first, second, [item for item in enumerate("rs", 7)])

for sample in (itertools.count(), itertools.chain([1]), itertools.islice([1], 1),
               itertools.repeat(1)):
    kind = type(sample)
    print(kind.__name__, kind.__module__)
    try:
        kind.__next__ = lambda self: "rebound"
        print("rebound")
    except TypeError:
        print("TypeError")
    print(next(sample))


pair_events = []


class PairPayload:
    def __init__(self, label):
        self.label = label

    def __del__(self):
        pair_events.append(("release", self.label))


class PairPause:
    def __await__(self):
        yield "paused"


def pair_payloads():
    for label in ("first", "second"):
        pair_events.append(("pull", label))
        yield PairPayload(label)


async def consume_pairs():
    for index, payload in enumerate(pair_payloads(), 2**70):
        pair_events.append(("before", index, payload.label))
        await PairPause()
        pair_events.append(("after", index, payload.label))
        del payload


pair_task = consume_pairs()
try:
    while True:
        pair_events.append(("driver", pair_task.send(None)))
except StopIteration:
    pass
print(pair_events)
