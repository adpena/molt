"""Purpose: weak references across finalizers of cyclic garbage.

CPython 3.15 ends references that have a callback before the finalizers, and
every other reference to the garbage after them, before it clears an object.
Earlier versions end all of them first. 3.12 has no second pass, so there the
callback of a reference that a finalizer made still runs.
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
    """In an older generation it is no garbage: it dies while its owner is cleared."""

    __slots__ = ()

    def __del__(self):
        log.append(("during clear", [ref() is None for ref in saved]))


def run(title, build, generation=2):
    saved.clear()
    log.clear()
    kept = build()
    gc.collect(generation)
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
        saved.append(weakref.ref(node, lambda ref: log.append("runs on 3.12 only")))
        saved.append(weakref.ref(node.partial))
        log.append(("saved", [ref() is None for ref in saved]))

    # A clear on CPython 3.12 can reach a half-cleared object. Molt's cannot.
    witness = Witness() if sys.version_info >= (3, 13) else None
    gc.collect()
    node = Node("save", save)
    node.partial = partial(print, node)
    node.witness = witness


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
run("finalizer saves a reference", finalizer_saves_reference, 0)
run("resurrected, no callback", resurrect(False))
run("resurrected, callback", resurrect(True))
run("reference inside the garbage", reference_inside_garbage)
run("raising callback", raising_callback)
