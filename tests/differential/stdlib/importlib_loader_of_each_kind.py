# MOLT_META: backends=llvm,native
"""Purpose: each default finder answers for its own kind of module, and its
answer decides the loader (HF-1233). An explicit path decides the search, and
`sys.path` holds the directory of the script.

Native only: a WASI guest cannot read the directory of the script."""

import _io
import builtins
import importlib.machinery as machinery
import json.decoder
import os
import pkgutil
import sys

import importlib_loader_exec_metadata_pkg.plain
import importlib_path_identity_ns.child

here = os.path.dirname(os.path.abspath(__file__))
package = importlib_loader_exec_metadata_pkg
finders = (machinery.BuiltinImporter, machinery.FrozenImporter, machinery.PathFinder)


def describe(name, spec):
    if spec is None:
        print(name, None)
        return
    loader = spec.loader
    kind = getattr(loader, "__name__", type(loader).__name__)
    print(name, kind, spec.has_location, spec.submodule_search_locations is None)
    if type(loader) is machinery.SourceFileLoader:
        print(" ", loader.name, loader.path == spec.origin, sorted(vars(loader)))


for module in (
    sys.modules["json"],
    json.decoder,
    package,
    package.plain,
    importlib_path_identity_ns,
    importlib_path_identity_ns.child,
    sys,
    builtins,
    _io,
):
    describe(module.__spec__.name, module.__spec__)
    print(" ", module.__loader__ is module.__spec__.loader)

print("main", type(__loader__).__name__, __spec__, __loader__.name)
print(os.path.basename(__loader__.path), __loader__.path == os.path.abspath(__file__))

for finder in finders:
    for name in ("json", "sys", package.__name__, "importlib_no_such_module"):
        describe(f"{finder.__name__} {name}", finder.find_spec(name))

# A given path decides, for a submodule and for a top-level name.
find = machinery.PathFinder.find_spec
stdlib = os.path.dirname(os.path.dirname(json.__file__))
describe("submodule", find(package.__name__ + ".plain", package.__path__))
describe("other name", find("plain", package.__path__))
describe("no parent path", find(package.__name__ + ".plain", [here]))
describe("foreign", find("json", ["/no/such/directory"]))
describe("package path", find("json", package.__path__))
describe("stdlib", find("json", sys.path))
describe("stdlib child", find("json.decoder", json.__path__))
describe("program", find(package.__name__, sys.path))
describe("plain directory", find("importlib_path_identity_ns", [here]))
print(sys.path[0] == here, stdlib in sys.path, "" in sys.path)

# No finder knows the program entry, and an import does not start it again.
describe("entry", find("__main__"))
describe("entry on a path", find("__main__", [here]))
entry = sys.modules.pop("__main__")
try:
    import __main__
except ModuleNotFoundError as error:
    print(error, error.name)
sys.modules["__main__"] = entry

names = {info.name: info.ispkg for info in pkgutil.iter_modules()}
print(names[package.__name__], names["json"], "importlib_path_identity_ns" in names)

# Without its finder a source module does not exist.
for finder in finders:
    at = sys.meta_path.index(finder)
    del sys.meta_path[at]
    for name in ("json", "sys"):
        saved = sys.modules.pop(name)
        try:
            __import__(name)
            print(finder.__name__, name, "found")
        except ModuleNotFoundError as error:
            print(finder.__name__, error)
        finally:
            sys.modules[name] = saved
    sys.meta_path.insert(at, finder)

# `sys` and `builtins` do not initialize twice. A second module has what the
# definition holds, without the state of the interpreter.
for name in ("sys", "builtins"):
    saved = sys.modules.pop(name)
    try:
        again = __import__(name)
        held = sys.modules.get(name) is again
    finally:
        sys.modules[name] = saved
    print(name, again is saved, held, again.__doc__ == saved.__doc__, again.__spec__.name)
    print([key in vars(again) for key in ("exit", "path", "modules", "len", "int", "open")])

# An import runs a member that the program replaced, in a class or an instance.
name = package.__name__ + ".plain"
entry = sys.path_importer_cache[package.__path__[0]]
log = []


def logged(label, original):
    def call(*args):
        log.append(label)
        return original(*args)

    return call


def reimport():
    log.clear()
    saved = sys.modules.pop(name)
    __import__(name)
    print(log, sys.modules[name] is not saved, sys.modules[name].value)
    sys.modules[name] = saved


for owner, member in (
    (machinery.BuiltinImporter, "find_spec"),
    (machinery.FrozenImporter, "find_spec"),
    (machinery.PathFinder, "find_spec"),
    (machinery.PathFinder, "_get_spec"),
    (machinery.PathFinder, "_path_importer_cache"),
    (entry, "find_spec"),
    (machinery.SourceFileLoader, "create_module"),
    (machinery.SourceFileLoader, "exec_module"),
):
    replacement = logged(member, getattr(owner, member))
    own = vars(owner).get(member)
    setattr(owner, member, staticmethod(replacement) if own else replacement)
    reimport()
    if own:
        setattr(owner, member, own)
    else:
        delattr(owner, member)
reimport()

# The hooks run only for an entry that has no finder yet. A top-level name and a
# subclass read the same members.
del sys.path_importer_cache[package.__path__[0]]
own = vars(machinery.PathFinder)["_path_hooks"]
machinery.PathFinder._path_hooks = staticmethod(lambda path: log.append("hooks"))
log.clear()
print("no hooks", find(name, package.__path__), log)
machinery.PathFinder._path_hooks = own
del sys.path_importer_cache[package.__path__[0]]


class Blind(machinery.PathFinder):
    @classmethod
    def _path_importer_cache(cls, path):
        return None


print("subclass", Blind.find_spec("json"), Blind.find_spec(name, package.__path__))
own = vars(machinery.PathFinder)["_path_importer_cache"]
machinery.PathFinder._path_importer_cache = classmethod(lambda cls, path: None)
print("top level", find("json"))
machinery.PathFinder._path_importer_cache = own
describe("restored", find(name, package.__path__))
