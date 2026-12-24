# MOLT_META: stderr=exact
"""Purpose: a sys.excepthook of None is a hook that fails, not a missing one,
and a rebound sys.__excepthook__ displays nothing (CPython's PyErr_Print)."""

import sys


def rebound(exc_type, exc, tb):
    print("rebound", exc_type.__name__)


sys.__excepthook__ = rebound
sys.excepthook = None
raise ValueError("boom")
