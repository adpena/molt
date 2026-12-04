"""A missing package can publish its child into a replacement registry."""
import importlib
import importlib.machinery
import sys
import types

package = "_molt_registry_dotted_parent"
name = package + ".child"
retained = sys.modules
meta_path = sys.meta_path
events = []


class ParentLoader:
    def create_module(self, spec):
        return None

    def exec_module(self, parent):
        assert sys.modules[package] is parent
        events.append("exec parent")
        sys.modules = {package: parent, name: child}


class Finder:
    def find_spec(self, fullname, path, target):
        events.append(fullname)
        assert fullname == package and path is None and target is None
        return importlib.machinery.ModuleSpec(fullname, ParentLoader(), is_package=True)


def builtin_import(fullname):
    return __import__(fullname, fromlist=("__name__",))


for entry in (importlib.import_module, builtin_import):
    before = {}
    child = types.ModuleType(name)
    events.clear()
    try:
        sys.modules = before
        sys.meta_path = [Finder()]
        assert entry(name) is child
        assert events == [package, "exec parent"], events
        assert sys.modules is not before and sys.modules[name] is child
        assert name not in before and name not in retained
    finally:
        sys.meta_path = meta_path
        sys.modules = retained

class PathRebindingParent(types.ModuleType):
    @property
    def __path__(self):
        events.append("path")
        sys.modules = {package: self, name: child}
        return []


for entry in (importlib.import_module, builtin_import):
    before = {}
    child = types.ModuleType(name)
    parent = PathRebindingParent(package)
    parent.__spec__ = importlib.machinery.ModuleSpec(package, None, is_package=True)
    before[package] = parent
    events.clear()
    try:
        sys.modules = before
        sys.meta_path = []
        try:
            assert entry(name) is child
        except ModuleNotFoundError as error:
            assert sys.version_info < (3, 13) and error.name == name
        else:
            assert sys.version_info >= (3, 13)
        assert events == ["path"], events
        assert sys.modules is not before and sys.modules[name] is child
    finally:
        sys.meta_path = meta_path
        sys.modules = retained

print("dotted registry rebinding matched")
