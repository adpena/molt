"""Purpose: an uncaught import of a module that does not exist, and sys.flags.no_site.

A program starts as CPython does with -S (HF-1510). From 3.15 the report then
ends with the note that site did not run.
"""

# MOLT_META: stderr=exception_signature

import sys

print("no_site", sys.flags.no_site)
import molt_module_that_does_not_exist  # noqa: E402, F401
