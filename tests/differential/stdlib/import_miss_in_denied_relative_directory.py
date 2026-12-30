# MOLT_ENV: MOLT_CAPABILITIES=env.read
"""A relative entry of `sys.path` that may not be read holds no module, on every
version: the hook of a directory answers with ImportError (HF-1233).

CPython has no capability, so it reads the current directory. The entry is
absent there, and the import fails in the same way."""

import os
import sys

# A run that grants file reads does not test this program: the line differs.
print(os.environ.get("MOLT_CAPABILITIES"))

sys.path.insert(0, "no_such_directory")
try:
    import absent_module
except ImportError as error:
    print(type(error).__name__, error.name, error.path, error)
print(sys.path_importer_cache["no_such_directory"])
