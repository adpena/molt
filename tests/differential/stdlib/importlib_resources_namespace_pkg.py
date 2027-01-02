# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: differential coverage for importlib resources namespace pkg."""

import importlib.resources as resources

root = resources.files("res_parent.ns_pkg")
print(root.is_dir(), [p.name for p in root.iterdir() if p.name == "data.txt"])
print(root.joinpath("data.txt").read_text())
