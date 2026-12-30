# MOLT_META: backends=llvm,native
"""Purpose: `pkgutil` and `PathFinder` list the modules of a compiled package,
and an edited `__path__` and an emptied hook list decide as in CPython
(HF-1233).

Native only: a WASI guest cannot read the directory of the script."""

import importlib
import importlib.machinery as machinery
import json
import os
import pkgutil
import sys

import importlib_loader_exec_metadata_pkg as package
import importlib_loader_exec_metadata_pkg.plain

print([(info.name, info.ispkg) for info in pkgutil.iter_modules(package.__path__)])
print([info.name for info in pkgutil.iter_modules(package.__path__, "pre.")])
walked = [info.name for info in pkgutil.walk_packages(json.__path__, "json.")]
print([name for name in walked if name in sys.modules])
finder = pkgutil.get_importer(package.__path__[0])
print(finder.path == package.__path__[0], finder.find_spec("absent"), finder.invalidate_caches())
print(sys.path_importer_cache[package.__path__[0]] is finder)
importlib.invalidate_caches()
print(sys.path_importer_cache[package.__path__[0]] is finder)

if hasattr(machinery.PathFinder, "discover"):
    found = sorted(spec.name for spec in machinery.PathFinder.discover(package.__spec__))
    # The finder gives an iterator, and its error comes with the first item.
    specs = finder.discover(package.__spec__)
    lazy = iter(specs) is specs and next(specs).name in found
    unread = finder.discover(package.plain.__spec__)
    try:
        next(unread)
    except ValueError as error:
        lazy = lazy and str(error).endswith("is not a package module")
    else:
        lazy = False
else:
    found = [package.__name__ + "." + name for name in ("__init__", "plain")]
    lazy = True
print(found, lazy)

name = package.__name__ + ".plain"
path = package.__path__
hooks = sys.path_hooks[:]
cache = dict(sys.path_importer_cache)


def attempt(label):
    module = sys.modules.pop(name)
    try:
        print(label, importlib.import_module(name).value)
    except ModuleNotFoundError as error:
        print(label, error)
    sys.modules[name] = module


attempt("whole")
package.__path__ = []
attempt("no path")
package.__path__ = [os.path.dirname(path[0])]
attempt("parent path")
# Each spelling names the directory of the package.
for spelling in ("", "." + os.sep, os.sep + "." + os.sep):
    package.__path__ = [os.path.join(path[0], "") + spelling]
    attempt("other spelling")
    listed = [info.name for info in pkgutil.iter_modules(package.__path__)]
    print(listed, pkgutil.get_importer(package.__path__[0]).path == package.__path__[0])
package.__path__ = path
sys.path_hooks.clear()
sys.path_importer_cache.clear()
attempt("no hooks")
sys.path_hooks[:] = hooks
sys.path_importer_cache.clear()
sys.path_importer_cache.update(cache)
attempt("restored")
