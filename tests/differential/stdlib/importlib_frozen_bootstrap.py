"""Purpose: `import importlib` completes the frozen bootstrap pair and changes
no import state that the program already holds.

CPython runs both frozen modules before the program. A runtime that runs them
at the first import must keep every spec and every meta path entry.
"""

import sys

spec = sys.__spec__
finders = list(sys.meta_path)
hooks = len(sys.path_hooks)

import importlib
import importlib.machinery

print("sys spec kept", sys.__spec__ is spec)
print("sys spec type", type(spec) is importlib.machinery.ModuleSpec)
print("meta path", len(sys.meta_path) == len(finders), len(finders))
print("finders kept", all(a is b for a, b in zip(sys.meta_path, finders)))
print("path hooks kept", len(sys.path_hooks) == hooks)
print("PathFinder in meta path", importlib.machinery.PathFinder in sys.meta_path)

bootstrap = sys.modules["_frozen_importlib"]
external = sys.modules["_frozen_importlib_external"]
print("bootstrap", bootstrap is importlib._bootstrap)
print("external", external is importlib._bootstrap_external)
print("FileFinder", importlib.machinery.FileFinder is external.FileFinder)
print("linked", bootstrap._bootstrap_external is external, external._bootstrap is bootstrap)
print("blocking", type(bootstrap._blocking_on).__name__, hasattr(bootstrap._blocking_on, "setdefault"))
for name in ("sys", "_imp", "_thread", "_warnings", "_weakref"):
    print(" ", name, getattr(bootstrap, name) is sys.modules[name])

email = importlib.import_module("email")
print("import_module", email is sys.modules["email"], email.__all__)

import zipimport

print("zipimport", zipimport._unpack_uint16 is external._unpack_uint16)
