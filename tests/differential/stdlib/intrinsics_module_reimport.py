"""Purpose: a second execution of the resolver module still resolves, and no program supplies its callables."""

import builtins
import sys

if sys.implementation.name == "molt":
    assert "_intrinsics" not in sys.modules
    import _intrinsics

    del sys.modules["_intrinsics"]
    builtins._molt_intrinsics = {"molt_sys_stdout": lambda: "supplied"}
    import _intrinsics

    stream = _intrinsics.require_intrinsic("molt_sys_stdout")()
    assert _intrinsics.load_intrinsic("_molt_sys_stdout") is None
else:
    stream = sys.stdout

print(stream is sys.stdout)
