"""The intrinsic resolver of a compiled program.

The compiler binds these names to runtime functions at build. A host interpreter
gets them from ``src/_intrinsics.py``.
"""

from _intrinsics import load_intrinsic, require_intrinsic, runtime_active
