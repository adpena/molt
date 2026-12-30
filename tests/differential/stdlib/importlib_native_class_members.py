# MOLT_ENV: MOLT_CAPABILITIES=fs.read,fs.write,env.read
"""Purpose: members the runtime supplies on importlib's classes match CPython.

The runtime owns these classes before any Python body runs. Each member
that `public_objects.toml` marks native is read here: its kind in the class
namespace, then its result.
"""

import importlib._bootstrap_external as external
import importlib.machinery as machinery
import os
import sys
import types
import warnings

ModuleSpec = machinery.ModuleSpec
BuiltinImporter = machinery.BuiltinImporter
FrozenImporter = machinery.FrozenImporter
PathFinder = machinery.PathFinder
FileFinder = machinery.FileFinder
SourceFileLoader = machinery.SourceFileLoader

NATIVE = {
    ModuleSpec: ("__eq__", "__init__", "__repr__", "cached", "parent", "has_location"),
    BuiltinImporter: ("find_spec", "create_module", "exec_module", "load_module"),
    FrozenImporter: ("find_spec", "create_module", "exec_module", "load_module"),
    PathFinder: (
        "find_spec",
        "_get_spec",
        "_path_hooks",
        "_path_importer_cache",
        "invalidate_caches",
    ),
    FileFinder: ("__init__", "__repr__", "find_spec", "invalidate_caches", "path_hook"),
    external._LoaderBasics: ("create_module", "exec_module"),
    external.SourceLoader: ("get_code",),
    external.FileLoader: ("__init__", "__eq__", "__hash__", "get_filename"),
    SourceFileLoader: (),
}
for cls, names in NATIVE.items():
    print(cls.__name__, [base.__name__ for base in cls.__bases__])
    for name in names:
        member = vars(cls).get(name)
        print(" ", name, hasattr(cls, name), type(member).__name__)

# The class body defines `__eq__` and no `__hash__`.
print("ModuleSpec hash", ModuleSpec.__hash__)


class Other:
    name = "a"

    @property
    def loader(self):
        print("loader read")
        return None


same = ModuleSpec("a", None)
print(same == ModuleSpec("a", None), same == ModuleSpec("b", None), same.__eq__(Other()))
print(same == ModuleSpec("a", None, is_package=True), same != ModuleSpec("a", None))

# ModuleSpec: `cached` derives from the origin once the spec has a location.
spec = ModuleSpec("pkg.leaf", None, origin="/x/leaf.py")
print(spec.parent, spec.cached, spec.has_location, repr(spec))
spec.has_location = 1
print(spec.has_location, os.path.basename(spec.cached).startswith("leaf."))
spec.cached = "elsewhere"
print(spec.cached, repr(spec))
for arguments in (("only",), ("a", None, "origin")):
    try:
        ModuleSpec(*arguments)
    except TypeError as error:
        print(error)
state = ModuleSpec("a", None, loader_state=[1], is_package=True)
print(state.loader_state, list(vars(state)), ModuleSpec(1, None).name)
print(ModuleSpec.__init__.__defaults__, ModuleSpec.__init__.__kwdefaults__)

# The builtin importer serves `sys`; its loader methods need no instance.
found = BuiltinImporter.find_spec("sys")
print(found.name, found.origin, found.loader is BuiltinImporter)
print(BuiltinImporter.find_spec("importlib_native_class_absent"))
try:
    BuiltinImporter.create_module(ModuleSpec("importlib_native_class_absent", None))
except ImportError as error:
    print(type(error).__name__, error.name, error)
created = BuiltinImporter.create_module(found)
print(type(created) is types.ModuleType, created.__name__)
print(BuiltinImporter.exec_module(created))

# `load_module` warns from `importlib._bootstrap` before it makes the spec.
if sys.version_info < (3, 15):
    for importer, name in ((BuiltinImporter, "time"), (FrozenImporter, "absent")):
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            try:
                print(importer.load_module(name).__name__)
            except ImportError as error:
                print(error)
        for item in caught:
            print(item.category.__name__, item.message, item.filename, item.lineno)
        with warnings.catch_warnings():
            # A filter with a plain text module needs no `re`.
            warnings.filters.insert(0, ("error", None, DeprecationWarning, "importlib._bootstrap", 0))
            try:
                importer.load_module(name)
            except DeprecationWarning as error:
                print("raised", error)

# A file loader is its class and its namespace.
loader = SourceFileLoader("a.b", "/x/b.py")
print(external.SourceLoader.__doc__, vars(loader))
print(loader.get_filename(), loader.get_filename("a.b"), loader.create_module(None))
twin = SourceFileLoader("a.b", "/x/b.py")
print(loader == twin, loader in [twin], hash(loader) == hash("a.b") ^ hash("/x/b.py"))
twin.extra = 1
print(loader == twin, loader == 1, loader != SourceFileLoader("a", "/x/b.py"))
for read in (loader.get_filename, loader.get_code):
    try:
        read("other")
    except ImportError as error:
        print(type(error).__name__, error.name, error)
try:
    loader.get_filename("a.b", 1)
except TypeError as error:
    print(error)

print(FrozenImporter.find_spec("importlib_native_class_absent"))
print(FrozenImporter.create_module(ModuleSpec("importlib_native_class_absent", None)))

root = os.path.join(os.getcwd(), "importlib_native_class_members_dir")
os.mkdir(root)
try:
    with open(os.path.join(root, "plain.txt"), "w") as handle:
        handle.write("data")
    print(PathFinder.find_spec("importlib_native_class_absent", [root]))
    print(PathFinder._get_spec("importlib_native_class_absent", [root]))
    print(PathFinder.invalidate_caches())
    finder = FileFinder(root)
    print(finder.path == root, repr(finder) == f"FileFinder({root!r})")
    print(finder.find_spec("importlib_native_class_absent"))
    print(finder.invalidate_caches())
    hook = FileFinder.path_hook()
    print(type(hook(root)) is FileFinder, hook(root).path == root)
    try:
        hook(os.path.join(root, "plain.txt"))
    except ImportError as error:
        print(type(error).__name__, os.path.basename(error.path))
finally:
    os.unlink(os.path.join(root, "plain.txt"))
    os.rmdir(root)
