# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: differential coverage for importlib resources read text basic."""

import importlib.resources as resources

text = resources.read_text("res_parent.res_pkg", "data.txt")
print(text.strip())
