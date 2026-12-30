# MOLT_ENV: MOLT_CAPABILITIES=env.read
"""A missing name is an ImportError, also when no file may be read."""

import os
import sys

# A run that grants file reads does not test this program: the line differs.
print(os.environ.get("MOLT_CAPABILITIES"))

try:
    from collections import absent_name
except ImportError as error:
    print(type(error).__name__, error.name, str(error).split(" (")[0])

try:
    import collections.absent_child
except ImportError as error:
    print(type(error).__name__, error.name, error)

try:
    import absent_module
except ImportError as error:
    print(type(error).__name__, error.name, error.path, error)
