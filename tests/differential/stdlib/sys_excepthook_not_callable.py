# MOLT_META: stderr=exact
"""Purpose: a sys.excepthook of None is a hook that fails, not a missing one,
and a rebound sys.__excepthook__ displays nothing (CPython's PyErr_Print)."""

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
sys.__excepthook__ = lambda *args: print("rebound")
sys.excepthook = None
raise ValueError("boom")
