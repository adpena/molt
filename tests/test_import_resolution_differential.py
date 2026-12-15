"""CPython differential for module resolution (HF-938, discovery slice 1a).

The contract is "Discovery and entry resolution contract" in
docs/design/rust_compiler_pipeline.md. The oracle is the target minor's own
CPython: ``importlib.machinery.PathFinder`` over the same ordered roots, after
the modules its isolated startup has already imported. The subject is the
production resolver (``_ModuleResolutionCache.resolve_module`` and
``package_locations``); slice 1a puts the Rust resolver in its place.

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
import subprocess
from collections import Counter
from pathlib import Path

import pytest

from molt.cli.module_registry import RUNTIME_BUILTIN_MODULES
from molt.cli.module_resolution import _ModuleResolutionCache, _stdlib_root_path
from molt.cli.module_stdlib_policy import _stdlib_allowlist
from molt._stdlib_members_generated import STDLIB_INDEX
from molt.target_python import TargetPythonVersion, _parse_target_python_version
from molt.target_python_policy import REQUIRED_TARGET_PYTHON_SHORT_VERSIONS
from tests.test_molt_discovery_syntax import _cpython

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


def _molt(
    target: TargetPythonVersion, names: list[str], roots: list[Path]
) -> dict[str, Row]:
    stdlib = _stdlib_root_path()
    allowlist = _stdlib_allowlist(target)
    cache = _ModuleResolutionCache(target_python=target, module_root_aliases=())
    bases = [(root.resolve(), "root") for root in roots] + [(stdlib, "stdlib")]

    def tag(path: Path) -> str:
        real = path.resolve()
        if real in cache.upstream_sources:
            assert cache._managed_lib is not None
            return f"stdlib:{real.relative_to(cache._managed_lib).as_posix()}"
        for base, label in bases:
            if real.is_relative_to(base):
                return f"{label}:{real.relative_to(base)}"
        return f"other:{real}"

    # The build searches its module roots, then the stdlib root
    # (module_graph.py, `module_roots + [stdlib_root]`), as CPython puts Lib
    # after the script directory.
    search = [*roots, stdlib]
    rows: dict[str, Row] = {}
    for name in names:
        source = cache.resolve_module(name, search, stdlib, allowlist)
        portions = cache.package_locations(name, search, stdlib, allowlist)
        if source is not None:
            row = ("source", tag(source), source.name == "__init__.py", ())
        elif portions:
            row = ("namespace", None, True, tuple(tag(p) for p in portions))
        elif name.partition(".")[0] in RUNTIME_BUILTIN_MODULES:
            row = ("builtin", None, False, ())
        else:
            row = ("absent", None, False, ())
        rows[name] = row
    return rows


UNAVAILABLE = "unavailable (HF-855)"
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
    actual = _molt(target, sorted(expected), roots)
    classes: Counter[str] = Counter()
    for name, row in expected.items():
        if verdict := _classify(name, row, actual[name], target):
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
