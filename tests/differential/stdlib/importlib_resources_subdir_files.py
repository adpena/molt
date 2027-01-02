# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: differential coverage for importlib resources subdir files."""

import importlib.resources as resources

root = resources.files("res_parent.res_pkg")
print(root.is_dir())
print(any(p.name == "data.txt" for p in root.iterdir()))
