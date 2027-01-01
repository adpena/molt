"""Purpose: a callback that runs at exit reads None for a cleared module name.

A module that something still holds keeps its names, and each becomes None. The
callback runs when the last name is cleared, so the order of the others is free.
"""

import sys
import weakref


class Node:
    pass


def gone(ref):
    print("gone", first is None, _second is None, node is None)


first = Node()
_second = Node()
node = Node()
sys.held_reference = weakref.ref(node, gone)
sys.held_module = sys.modules[__name__]
print("main done")
