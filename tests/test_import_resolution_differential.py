"""CPython differential for module resolution (HF-938, discovery slice 1a).

The contract is "Discovery and entry resolution contract" in
docs/design/rust_compiler_pipeline.md. The oracle is the target minor's own
CPython: ``importlib.machinery.PathFinder`` over the same ordered roots, after
the modules its isolated startup has already imported. Molt resolves the same roots with the production filesystem operation and the
native development build's selected producer.

Two universes:

- the pinned stdlib: every module name in the target's ``Lib``, its
  ``lib-dynload`` and its builtin modules, resolved by Molt from its stdlib root;
- program roots: each directory that holds programs under ``tests/differential``
  and ``tests/benchmarks/apps``. CPython puts the script's directory first on
  ``sys.path``, so a program module can shadow a stdlib module.

A difference is either one of the contract's stated exceptions or a defect.
"""

from __future__ import annotations

import json
import os
import subprocess
import time
from collections import Counter
from collections.abc import Callable
from pathlib import Path

import pytest

from molt.backend_protocol_generated import (
    ProgramFilesystemResult,
    ProgramRootKind,
    ProgramRootPath,
)
from molt.cli.syntax_facts import (
    close_producer_host,
)
from molt.cli.module_graph import _upstream_lib
from molt.cli.module_registry import RUNTIME_BUILTIN_MODULES
from molt.cli.module_resolution import _stdlib_root_path
from molt._python_release_generated import CPYTHON_C_MODULES
from molt._stdlib_members_generated import STDLIB_INDEX
from molt.target_python import TargetPythonVersion, _parse_target_python_version
from molt.target_python_policy import REQUIRED_TARGET_PYTHON_SHORT_VERSIONS
from tests.test_molt_discovery_syntax import _cpython
from tests.namespace_summary_test_support import discover_filesystem

ROOT = Path(__file__).resolve().parents[1]

pytestmark = [
    pytest.mark.usefixtures("host_syntax_facts"),
    pytest.mark.parametrize(
        "target",
        tuple(map(_parse_target_python_version, REQUIRED_TARGET_PYTHON_SHORT_VERSIONS)),
        ids=lambda target: target.short,
    ),
]

# Reads {"roots": [...]} on stdin; an empty list selects the target's own Lib.
# Prints one JSON row per module: name, kind, tagged file, package, portions.
_ORACLE = r"""
import sys
STARTUP = dict(sys.modules)
import importlib.machinery as machinery, importlib.util as util, json, os, sysconfig
request = json.loads(sys.stdin.read())
lib = sysconfig.get_paths()["stdlib"]
dynload = os.path.join(lib, "lib-dynload")
program = request["roots"]
tags = [(os.path.realpath(r), "root") for r in program]
tags += [(os.path.realpath(dynload), "dynload"), (os.path.realpath(lib), "stdlib")]
path = [*program, lib, dynload]
def tag(origin):
    if origin is None:
        return None
    real = os.path.realpath(origin)
    for base, name in tags:
        if real.startswith(base + os.sep):
            return name + ":" + os.path.relpath(real, base)
    return "other:" + real
names = set()
for base in program or [lib, dynload]:
    for current, dirs, files in os.walk(base):
        rel = os.path.relpath(current, base)
        parts = () if rel == "." else tuple(rel.split(os.sep))
        if not all(p.isidentifier() for p in parts):
            dirs[:] = []
            continue
        dirs[:] = sorted(
            d for d in dirs if d.isidentifier() and d not in ("site-packages", "__pycache__")
        )
        if parts:
            names.add(".".join(parts))
        for file in files:
            for suffix in machinery.all_suffixes():
                if file.endswith(suffix):
                    stem = file[: -len(suffix)]
                    if stem == "__init__":
                        pass
                    elif stem.isidentifier():
                        names.add(".".join((*parts, stem)))
                    break
build_data = None
if not program:
    names.update(sys.builtin_module_names)
    if os.name == "posix":
        # get_paths() loaded this exact interpreter's generated build table.
        module = sys.modules.get(sysconfig._get_sysconfigdata_name())
        if module and isinstance(getattr(module, "build_time_vars", None), dict):
            build_data = tag(module.__file__)
specs = {}
# A namespace path recomputes from sys.modules and this process's sys.path when
# read later; keep the portions PathFinder found, as an import would bind them.
locations_of = {}
def find(name):
    if name in specs:
        return specs[name]
    parent, _, _ = name.rpartition(".")
    if name in STARTUP and name != "__main__":
        spec = STARTUP[name].__spec__
    elif not parent and name in sys.builtin_module_names:
        spec = machinery.BuiltinImporter.find_spec(name)
    elif parent:
        owner = find(parent)
        locations = locations_of.get(parent)
        if locations is None:
            spec = None
        else:
            # A namespace child reads its parent from sys.modules. Bind the
            # module the import system would create, without executing it.
            if parent not in sys.modules:
                sys.modules[parent] = util.module_from_spec(owner)
            spec = machinery.PathFinder.find_spec(name, list(locations))
    else:
        spec = machinery.PathFinder.find_spec(name, path)
    specs[name] = spec
    if spec is not None and spec.submodule_search_locations is not None:
        found = spec.submodule_search_locations
        locations_of[name] = list(getattr(found, "_path", found))
    return spec
def kind(spec):
    if spec is None:
        return "absent"
    if spec.origin in (None, "namespace") and spec.submodule_search_locations is not None:
        return "namespace"
    if spec.origin in ("built-in", "frozen") or not spec.has_location:
        return "builtin"
    if spec.origin.endswith(tuple(machinery.EXTENSION_SUFFIXES)):
        return "extension"
    if spec.origin.endswith(tuple(machinery.BYTECODE_SUFFIXES)):
        return "bytecode"
    return "source"
for name in sorted(names):
    try:
        spec = find(name)
        k = kind(spec)
    except Exception as error:
        print(json.dumps([name, "error:" + type(error).__name__, str(error)[:200], False, []]))
        continue
    portions = []
    if spec is not None and spec.submodule_search_locations is not None and k == "namespace":
        portions = [tag(p) for p in locations_of[name]]
    origin = None if k in ("absent", "namespace", "builtin") else tag(spec.origin)
    package = spec is not None and spec.submodule_search_locations is not None
    if k == "source" and not package and origin == build_data == "stdlib:" + name + ".py":
        k = "sysconfig-build-data"
    print(json.dumps([name, k, origin, package, portions]))
"""

type Row = tuple[str, str | None, bool, tuple[str, ...]]


def _oracle(target: TargetPythonVersion, roots: list[Path]) -> dict[str, Row]:
    try:
        # -S, as the contract states: site, .pth files and sitecustomize take
        # no part in resolution (E3), so no site import may freeze a module.
        output = _cpython(
            target,
            _ORACLE,
            json.dumps({"roots": [str(root) for root in roots]}),
            site=False,
        )
    except subprocess.CalledProcessError as error:
        pytest.fail(f"CPython oracle failed for {roots}:\n{error.stderr}")
    rows: dict[str, Row] = {}
    for line in output.splitlines():
        name, kind, origin, package, portions = json.loads(line)
        rows[name] = (kind, origin, package, tuple(portions))
    return rows


def _rust_rows(
    result: ProgramFilesystemResult,
    roots: list[tuple[ProgramRootKind, Path]],
    tag: Callable[[Path], str],
) -> dict[str, Row]:
    def path(location: ProgramRootPath | None) -> str:
        assert location is not None
        return tag(roots[location.root][1] / location.relative_path)

    rows: dict[str, Row] = {}
    for name, module in zip(result.module_names, result.modules, strict=True):
        kind = module.kind
        if kind in ("source", "package"):
            row = ("source", path(module.location), kind == "package", ())
        elif kind == "namespace":
            row = ("namespace", None, True, tuple(map(path, module.portions)))
        elif kind == "extension":
            row = ("extension", path(module.location), False, ())
        else:
            row = ("builtin", None, False, ())
        rows[name] = row
    return rows


def _resolution_roots(
    target: TargetPythonVersion, roots: list[Path]
) -> list[tuple[ProgramRootKind, Path]]:
    return [
        *(("program", root.resolve()) for root in roots),
        ("stdlib", _stdlib_root_path()),
        ("upstream", _upstream_lib(target).lib),
    ]


def _rust(
    target: TargetPythonVersion,
    names: list[str],
    roots: list[Path],
) -> dict[str, Row]:
    search = _resolution_roots(target, roots)
    bases = [(path, "root" if kind == "program" else "stdlib") for kind, path in search]

    def tag(path: Path) -> str:
        real = path.resolve()
        for base, label in bases:
            if real.is_relative_to(base):
                return f"{label}:{real.relative_to(base)}"
        return f"other:{real}"

    # Provider selection and reachability are separate claims. Constructing
    # an executable with every module as an import forces the entire Lib
    # call graph into memory before answering a single location query.
    if not names:
        return {}
    result = discover_filesystem(target, tuple(names), search)
    assert result is not None
    answered = _rust_rows(result, search, tag)
    for name, entry in zip(names, result.entries, strict=True):
        if entry.module is not None:
            assert result.module_names[entry.module] == name and entry.refusal is None
            continue
        assert name not in answered
        if name in RUNTIME_BUILTIN_MODULES:
            assert entry.refusal is None
            answered[name] = ("builtin", None, False, ())
            continue
        error = entry.refusal
        assert error is not None, f"bare absence for {name}"
        assert error.module is None and error.kind == "module_not_found_error"
        assert error.name == name and error.message == f"No module named '{name}'"
        answered[name] = ("module_not_found_error", error.name, False, ())
    return answered


UNAVAILABLE = "unavailable (HF-1166)"
PACKAGE_DATA = "package data, not carried"

# Stdlib names the contract's stated map excludes by name.
_STATED_ABSENT = {
    "__hello__": "CPython test-only, excluded",
    "__phello__": "CPython test-only, excluded",
    "__phello__.spam": "CPython test-only, excluded",
    "_testinternalcapi": "CPython test-only, excluded",
    "_xxtestfuzz": "CPython test-only, excluded",
    "xxsubtype": "CPython test-only, excluded",
    "_missing_stdlib_info": "absent by design",
}

# Classes the contract states; they count in the summary, not as failures.
_STATED = {"E4", "E6", UNAVAILABLE, PACKAGE_DATA, *_STATED_ABSENT.values()}


def _classify(
    name: str, expected: Row, actual: Row, target: TargetPythonVersion
) -> str | None:
    """None for agreement, a stated class, or the defect class."""
    if expected == actual:
        return None
    kind, origin, _package, portions = expected
    if kind.startswith("error:"):
        return "oracle-error"
    if actual[0].startswith("error:"):
        return "subject-error"
    if actual[0] == "module_not_found_error":
        if actual[1] != name:
            return "wrong-missing-provider"
        if kind in ("builtin", "extension") and name in CPYTHON_C_MODULES[target.short]:
            # E4 allows a named refusal only for an unmapped C module. A
            # lost SDK mapping or a user extension is still a failure.
            sdk = _stdlib_root_path().joinpath(*name.split("."))
            if (
                (origin or "").startswith("root:")
                or sdk.with_suffix(".py").is_file()
                or (sdk / "__init__.py").is_file()
            ):
                return "missing"
            return "E4"
        actual = ("absent", None, False, ())
        if expected == actual:
            return None
    if kind == "sysconfig-build-data":
        return "E4" if actual[0] == "absent" else "host-build-data"
    if actual[0] == "absent":
        if name in _STATED_ABSENT:
            return _STATED_ABSENT[name]
        parts = name.split(".")
        ancestry = {".".join(parts[:n]) for n in range(1, len(parts) + 1)}
        # The release index is the one authority for owned absences; a
        # data directory takes the class of its package.
        if ancestry & STDLIB_INDEX[target.short].missing:
            return UNAVAILABLE
        if kind == "namespace" and all(p.startswith("stdlib:") for p in portions):
            return PACKAGE_DATA
    # E4: CPython's C modules and startup modules map to Molt's stdlib
    # sources and Rust intrinsics.
    if kind in ("builtin", "extension") and (
        actual[0] == "builtin"
        or (actual[0] == "source" and (actual[1] or "").startswith("stdlib:"))
    ):
        return "E4"
    # E6: an extension under a program root loads only from an admitted package.
    if kind == "extension" and (origin or "").startswith("root:"):
        return "E6"
    if actual[0] == "absent":
        return "missing"
    if kind == "absent":
        return "extra"
    if kind != actual[0]:
        return "kind"
    if origin != actual[1]:
        return "file"
    return "portions"


def _program_roots() -> list[Path]:
    programs = [
        *(ROOT / "tests/differential").rglob("*.py"),
        *(ROOT / "tests/benchmarks/apps").glob("*.py"),
    ]
    return sorted({path.parent for path in programs})


def _defects(target: TargetPythonVersion, roots: list[Path]) -> Counter[str]:
    expected = _oracle(target, roots)
    started = time.perf_counter()
    try:
        actual = _rust(target, sorted(expected), roots)
    finally:
        close_producer_host()
    print(
        f"rust subject: {len(expected)} names in {time.perf_counter() - started:.2f} s"
    )
    classes: Counter[str] = Counter()
    for name, row in expected.items():
        if verdict := _classify(name, row, actual[name], target):
            if verdict == "E4" and actual[name][0] == "module_not_found_error":
                # Host build data is deliberately absent. An unmapped C
                # provider must instead carry its own named refusal.
                bare: Row = ("absent", None, False, ())
                expected_bare = "E4" if row[0] == "sysconfig-build-data" else "missing"
                assert _classify(name, row, bare, target) == expected_bare
                wrong: Row = ("module_not_found_error", None, False, ())
                assert _classify(name, row, wrong, target) == "wrong-missing-provider"
            classes[verdict] += 1
            print(f"  {verdict} {name}: CPython {row} Molt {actual[name]}")
    label = "stdlib" if not roots else f"{len(roots)} program roots"
    print(f"{target.short} {label}: {len(expected)} modules, {dict(classes)}")
    return Counter({k: v for k, v in classes.items() if k not in _STATED})


def test_stdlib_resolution_matches_cpython(target: TargetPythonVersion) -> None:
    assert _defects(target, []) == Counter()


def test_program_root_resolution_matches_cpython(
    target: TargetPythonVersion,
) -> None:
    roots = _program_roots()
    assert roots
    defects: Counter[str] = Counter()
    for root in roots:
        defects.update(_defects(target, [root]))
    assert defects == Counter()


# Closure soundness (contract invariant 2). Trace imports from the entry
# rather than attributing isolated startup, runpy and the oracle to the user.
_CLOSURE_ORACLE = r"""
import builtins, os, runpy, sys
sys.argv = sys.stdin.read().split("\0")
script = sys.argv[0]
os.chdir(os.path.dirname(os.path.dirname(script)))
sys.path.insert(0, os.path.dirname(script))
edges = set()
real_import = builtins.__import__
bootstrap = sys.modules["_frozen_importlib"]

def observe(name, globals=None, locals=None, fromlist=(), level=0):
    # The import fast path can return a module from sys.modules without
    # calling _find_and_load. Keep its importer even on the second request.
    value = real_import(name, globals, locals, fromlist, level)
    caller = (globals or {}).get("__name__") or sys._getframe(1).f_globals.get("__name__")
    target = value.__name__ if level else name
    edges.add((caller, target))
    for item in fromlist or ():
        child = target + "." + item
        if child in sys.modules:
            edges.add((caller, child))
    return value

def profile(frame, event, arg):
    # importlib and extension imports can bypass builtins.__import__.
    if event != "call" or frame.f_code is not bootstrap._find_and_load.__code__:
        return
    parent = frame.f_back
    while parent and (parent.f_code is observe.__code__ or
                      parent.f_globals.get("__name__", "").startswith("importlib._bootstrap")):
        parent = parent.f_back
    if parent:
        edges.add((parent.f_globals.get("__name__"), frame.f_locals["name"]))

stdout = sys.stdout
with open(os.devnull, "w") as sink:
    sys.stdout = sink
    builtins.__import__ = observe
    sys.setprofile(profile)
    try:
        runpy.run_path(script, run_name="__main__")
    finally:
        sys.setprofile(None)
        builtins.__import__ = real_import
        sys.stdout = stdout

def stdlib(module):
    spec = getattr(module, "__spec__", None)
    origin = getattr(spec, "origin", None)
    return origin in ("frozen", "built-in") or (
        origin and os.path.realpath(origin).startswith(os.path.realpath(sys._stdlib_dir) + os.sep)
    )

modules = {name: bool(stdlib(value)) for name, value in sys.modules.items() if value is not None}
import json
print(json.dumps([modules, sorted((a,b) for a,b in edges if a and b in modules)]))
"""

# E4 boundaries, keyed by the *importer*. A program importing the same
# dependency directly must still find it, as must any unpatched importer.
_PROVIDER_EDGES = {
    "dataclasses": {"annotationlib"},
    "datetime": {"_datetime"},
    "decimal": {"_decimal"},
    "heapq": {"_heapq"},
    "importlib.metadata": {
        "email",
        "importlib.metadata._context",
        "importlib.metadata._typing",
    },
    "inspect": {"annotationlib", "ast", "dis", "linecache", "token", "tokenize"},
    "json": {"json.decoder", "json.encoder"},
    "pathlib": {"errno", "grp", "ntpath", "pathlib._os", "stat"},
    "re": {"_sre", "re._compiler", "re._parser"},
    "string": {"_string"},
    "threading": {"_weakrefset"},
    "traceback": {"_missing_stdlib_info", "codeop", "linecache", "tokenize"},
    "typing": {"_typing", "annotationlib"},
    "warnings": {"_py_warnings"},
    "weakref": {"_weakrefset"},
}

_CLOSURE_PROGRAM = os.environ.get("MOLT_CLOSURE_PROGRAM")


@pytest.mark.skipif(
    _CLOSURE_PROGRAM is None,
    reason="needs MOLT_CLOSURE_PROGRAM",
)
def test_program_closure_contains_cpython_imports(
    target: TargetPythonVersion,
) -> None:
    assert _CLOSURE_PROGRAM is not None
    entry = Path(_CLOSURE_PROGRAM).resolve()
    argv = [str(entry), *json.loads(os.environ.get("MOLT_CLOSURE_ARGS", "[]"))]
    stdlib, edges = json.loads(
        _cpython(target, _CLOSURE_ORACLE, "\0".join(argv), site=False)
    )
    roots = _resolution_roots(target, [entry.parent])
    try:
        result = discover_filesystem(target, entry, roots)
    finally:
        close_producer_host()
    assert result is not None
    # A patched edge ends the corresponding CPython provider's internal
    # subtree only when both endpoints belong to the oracle's stdlib and
    # the subject selected its own stdlib provider for the importer.
    actual = set(result.module_names) | set(RUNTIME_BUILTIN_MODULES)
    patched = {
        name
        for name, module in zip(result.module_names, result.modules, strict=True)
        if module.location and roots[module.location.root][0] == "stdlib"
    }
    (selected,) = result.entries
    assert selected.module is not None
    location = result.modules[selected.module].location
    assert location is not None
    assert roots[location.root][1] / location.relative_path == entry
    graph: dict[str, set[str]] = {}
    for importer, name in edges:
        if (
            importer in patched
            and stdlib.get(importer)
            and stdlib.get(name)
            and name in _PROVIDER_EDGES.get(importer, ())
        ):
            continue
        graph.setdefault(importer, set()).add(name)
    pending = ["__main__"]
    reached: set[str] = set()
    while pending:
        caller = pending.pop()
        if caller not in reached:
            reached.add(caller)
            pending.extend(graph.get(caller, ()))
    missing = {
        (caller, name)
        for caller in reached
        for name in graph.get(caller, ())
        if name != "__main__" and name not in actual
    }
    assert not missing
