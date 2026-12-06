"""Purpose: differential coverage for a `for` loop's iterator custody.

GET_ITER calls __iter__ on every value, an iterator included (HF-1056), and
the loop holds the iterator until its exit pops it (END_FOR, or POP_TOP on
`break`), even when the body always breaks (HF-492).
"""

events = []


class Counting:
    def __init__(self, limit=2):
        self.n = 0
        self.limit = limit

    def __iter__(self):
        events.append("iter")
        return self

    def __next__(self):
        self.n += 1
        if self.n > self.limit:
            raise StopIteration
        return self.n


class Finalized:
    """An iterator that reports when its last reference goes away."""

    def __init__(self, tag):
        self.tag = tag

    def __iter__(self):
        return self

    def __next__(self):
        return self.tag

    def __del__(self):
        events.append(f"released-{self.tag}")


# A loop over a named iterator calls its __iter__ again.
events.clear()
it = iter(Counting())
for x in it:
    events.append(x)
print("named-iterator", events)

# iter() of an iterator calls its __iter__, as do sum() and a comprehension.
events.clear()
it = Counting()
same = iter(iter(it))
print("iter-of-iter", same is it, events)

events.clear()
print("sum-of-iterator", sum(iter(Counting(3))), events)

events.clear()
print("comprehension-of-iterator", [v for v in iter(Counting())], events)

# A generator expression calls the outer __iter__ once, eagerly.
events.clear()
gen = (v * 10 for v in Counting())
events.append("created")
print("genexpr-outer", list(gen), events)


# A breaking loop keeps a temporary iterator until the loop exits.
events.clear()
for item in iter(Finalized("module-temp")):
    events.append("before-break")
    break
events.append("after-loop")
print("module-temporary-iterator", events)


def breaking_function():
    for item in iter(Finalized("function-temp")):
        events.append("before-break")
        break
    events.append("after-loop")


events.clear()
breaking_function()
print("function-temporary-iterator", events)


def breaking_named():
    source = Finalized("named")
    for item in source:
        events.append("before-break")
        break
    events.append("after-loop")
    source = None
    events.append("after-rebind")


events.clear()
breaking_named()
print("named-iterator-lifetime", events)


def raising_body():
    for item in iter(Finalized("raised")):
        events.append("before-raise")
        raise ValueError("body")


events.clear()
try:
    raising_body()
except ValueError:
    events.append("caught")
print("raising-body-iterator", events)
