"""Purpose: an allocation never runs a collection or Python code inline
(verified-subset contract, "Allocation failure"). Crossing the threshold
only schedules the collection, which runs at a later safepoint (CPython
3.12+ runs it from the eval breaker): allocations right after a
finalizer-bearing cycle becomes garbage run none of its __del__, and an
explicit collection then runs both."""

import gc

events = []


class Node:
    def __del__(self):
        events.append("del")


def probe():
    gc.collect()
    old = gc.get_threshold()
    gc.set_threshold(1)
    a = Node()
    b = Node()
    a.peer = b
    b.peer = a
    # From here to the snapshot no call runs: only allocations, which may
    # schedule the collection but never run it.
    del a, b
    built = [1, 2, 3]
    pair = (built, built)
    inside = events[:]
    gc.set_threshold(*old)
    gc.collect()
    after = events[:]
    return inside, after, len(pair)


inside, after, size = probe()
print("inside", inside)
print("after", sorted(after))
print("size", size)
