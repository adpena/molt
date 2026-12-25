# MOLT_META: stderr=exact
"""Purpose: with no sys.excepthook the default display runs, and it needs no
sys.__excepthook__ (CPython's PyErr_Print)."""

import atexit
import sys


class Lines:
    text = ""

    def write(self, text):
        self.text += text

    def flush(self):
        pass


def show(stream):
    # The frames of the report belong to the host that runs the program.
    print([line for line in stream.text.splitlines() if not line.startswith(" ")])


sys.stderr = Lines()
atexit.register(show, sys.stderr)
del sys.excepthook, sys.__excepthook__
raise ValueError("boom")
