"""Purpose: os.getcwd needs only filesystem read access."""
# MOLT_ENV: MOLT_CAPABILITY_TIER=none MOLT_CAPABILITIES=fs.read

import os

cwd = os.getcwd()
print(type(cwd).__name__)
print(os.path.isabs(cwd))
print(bool(cwd))
