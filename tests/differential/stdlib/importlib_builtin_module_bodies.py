"""Purpose: `BuiltinImporter.exec_module` asks the module itself whether its
body has run, and no entry of `sys.modules` decides it (HF-1233)."""

import importlib
import importlib.machinery as machinery
import importlib.util
import itertools
import sys
import time
import types

importer = machinery.BuiltinImporter


def fresh(name="time"):
    return importlib.util.module_from_spec(importer.find_spec(name))


# The usual recipe: publish the module, then run its body.
for original in (time, itertools):
    name = original.__name__
    module = fresh(name)
    sys.modules[name] = module
    print(name, importer.exec_module(module), module is original)
    print(sorted(set(vars(original)) - set(vars(module))))
    sys.modules[name] = original

module = fresh()
importer.exec_module(module)
print("not published", module.sleep is not None, sys.modules["time"] is time)
del module.sleep
importer.exec_module(module)
print("second time", hasattr(module, "sleep"))

# `create_module` binds the body. The spec of the module does not.
module = fresh()
module.__spec__ = None
importer.exec_module(module)
print("no spec", hasattr(module, "sleep"))
module = fresh()
module.__spec__.name = "itertools"
importer.exec_module(module)
print("other spec", hasattr(module, "sleep"), hasattr(module, "chain"))
for bare in (types.ModuleType("time"), types.SimpleNamespace()):
    bare.__spec__ = importer.find_spec("time")
    print("bare", importer.exec_module(bare), hasattr(bare, "sleep"))

# A module that an import filled does not run again.
kept = time.sleep
del time.sleep
print("reload", importlib.reload(time) is time, hasattr(time, "sleep"))
time.sleep = kept
for module in (sys, sys.modules["builtins"]):
    print(module.__name__, importer.exec_module(module))

try:
    importer.create_module(machinery.ModuleSpec("json", importer))
except ImportError as error:
    print(type(error).__name__, error, error.name)
if hasattr(importer, "load_module"):
    import warnings

    warnings.simplefilter("ignore")
    loaded = importer.load_module("time") is time
else:
    loaded = True
print("load_module", loaded)
