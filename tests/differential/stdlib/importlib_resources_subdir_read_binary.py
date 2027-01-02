# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: differential coverage for importlib resources subdir read binary."""

import importlib.resources as resources

blob = resources.read_binary("res_parent.res_pkg", "data.txt")
print(blob.startswith(b"hello"))
