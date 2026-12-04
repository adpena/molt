"""Schedule one holder and one waiter; never replace any lock or import function."""
import importlib
import importlib.abc
import importlib._bootstrap as bootstrap
from importlib.machinery import ModuleSpec
import json
import sys
import threading

def run(api, fail, *, use_trace=False):
    parent = "_molt_busy_child_spec"
    child = parent + ".leaf"
    if parent in sys.modules or child in sys.modules:
        raise RuntimeError("not a cold run")
    holder_ready = threading.Event()
    may_finish = threading.Event()
    waiter_attempt = threading.Event()
    acquire_code = bootstrap._ModuleLock.acquire.__code__
    callback_order = []
    holder_observed = []
    waiter_acquires = []
    results = {}
    modules = {}
    error = RuntimeError("controlled first loader failure")
    missing = object()

    class Finder(importlib.abc.MetaPathFinder, importlib.abc.Loader):
        def find_spec(self, fullname, path=None, target=None):
            if fullname in (parent, child):
                callback_order.append(["find", fullname == child, threading.current_thread().name])
                return ModuleSpec(fullname, self, is_package=fullname == parent)

        def create_module(self, spec):
            return None

        def exec_module(self, module):
            target = module.__name__ == child
            owner = threading.current_thread().name
            callback_order.append(["exec", target, owner])
            if target and owner == "holder":
                modules["first"] = module
                holder_observed.extend([sys.modules[child] is module, module.__spec__._initializing])
                holder_ready.set()
                if not may_finish.wait(5):
                    raise TimeoutError("controller failed to release holder")
                if fail:
                    raise error

    def profile(frame, event, arg):
        if event == "call" and frame.f_code is acquire_code and frame.f_locals["self"].name == child:
            m = sys.modules.get(child, missing)
            waiter_acquires.append("initializing" if getattr(getattr(m, "__spec__", None), "_initializing", False)
                                   else "absent" if m is missing else "tombstone" if m is None else "ready")
            waiter_attempt.set()

    set_observer = sys.settrace if use_trace else sys.setprofile

    def call(who):
        if who == "waiter":
            set_observer(profile)
        try:
            if who == "waiter" and api == "builtin":
                loaded = __import__(child, fromlist=("ignored",))
            else:
                loaded = importlib.import_module(child)
            results[who] = ("return", loaded)
        except BaseException as exc:
            results[who] = ("raise", exc)
        finally:
            if who == "waiter":
                set_observer(None)

    finder = Finder()
    sys.meta_path.insert(0, finder)
    h = threading.Thread(name="holder", target=call, args=("holder",), daemon=True)
    w = threading.Thread(name="waiter", target=call, args=("waiter",), daemon=True)
    try:
        h.start()
        if not holder_ready.wait(5):
            raise RuntimeError("holder never entered live initialization")
        w.start()
        if not waiter_attempt.wait(5):
            raise RuntimeError("waiter never requested child acquire")
        if (holder_observed != [True, True] or waiter_acquires != ["initializing"]
                or "waiter" in results or "holder" in results):
            raise RuntimeError("initializing child custody was not observed at acquire entry")
        may_finish.set()
        h.join(5)
        w.join(5)
        if h.is_alive() or w.is_alive():
            raise TimeoutError("module import did not finish")
        holder_kind, holder_value = results.get("holder", ("missing", None))
        waiter_kind, final = results.get("waiter", ("missing", None))
        registered = sys.modules.get(child, missing)
        attached = getattr(sys.modules[parent], "leaf", missing)
        return {"api": api, "holder_fails": fail,
                "holder": [holder_kind, holder_value is error, holder_value is modules["first"]],
                "waiter": [waiter_kind, final is modules["first"], registered is not missing and final is registered,
                           attached is not missing and final is attached,
                           None if waiter_kind == "return" else [type(final).__name__,str(final)]],
                "child_registered": registered is not missing, "child_attached": attached is not missing,
                "waiter_acquires": waiter_acquires, "callbacks": callback_order}
    finally:
        may_finish.set()
        if h.ident is not None:
            h.join(5)
        if w.ident is not None:
            w.join(5)
        if not h.is_alive() and not w.is_alive():
            sys.meta_path.remove(finder)
            sys.modules.pop(child, None)
            sys.modules.pop(parent, None)

if __name__ == "__main__":
    if not getattr(sys, "_is_gil_enabled", lambda: True)():
        raise RuntimeError("busy-child witness requires GIL-enabled CPython")
    print(json.dumps([run(api, fail, use_trace="trace" in sys.argv[1:]) for api in ("importlib","builtin") for fail in (False,True)],
                     separators=(",",":")))
