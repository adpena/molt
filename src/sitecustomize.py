from __future__ import annotations

import sys

from molt.host_python import unsupported_frontend_python

# An unsupported interpreter cannot import the guard; the `molt` entry names
# the interpreter and the fix instead of a startup ImportError (HF-759).
if unsupported_frontend_python() is None:
    from molt.pytest_memory_guard_bootstrap import (
        observe_site_guard,
    )

    startup = observe_site_guard(__file__, tuple(sys.path))
