# ruff: noqa: E402 - the first statement reads the namespace.
"""Purpose: what a module holds before its first statement runs, and in which order.

The runtime writes this from the module registry row. A script has a file, a
loader and no spec. An imported module has the spec that its finder gives.
"""

ENTRY = list(globals())
import os
import sys
import traceback

import module_metadata_pkg
import module_metadata_pkg.leaf as leaf
import module_metadata_pkg.rebinds as rebinds

print("script", ENTRY)
print(__name__, __package__, __spec__, __loader__ is None, os.path.basename(__file__))
print("function", leaf.file_in_function() == leaf.__spec__.origin)
print("after", leaf.__spec__._initializing, module_metadata_pkg.__spec__._initializing)
print("rebinds", rebinds.__file__, rebinds.__spec__, rebinds.__package__)
print("original", rebinds.original.name, rebinds.original._initializing)
try:
    import module_metadata_pkg.fails
except ValueError as error:
    frames = traceback.extract_tb(error.__traceback__)
    print("fails", error, [(frame.name, frame.lineno) for frame in frames][-1])
print("retracted", "module_metadata_pkg.fails" in sys.modules)
print("builtin", hasattr(sys, "__file__"), sys.__spec__.name, sys.__spec__.origin)
