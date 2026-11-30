"""Purpose: differential coverage for the sys._jit namespace (3.14+).

CPython's test.support reads sys._jit.is_enabled() at import (HF-1033).
is_available() depends on how the oracle was built, so only its type is
compared; with the JIT not enabled, is_enabled() and is_active() are False.
"""

import sys

jit = getattr(sys, "_jit", None)
if sys.version_info >= (3, 14):
    print(type(jit).__name__, jit.__name__)
    print(jit.is_enabled(), jit.is_active())
    print(isinstance(jit.is_available(), bool))
    print("_jit" in sys.modules, "sys._jit" in sys.modules)
else:
    print(jit is None)
