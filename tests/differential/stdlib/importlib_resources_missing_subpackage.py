# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: differential coverage for importlib resources missing subpackage."""

import importlib.resources as resources

try:
    resources.files("res_parent.missing")
except Exception as exc:
    print(type(exc).__name__, getattr(exc, "name", None))
