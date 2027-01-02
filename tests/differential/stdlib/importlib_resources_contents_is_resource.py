# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: differential coverage for importlib resources contents is resource."""

import importlib.resources as resources

names = list(resources.contents("res_parent"))
print("res_pkg" in names)
print(resources.is_resource("res_parent.res_pkg", "data.txt"))
