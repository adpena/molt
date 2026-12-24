# MOLT_META: stderr=exact
"""Purpose: with no sys.excepthook the default display runs, and it needs no
sys.__excepthook__ (CPython's PyErr_Print)."""

import sys

del sys.excepthook, sys.__excepthook__
raise ValueError("boom")
