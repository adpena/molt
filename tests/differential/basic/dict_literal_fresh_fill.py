"""Purpose: a dict literal with string keys fills its fresh table in one
batch. Insertion order, a repeated key (first position, last value), the
reference counts of keys and values, sticky GC tracking (CPython's
MAINTAIN_TRACKING) and later growth must match ordinary insertion."""

import gc
import sys


def build(i):
    return {"key": i, "value": [i, i + 1], "none": None}


d = build(3)
print(list(d.items()))
print(gc.is_tracked({"memo": None}), gc.is_tracked({"memo": []}))

# A repeated key keeps its first position and takes the last value.
dup = {"a": 1, "b": 2, "a": 3}
print(list(dup.items()), len(dup))

# A container replaced by an atom still tracked the dict: tracking is sticky.
sticky = {"a": [], "a": 1}
print(sticky, gc.is_tracked(sticky))

# Values are owned once: dropping the dict releases them. Measured in a
# function: a module-level binding also keeps its SSA reference until its
# last use (HF-1010), which this file does not test.
def owned_once(payload):
    base = sys.getrefcount(payload)
    holder = {"x": payload, "y": payload}
    print(sys.getrefcount(payload) - base)
    del holder
    print(sys.getrefcount(payload) - base)


owned_once([1, 2, 3])

# The batch-filled table grows and deletes like any dict.
grow = {"k0": 0, "k1": 1, "k2": 2, "k3": 3, "k4": 4}
for n in range(5, 40):
    grow["k%d" % n] = n
del grow["k3"]
print(len(grow), list(grow)[:6], grow["k39"])

# Many literals in a loop stay independent.
rows = [{"key": i, "value": i * i} for i in range(5)]
rows[2]["key"] = "changed"
print(rows)
