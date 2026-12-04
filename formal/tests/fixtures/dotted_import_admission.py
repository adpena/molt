import importlib
import importlib.abc
from importlib import _bootstrap
from importlib.machinery import ModuleSpec
import json
import sys
from types import ModuleType

parent = "_molt_spec_parent_order"
child = parent + ".leaf"
real_lock = _bootstrap._get_module_lock
rows = []
trace_locks = globals().get("trace_locks", True)

class Hook(importlib.abc.MetaPathFinder, importlib.abc.Loader):
    def find_spec(self, fullname, path=None, target=None):
        if fullname in (parent, child):
            events.append(["find", fullname])
            if fullname == parent and mode == "parent_error":
                raise RuntimeError("parent refused")
            return ModuleSpec(fullname, self, is_package=fullname == parent)

    def create_module(self, spec):
        return None

    def exec_module(self, module):
        events.append(["exec", module.__name__])
        if module.__name__ == parent and mode == "publish_child":
            sys.modules[child] = supplied

def observe_lock(name):
    if name in (parent, child):
        events.append(["lock", name])
    return real_lock(name)

hook = Hook()
for admission in ("importlib", "builtin"):
    for mode in ("ordinary", "publish_child", "parent_error", "warm_parent"):
        events = []
        supplied = ModuleType(child)
        if mode == "warm_parent":
            ready = ModuleType(parent)
            ready.__path__ = []
            sys.modules[parent] = ready
        sys.meta_path.insert(0, hook)
        if trace_locks:
            _bootstrap._get_module_lock = observe_lock
        try:
            try:
                result = (importlib.import_module(child) if admission == "importlib"
                          else __import__(child, fromlist=("unused",)))
                label = "supplied" if result is supplied else (
                    "registered" if result is sys.modules.get(child) else "other")
            except RuntimeError as exc:
                label = [type(exc).__name__, str(exc)]
            rows.append({"admission": admission, "mode": mode,
                         "events": events, "result": label})
        finally:
            _bootstrap._get_module_lock = real_lock
            sys.meta_path.remove(hook)
            sys.modules.pop(child, None)
            sys.modules.pop(parent, None)
print(json.dumps({"version": sys.version.split()[0], "rows": rows},
                 sort_keys=True, separators=(",", ":")))
