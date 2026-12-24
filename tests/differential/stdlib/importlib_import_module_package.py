"""Purpose: importlib imports a pinned package, its child, and refuses a missing one."""

import importlib
import importlib.machinery
import importlib.util
import sys

spec_before = sys.__spec__
finders = list(sys.meta_path)

email = importlib.import_module("email")
print(email.__name__, email is sys.modules["email"], email.__all__)
errors = importlib.import_module(".errors", "email")
print(errors.__name__, errors is email.errors, errors.MessageError.__mro__)

for name in ("molt_no_such_module", "email.molt_no_such_module"):
    try:
        importlib.import_module(name)
    except ModuleNotFoundError as error:
        print(type(error).__name__, error, error.name)

for name in ("email", "email.errors"):
    spec = importlib.util.find_spec(name)
    print(spec.name, spec.parent, spec is sys.modules[name].__spec__)
    print(type(spec) is importlib.machinery.ModuleSpec)
    print(spec.submodule_search_locations is not None)
spec = importlib.util.find_spec("csv")
print(spec.name, repr(spec.parent), spec.submodule_search_locations, "csv" in sys.modules)
print(importlib.util.find_spec("molt_no_such_module"))
try:
    importlib.util.find_spec("molt_no_such_module.child")
except ModuleNotFoundError as error:
    print(type(error).__name__, error, error.name)

print(sys.__spec__ is spec_before)
print([a is b for a, b in zip(finders, sys.meta_path, strict=True)])
