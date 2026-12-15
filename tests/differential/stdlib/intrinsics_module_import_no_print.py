"""Purpose: resolve stdout without calling print or writing to the stream."""

import sys

if sys.implementation.name == "molt":
    import _intrinsics

    resolve = _intrinsics.require_intrinsic
    stream = resolve("molt_sys_stdout", globals())()
else:
    stream = sys.stdout

if stream is not sys.stdout or type(stream).__name__ != "TextIOWrapper":
    raise RuntimeError("wrong stdout stream")
