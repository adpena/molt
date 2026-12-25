"""Purpose: a module holds only the names that its source and the import system give it."""

import math
import sys

import _collections
import module_namespace_pkg as package


class Owner:
    """Runs Python again while the runtime releases its functions."""

    def __del__(self):
        math.ceil(1.5)


for module in (sys.modules["__main__"], package, _collections):
    names = [name for name in vars(module)]
    print(module.__name__, sorted(names))
    print(sorted(names) == sorted(dir(module)))
print(sorted(package.names()))
print("_intrinsics" in sys.modules)

floor = math.floor
floor.__module__ = Owner()
print(math.floor is floor, type(floor.__module__).__name__, math.floor(2.5))
