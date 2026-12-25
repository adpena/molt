# ruff: noqa: E402 - the first statement reads the namespace.
ENTRY = [name for name in globals() if name.startswith("__")]
from .helper import ping
from probe_pkg.sibling import VALUE

print(ping(), VALUE)
print(ENTRY, __name__, __package__, __file__.rpartition("/")[2], __loader__ is None)
SPEC = (__spec__.name, __spec__.parent, __spec__.has_location)
print(*SPEC, getattr(__spec__, "_initializing", "absent"))
print("before-missing-helper")
import helper  # noqa: E402 - distinguish the completed self-imports from failure.

print("unexpected-import", helper)
