# MOLT_ENV: MOLT_CAPABILITIES=env.read
# MOLT_META: min_py=3.14
"""A current directory that may not be read holds no module.

Before 3.14 CPython's path finder skips only a directory that is gone, and a
denied one raises PermissionError (gh-115911, `PathFinder._path_importer_cache` in the
pinned _bootstrap_external.py: 3.13.18 line 1512, 3.14.10 line 1248)."""

import os
import sys

# A run that grants file reads does not test this program: the line differs.
print(os.environ.get("MOLT_CAPABILITIES"))

sys.path.insert(0, "")
try:
    import absent_module
except ImportError as error:
    print(type(error).__name__, error.name, error.path, error)
print("" in sys.path_importer_cache)
