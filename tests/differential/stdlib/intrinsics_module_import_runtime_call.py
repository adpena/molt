"""Purpose: the runtime stdout accessor resolves the same stream as sys.stdout."""

import sys

if sys.implementation.name == "molt":
    import _intrinsics

    resolve = _intrinsics.require_intrinsic
    resolved = resolve("molt_sys_stdout", globals())
    stream = resolved()
else:
    stream = sys.stdout

print(stream is sys.stdout)
print(type(stream).__name__)
