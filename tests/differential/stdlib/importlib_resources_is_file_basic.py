# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: differential coverage for importlib resources is file basic."""

import importlib.resources as resources

p = resources.files("res_parent").joinpath("res_pkg/data.txt")
print(p.is_file())
