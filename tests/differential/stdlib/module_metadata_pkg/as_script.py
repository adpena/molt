# ruff: noqa: E402 - the first statement reads the namespace.
"""Purpose: a script in a package directory is `__main__` and has no package."""

ENTRY = list(globals())
import os
import sys

print("script", ENTRY)
print(__name__, __package__, __spec__, __loader__ is None, os.path.basename(__file__))
print("main", sys.modules["__main__"].__dict__ is globals())
print("package loaded", "module_metadata_pkg" in sys.modules)
try:
    from . import show
except ImportError as error:
    print(type(error).__name__, error)
else:
    print("package found", show)
