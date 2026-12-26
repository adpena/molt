# MOLT_ENV: MOLT_CAPABILITIES=fs.read,fs.write,env.read
"""Purpose: every `dir_fd` reader warns for a bool from 3.13, before the system call."""

import os
import warnings

CALLS = {
    "stat": lambda: os.stat("absent-name", dir_fd=True),
    "mkdir": lambda: os.mkdir("absent-name/x", dir_fd=True),
    "access": lambda: os.access("absent-name", os.F_OK, dir_fd=True),
    "chmod": lambda: os.chmod("absent-name", 0, dir_fd=True),
    "readlink": lambda: os.readlink("absent-name", dir_fd=True),
    "symlink": lambda: os.symlink("a", "absent-name/x", dir_fd=True),
    "utime": lambda: os.utime("absent-name", dir_fd=True),
}

for action in ("always", "error"):
    for name, call in CALLS.items():
        with warnings.catch_warnings(record=True) as seen:
            warnings.simplefilter(action)
            try:
                result = call()
            except Exception as error:
                result = type(error).__name__
        print(action, name, result)
        print("   ", [(w.category.__name__, str(w.message)) for w in seen])
