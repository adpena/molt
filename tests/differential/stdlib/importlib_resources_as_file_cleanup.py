# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: differential coverage for importlib resources as file cleanup."""

import importlib.resources as resources

with resources.as_file(resources.files("res_parent").joinpath("res_pkg/data.txt")) as path:
    print(path.exists())
print(path.exists())
