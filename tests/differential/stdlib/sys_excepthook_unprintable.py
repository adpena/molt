# MOLT_META: stderr=exact
"""Purpose: an exception whose `__str__` raises still gets its whole report, in
the chain too, a stream that refuses one write is tried again, and a value that
is no exception is named by its type."""

import atexit
import sys


class Stream:
    def __init__(self, refusals=0):
        self.refusals = refusals
        self.text = ""

    def write(self, text):
        if self.refusals:
            self.refusals -= 1
            raise OSError("refused")
        self.text += text

    def flush(self):
        pass


def show(label, stream):
    # The frames of the report belong to the host that runs the program.
    lines = stream.text.splitlines()
    print(label, [line for line in lines if not line.startswith(" ")])


class Raises(Exception):
    def __str__(self):
        raise RuntimeError("no text")


class Interrupts(Exception):
    def __str__(self):
        raise KeyboardInterrupt


class NotText(Exception):
    def __str__(self):
        return 5


def report(label, error, refusals=0):
    sys.stderr = Stream(refusals)
    sys.excepthook(type(error), error, None)
    show(label, sys.stderr)


report("raises", Raises())
report("interrupts", Interrupts())
report("not text", NotText())
outer = ValueError("outer")
outer.__cause__ = Raises()
report("cause", outer)
outer = ValueError("outer")
outer.__context__ = NotText()
report("context", outer)
# CPython 3.12 does not try again.
if sys.version_info >= (3, 13):
    report("second try", ValueError("once"), 1)


class Plain:
    pass


for value in (3, Plain(), None):
    sys.stderr = Stream()
    sys.excepthook(ValueError, value, None)
    show("no exception", sys.stderr)

sys.stderr = Stream()
atexit.register(show, "uncaught", sys.stderr)
raise Raises
