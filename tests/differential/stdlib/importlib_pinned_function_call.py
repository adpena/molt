"""Purpose: a call of a Python function of a native import class runs its
pinned module, and the function keeps its identity."""

import sys

builtin, frozen, finder = sys.meta_path
held = finder._path_hooks
held.mark = "kept"
descriptor = vars(finder)["_path_hooks"]
print(held.__name__, type(held).__name__, held.__defaults__)

print(type(held(".")).__name__)
print(finder._path_hooks is held, vars(finder)["_path_hooks"] is descriptor, held.mark)
print(held.__code__.co_name, held.__code__.co_varnames[:1], held.__globals__["__name__"])
try:
    held()
except TypeError as error:
    print(error)

# The decorator of `is_package` checks the name before the body runs.
print(builtin.is_package("sys"), builtin.get_code("sys"))
try:
    builtin.get_source("importlib_pinned_function_absent")
except ImportError as error:
    print(error, error.name)
