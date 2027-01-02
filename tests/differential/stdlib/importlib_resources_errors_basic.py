# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: differential coverage for importlib resources errors basic."""

import importlib.resources as resources

try:
    resources.read_text("res_parent", "missing.txt")
except Exception as exc:
    print(type(exc).__name__)
