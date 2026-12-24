"""Purpose: weak references across finalizers of cyclic garbage.

CPython ends references that have a callback before the finalizers, and every
other reference to the garbage after them, before it clears an object.
"""

import gc
import sys
import weakref
from _functools import partial  # The native type; `functools` needs HF-1408.

saved = []
log = []


class Node:
    def __init__(self, name, action):
        self.name = name
        self.action = action
        self.cycle = self

    def __del__(self):
        self.action(self)


class Witness:
    """Not a collected type: it dies while the collector clears its owner."""

    __slots__ = ()

    def __del__(self):
        log.append(("during clear", [ref() is None for ref in saved]))


def run(title, build):
    saved.clear()
    log.clear()
    kept = build()
    gc.collect()
    print(title, log)
    print("  after", [ref() is None for ref in saved])
    del kept
    saved.clear()
    log.clear()
    gc.collect()
    print("  end", log)


def finalizer_saves_reference():
    def save(node):
        saved.append(weakref.ref(node))
        saved.append(weakref.ref(node, lambda ref: log.append("never called")))
        saved.append(weakref.ref(node.partial))
        log.append(("saved", [ref() is None for ref in saved]))

    node = Node("save", save)
    node.partial = partial(print, node)
    node.witness = Witness()


def resurrect(with_callback):
    def build():
        alive = []

        def keep(node):
            log.append(("finalizer sees", [ref() is None for ref in saved]))
            alive.append(node)

        node = Node("resurrect", keep)
        node.partial = partial(print, node)
        callback = (lambda ref: log.append(("callback", ref() is None))) if with_callback else None
        saved.append(weakref.ref(node, callback))
        saved.append(weakref.ref(node.partial, callback))
        return alive

    return build


def reference_inside_garbage():
    node = Node("inside", lambda node: log.append(("own reference", node.ref() is None)))
    node.ref = weakref.ref(node, lambda ref: log.append("never called"))
    outside = Node("outside", lambda node: None)
    outside.cycle = None
    node.other = weakref.ref(outside, lambda ref: log.append("never called"))
    return outside


def raising_callback():
    def fail(ref):
        log.append("raises")
        raise ValueError("from the callback")

    node = Node("raise", lambda node: log.append("finalizer"))
    saved.append(weakref.ref(node, lambda ref: log.append("oldest")))
    saved.append(weakref.ref(node, fail))
    saved.append(weakref.ref(node, lambda ref: log.append("newest")))


def report(unraisable):
    log.append(("unraisable", type(unraisable.exc_value).__name__, str(unraisable.exc_value)))


sys.unraisablehook = report
gc.disable()
run("finalizer saves a reference", finalizer_saves_reference)
run("resurrected, no callback", resurrect(False))
run("resurrected, callback", resurrect(True))
run("reference inside the garbage", reference_inside_garbage)
run("raising callback", raising_callback)
