"""Purpose: a program can run the two bootstrap modules again."""

import importlib
import importlib.machinery
import sys

# HF-1485: a loop over the two names does not build.
first = sys.modules.pop("_frozen_importlib")
second = importlib.import_module("_frozen_importlib")
print(second is first, second.__name__, sys.modules["_frozen_importlib"] is second)
sys.modules["_frozen_importlib"] = first

first = sys.modules.pop("_frozen_importlib_external")
second = importlib.import_module("_frozen_importlib_external")
print(second is first, second.__name__)
print(sys.modules["_frozen_importlib_external"] is second)
sys.modules["_frozen_importlib_external"] = first

print(importlib.machinery.BuiltinImporter.is_package("sys"))
print(importlib.machinery.BuiltinImporter.get_source("sys"))
print(importlib.machinery.PathFinder.find_spec("second_run_absent"))
print(importlib.import_module("keyword").__name__)
