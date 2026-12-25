"""Purpose: a module holds only the names that its source and the import system give it."""

import math
import sys

import _collections
import module_namespace_pkg as package


class Owner:
    """Stays bound to a runtime function until the runtime ends."""


def own(names):
    """The names of the module's source, and any name of the compiler."""
    return sorted(
        name for name in names if not name.startswith("__") or "molt" in name
    )


print(own(list(vars())))
print(own(list(globals())))
print(own(dir()))
print(own(vars(package)))
print(own(dir(package)))
print(own(package.names()))
print(own(vars(_collections)))
print(own(dir(_collections)))
print("_intrinsics" in sys.modules)

floor = math.floor
floor.__module__ = Owner()
print(math.floor is floor, type(floor.__module__).__name__, math.floor(2.5))
