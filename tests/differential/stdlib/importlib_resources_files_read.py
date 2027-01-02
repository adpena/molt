# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: differential coverage for importlib resources files read."""

import importlib.resources as resources

files = resources.files("res_parent")
print(files.is_dir())
