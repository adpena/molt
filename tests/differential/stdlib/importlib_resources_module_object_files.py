# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: differential coverage for importlib resources module object files."""

import importlib.resources as resources
import res_parent as pkg

root = resources.files(pkg)
print(root.is_dir())
