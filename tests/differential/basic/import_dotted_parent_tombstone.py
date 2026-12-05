import importlib
import importlib.machinery
import sys

parent_name = "_molt_parent_tombstone"
child_name = parent_name + ".child"
retained, meta_path = sys.modules, sys.meta_path
events = []


class Loader:
    def create_module(self, spec):
        events.append(("create", spec.name))

    def exec_module(self, parent):
        events.append(("exec", parent.__name__))
        sys.modules = {parent_name: parent, child_name: None}


class Finder:
    def find_spec(self, fullname, path, target):
        events.append(("find", fullname))
        if fullname == parent_name:
            return importlib.machinery.ModuleSpec(fullname, Loader(), is_package=True)


def builtin(fullname):
    return __import__(fullname, fromlist=("__name__",))


for entry in (importlib.import_module, builtin):
    events.clear()
    before = {}
    try:
        sys.modules, sys.meta_path = before, [Finder()]
        try:
            result = entry(child_name)
        except ModuleNotFoundError as error:
            assert sys.version_info >= (3, 13) and error.name == child_name
            if sys.version_info >= (3, 15):
                assert str(error) == f"import of {child_name} halted; None in sys.modules"
            else:
                assert str(error) == f"No module named {child_name!r}"
        else:
            assert sys.version_info < (3, 13) and result is None
        expected = [("find", parent_name), ("create", parent_name), ("exec", parent_name)]
        if (3, 13) <= sys.version_info < (3, 15):
            expected.append(("find", child_name))
        assert events == expected, events
        assert sys.modules is not before and sys.modules[child_name] is None
        assert child_name not in before and child_name not in retained
    finally:
        sys.meta_path, sys.modules = meta_path, retained

print("dotted parent tombstone protocol matched")
