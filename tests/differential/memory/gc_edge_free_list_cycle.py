"""Purpose: the collector never traverses a list with no heap reference (it
has no outgoing edge) while it stays a full candidate and a tracked member.
A list that later gains a container is traversed again: a cycle through it
is collected. Counts, DEBUG_SAVEALL and membership answers stay
CPython's."""

import gc
import weakref


class Node:
    pass


collected = []

gc.collect()

# A list of ints only: tracked, never part of a cycle.
ints = [1, 2, 3]
print("ints tracked", gc.is_tracked(ints))

# The same list gains a container and closes a cycle through it.
node = Node()
probe = weakref.ref(node, lambda ref: collected.append("node"))
node.items = ints
ints.append(node)
del node, ints
print("cycle collected", gc.collect() >= 2, collected)

# A list emptied of its last container leaves the cycle; the cycle it held
# closes elsewhere and is still found.
holder = []
other = Node()
other.self_ref = other
probe2 = weakref.ref(other, lambda ref: collected.append("other"))
holder.append(other)
holder.pop()
del other
print("self cycle collected", gc.collect() >= 1, collected)

# Many edge-free lists beside one real cycle: only the cycle is garbage.
keep = [[i, i + 1] for i in range(1000)]
a = Node()
b = Node()
a.peer = b
b.peer = a
probe3 = weakref.ref(a, lambda ref: collected.append("pair"))
del a, b
print("pair collected", gc.collect() >= 2, collected, len(keep), keep[-1])
print("tracked members", gc.is_tracked(keep), gc.is_tracked(keep[0]))

# An edge-free list held only by a garbage cycle is garbage too: CPython
# counts it, and DEBUG_SAVEALL saves it beside the cycle.
gc.collect()
start = len(gc.garbage)
left = []
right = [left]
left.append(right)
left.append([7, 8, 9])
del left, right
previous_debug = gc.get_debug()
gc.set_debug(gc.DEBUG_SAVEALL)
saved = gc.collect()
kept = gc.garbage[start:]
print("saveall", saved, len(kept), sorted(len(o) for o in kept))
del kept
del gc.garbage[start:]
gc.set_debug(previous_debug)
gc.collect()

# The same shape in normal mode: the collected count includes the edge-free
# list the cycle held.
left = []
right = [left]
left.append(right)
left.append([4, 5, 6])
del left, right
print("normal count", gc.collect())
