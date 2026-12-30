"""Importable builtins for Molt.

Runtime publication owns primitive bindings; this facade supplies Python
wrappers and public metadata without a second bootstrap binding path.
"""

from __future__ import annotations

from _intrinsics import require_intrinsic as _require_intrinsic

# `builtins` must match CPython's public API surface; keep typing helpers out of the
# runtime module namespace.
if False:  # TYPE_CHECKING
    from typing import Any  # noqa: F401

    # The runtime publishes this name only for Python >= 3.13.
    PythonFinalizationError: type[RuntimeError]

# The canonical module initializer publishes runtime-backed builtins before
# module metadata or this Python body can recursively import another module.
# This facade only supplies Python-defined wrappers and public API metadata.
import sys as _sys

def input(prompt: object = "", /) -> str:
    intrinsic = _require_intrinsic("molt_input_builtin")
    return intrinsic(prompt)


def breakpoint(*args: object, **kws: object) -> object:
    hook = getattr(_sys, "breakpointhook", None)
    if hook is None:
        raise RuntimeError("sys.breakpointhook unavailable")
    return hook(*args, **kws)


# Complete construction metadata before sealing the public builtin role.
# Native callable metadata is readonly after finalization; initialization must
# propagate its original failure instead of exposing a partially initialized API.
# The runtime can run this body while sys's body is still running (a frame
# needs builtins); sys binds version_info last, so ask the target fact itself.
if _require_intrinsic("molt_sys_version_info")()[:2] >= (3, 13):
    breakpoint.__text_signature__ = "($module, /, *args, **kws)"  # type: ignore[attr-defined]
else:
    breakpoint.__text_signature__ = None  # type: ignore[attr-defined]
input.__text_signature__ = "($module, prompt='', /)"  # type: ignore[attr-defined]

_molt_function_set_builtin = _require_intrinsic("molt_function_set_builtin")
_molt_function_set_builtin(input)
_molt_function_set_builtin(breakpoint)
