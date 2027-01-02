# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: differential coverage for importlib resources traversal basic."""

import importlib.resources as resources

root = resources.files("res_parent")
print(root.is_dir())
print(any(p.name == "res_pkg" for p in root.iterdir()))
