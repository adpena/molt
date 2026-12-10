"""Observe which exact built-in dict owns cold import writes after loader callbacks."""
import importlib
from importlib.machinery import ModuleSpec
import json
import sys
import types
from pathlib import Path
import subprocess
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "importlib.live_registry_writes"
RETIREMENT_MODES = ("retain-created", "replace-created", "retire-rebind")
NAME_MODES = ("insert-name-error", "insert-switch", "pop-switch", "set-switch", *RETIREMENT_MODES)
LEGACY_MODES = ("legacy-rebind", "legacy-rebind-error", "legacy-missing-entry",
                "legacy-readonly-loader", "legacy-metadata-error")
MODES = ("unchanged", "create-rebind", "exec-rebind", "exec-rebind-error")

def run(mode):
    name="_molt_registry_callback_observation_" + mode
    original=sys.modules
    alternate=original.copy()
    marker=RuntimeError("deliberate loader failure")
    events=[]
    created=types.ModuleType(name)
    replacement=types.ModuleType(name)
    class Loader:
        def create_module(self, spec):
            events.append(["create",sys.modules is original,name in original,name in alternate])
            if mode=="create-rebind":
                sys.modules=alternate
            return created
        def exec_module(self,module):
            events.append(["exec",sys.modules is original,original.get(name) is module,alternate.get(name) is module])
            if mode=="exec-rebind":
                alternate[name]=replacement
                sys.modules=alternate
            elif mode=="exec-rebind-error":
                alternate[name]=replacement
                sys.modules=alternate
                raise marker
    class Finder:
        def find_spec(self, fullname, path=None, target=None):
            if fullname!=name:
                return None
            events.append(["find",sys.modules is original])
            return ModuleSpec(name,Loader())
    finder=Finder()
    saved_pos=sys.meta_path[:]
    try:
        sys.meta_path.insert(0,finder)
        try:
            x=importlib.import_module(name)
        except RuntimeError as error:
            result=["error",error is marker]
        else:
            result=["return",x is created,x is replacement]
        return dict(mode=mode,events=events,result=result,
                    final=[sys.modules is alternate,original.get(name) is created,
                           alternate.get(name) is created,alternate.get(name) is replacement])
    finally:
        sys.meta_path[:]=saved_pos
        sys.modules=original
        original.pop(name,None)


def run_name(mode):
    import importlib.machinery as m
    import importlib._bootstrap as b
    name = '_molt_spec_callback_witness'
    original = sys.modules
    registries = [{}, {}]
    events, reads = [], 0
    class MarkerError(Exception): pass
    marker = MarkerError()
    from types import ModuleType
    class Created(ModuleType):
        def __del__(self):
            events.append("release-created")
            if mode == "retire-rebind":
                sys.modules = registries[1]
    substitution = ModuleType(name)
    class Loader:
        def create_module(self, spec):
            return Created(name) if mode in RETIREMENT_MODES else None
        def exec_module(self, module):
            events.append('exec')
            if mode in ("replace-created", "retire-rebind"):
                registries[0][name] = substitution
    class Spec(m.ModuleSpec):
        def __setattr__(self, k, v):
            if k == '_initializing':
                events.append('initializing:' + str(v))
            return super().__setattr__(k, v)
        def __getattribute__(self, k):
            nonlocal reads
            if k == 'name' and object.__getattribute__(self, '__dict__').get('_initializing') is True:
                reads += 1
                events.append('name:' + str(reads))
                if mode == 'insert-name-error' and reads == 1:
                    registries[0][name] = 'prior'
                    raise marker
                if (mode == 'insert-switch' and reads == 1 or
                    mode == 'pop-switch' and reads == 2 or
                    mode == 'set-switch' and reads == 3):
                    sys.modules = registries[1]
            return super().__getattribute__(k)
    spec = Spec(name, Loader())
    sys.modules = registries[0]
    try:
        try:
            ans = b._load_unlocked(spec)
        except Exception as exc:
            result = 'original-error' if exc is marker else type(exc).__name__
        else:
            if ans is substitution:
                result = "replacement"
            else:
                result = "module" if ans.__name__ == name else "unexpected"
        def slot(d):
            if name not in d:
                return "missing"
            if d[name] is substitution:
                return "replacement"
            return "prior" if d[name] == "prior" else "module"
        values = [slot(d) for d in registries]
        # A retained module can be finalized after this observation when
        # cyclic GC collects the fixture. Freeze the in-transaction trace.
        return dict(mode=mode, events=events.copy(), result=result, final=values)
    finally:
        sys.modules = original


def run_legacy(mode):
    """Use the real loader transaction, including its deprecated branch."""
    import importlib._bootstrap as bootstrap
    import warnings

    name = "_molt_legacy.probe"
    original = sys.modules
    registries = [{}, {}]
    trace = []
    marker = RuntimeError("intentional legacy loader or metadata failure")

    class Module(types.ModuleType):
        def __getattribute__(self, key):
            if key in {"__loader__", "__package__", "__name__", "__path__", "__spec__"}:
                trace.append("get:" + key)
            if key == "__package__" and mode == "legacy-metadata-error":
                raise marker
            return super().__getattribute__(key)

        def __setattr__(self, key, value):
            if key in {"__loader__", "__package__", "__spec__"}:
                trace.append("set:" + key)
            if key == "__loader__" and mode == "legacy-readonly-loader":
                raise AttributeError("read-only loader")
            return super().__setattr__(key, value)

    published = Module(name)

    class Loader:
        def create_module(self, spec):
            trace.append("create")
            return types.ModuleType(name)

        def load_module(self, key):
            trace.append("load")
            if mode in {"legacy-rebind", "legacy-rebind-error"}:
                sys.modules = registries[1]
            if mode != "legacy-missing-entry":
                sys.modules[key] = published
            sys.modules["later"] = object()
            if mode == "legacy-rebind-error":
                raise marker
            return object()  # The registry, not this return value, is authoritative.

    loader = Loader()
    spec = ModuleSpec(name, loader)
    metadata = None
    try:
        with warnings.catch_warnings(module=warnings):
            warnings.simplefilter("always", ImportWarning)
            warnings.showwarning = lambda message, category, *args, **kwargs: trace.append(category.__name__)
            sys.modules = registries[0]
            try:
                result = bootstrap._load_unlocked(spec)
            except Exception as error:
                outcome = "marker" if error is marker else type(error).__name__
            else:
                outcome = "registry-module" if result is published else "unexpected"
                attrs = vars(result)
                metadata = [attrs.get("__loader__") is loader, attrs.get("__package__"),
                            attrs.get("__spec__") is spec]
        return dict(mode=mode, minor=sys.version_info.minor, events=trace, result=outcome,
                    final=[name in registry for registry in registries],
                    order=["module" if key == name else key for key in sys.modules],
                    metadata=metadata)
    finally:
        sys.modules = original


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_import_registry_writes.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    inputs = ([{"mode": mode} for mode in (*MODES, *NAME_MODES)] +
              [{"mode": mode, "minor": sys.version_info.minor} for mode in LEGACY_MODES])
    expected = ([run(mode) for mode in MODES] + [run_name(mode) for mode in NAME_MODES] +
                [run_legacy(mode) for mode in LEGACY_MODES])
    with tempfile.TemporaryDirectory(prefix="molt-plain-registry-writes-") as folder:
        request = Path(folder) / "request.json"

        def replay(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8")
            return subprocess.run([executable, request], capture_output=True, text=True, timeout=10)

        observed = read_reply(executable, OP, replay(inputs), len(inputs))
        compare_rows(executable, OP, inputs, expected, observed)
        for bad in ({"mode": "finder-rebind"}, {"mode": 42}, {}, {"mode": LEGACY_MODES[0]},
                    {"mode": LEGACY_MODES[0], "minor": 11},
                    {"mode": LEGACY_MODES[0], "minor": 16},
                    {"mode": LEGACY_MODES[0], "minor": "15"}):
            reply = replay([bad])
            require_equal(executable, OP, bad, 2, reply.returncode, kind="protocol_error")
            require_equal(executable, OP, bad, "", reply.stdout, kind="protocol_output")
    here = Path(__file__).resolve()
    spec = here.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(executable, OP, inputs, expected, observed,
                          [here, here.with_name("conformance_evidence.py"),
                           spec / "Main.lean", spec / "ImportRegistryWrites.lean"])
    print(f"{len(inputs)} exact-dict cold-loader publication traces matched CPython {sys.version.split()[0]}; 7 malformed controls refused")


if __name__ == "__main__":
    main()
