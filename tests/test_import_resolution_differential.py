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
import keyword
import os
import subprocess
import tempfile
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
    SyntaxFactsError,
    close_producer_host,
)
from molt.cli.module_registry import RUNTIME_BUILTIN_MODULES
from molt.cli.module_resolution import _stdlib_root_path
from molt.stdlib_intrinsic_policy import UNAVAILABLE_STDLIB_MODULES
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


# `-m` runs a package's `__main__`, so it cannot ask for a package itself. A
# probe file asks each name the way `import` does, guarded as an optional
# import, and the answer is the module the closure binds to that name.
_PROBE = "molt_resolution_probe"


class _RustCompiler:
    """One `molt-backend --stdio` child; each request is a fresh operation."""

    def __init__(self) -> None:
        self.requests = 0
        self.seconds = 0.0

    def __enter__(self) -> _RustCompiler:
        return self

    def __exit__(self, *_: object) -> None:
        close_producer_host()

    def discover(
        self,
        target: TargetPythonVersion,
        entry: Path,
        roots: list[tuple[ProgramRootKind, Path]],
    ) -> tuple[ProgramFilesystemResult | None, str | None]:
        started = time.perf_counter()
        try:
            return discover_filesystem(target, entry, roots), None
        except SyntaxFactsError as error:
            return None, str(error)
        finally:
            self.seconds += time.perf_counter() - started
            self.requests += 1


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


def _unlisted(name: str) -> Row:
    """The row for a name the result does not list. The resolver answers a
    declared fixed provider before any search, and a runtime-only provider
    holds no graph slot, so the request's declaration is its answer."""
    if name in RUNTIME_BUILTIN_MODULES:
        return ("builtin", None, False, ())
    return ("absent", None, False, ())


def _spellable(name: str) -> bool:
    """Whether an `import` statement can name the module: identifiers, no keywords."""
    return all(p.isidentifier() and not keyword.iskeyword(p) for p in name.split("."))


def _rust(
    target: TargetPythonVersion,
    names: list[str],
    roots: list[Path],
    compiler: _RustCompiler,
) -> dict[str, Row]:
    stdlib = _stdlib_root_path()
    bases = [(root.resolve(), "root") for root in roots] + [(stdlib, "stdlib")]

    def tag(path: Path) -> str:
        real = path.resolve()
        for base, label in bases:
            if real.is_relative_to(base):
                return f"{label}:{real.relative_to(base)}"
        return f"other:{real}"

    rows: dict[str, Row] = {}
    errors: dict[str, str] = {}
    with tempfile.TemporaryDirectory() as scratch:
        probe_root = Path(scratch).resolve()
        entry = probe_root / f"{_PROBE}.py"
        search: list[tuple[ProgramRootKind, Path]] = [
            ("program", probe_root),
            *(("program", root.resolve()) for root in roots),
            ("stdlib", stdlib),
        ]

        def ask(batch: list[str]) -> None:
            entry.write_text(
                "".join(
                    f"try:\n    import {name}\nexcept ImportError:\n    pass\n"
                    for name in batch
                )
            )
            result, error = compiler.discover(target, entry, search)
            if result is not None:
                answered = _rust_rows(result, search, tag)
                for name in batch:
                    rows[name] = answered.get(name, _unlisted(name))
            elif len(batch) == 1:
                errors[batch[0]] = error or ""
                rows[batch[0]] = ("error:rust", (error or "")[:200], False, ())
            else:
                half = len(batch) // 2
                ask(batch[:half])
                ask(batch[half:])

        ask([n for n in names if _spellable(n)])
    for name in names:
        # The probe is a program; it cannot import what `import` cannot spell.
        rows.setdefault(
            name,
            ("absent", None, False, ())
            if _spellable(name)
            else (UNSPELLABLE, None, False, ()),
        )
    for name, error in sorted(errors.items()):
        print(f"  rust-error {name}: {error[:300]}")
    return rows


UNAVAILABLE = "unavailable (HF-855)"
UNSPELLABLE = "not spellable in `import`"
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
_STATED = {"E4", "E6", UNAVAILABLE, PACKAGE_DATA, UNSPELLABLE, *_STATED_ABSENT.values()}


def _classify(name: str, expected: Row, actual: Row) -> str | None:
    """None for agreement, a stated class, or the defect class."""
    if expected == actual:
        return None
    kind, origin, _package, portions = expected
    if kind.startswith("error:"):
        return "oracle-error"
    if actual[0] == UNSPELLABLE:
        return UNSPELLABLE
    if actual[0].startswith("error:"):
        return "subject-error"
    if kind == "sysconfig-build-data":
        return "E4" if actual[0] == "absent" else "host-build-data"
    if actual[0] == "absent":
        if name in _STATED_ABSENT:
            return _STATED_ABSENT[name]
        parts = name.split(".")
        ancestry = {".".join(parts[:n]) for n in range(1, len(parts) + 1)}
        # The declared gap list is the one authority for owned absences; a
        # data directory takes the class of its package.
        if ancestry & UNAVAILABLE_STDLIB_MODULES:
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
    with _RustCompiler() as compiler:
        actual = _rust(target, sorted(expected), roots, compiler)
        print(f"rust subject: {compiler.requests} requests in {compiler.seconds:.2f} s")
    classes: Counter[str] = Counter()
    for name, row in expected.items():
        if verdict := _classify(name, row, actual[name]):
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


# Closure soundness (contract invariant 2): every module CPython imports while
# it runs a program is in the program's module set. Reads {"argv": [...]} on
# stdin and prints the sorted names in sys.modules at exit.
_CLOSURE_ORACLE = r"""
import json, os, runpy, sys
request = json.loads(sys.stdin.read())
script = request["argv"][0]
os.chdir(os.path.dirname(os.path.dirname(script)))
sys.argv = request["argv"]
sys.path[0:0] = [os.path.dirname(script)]
real = sys.stdout
sys.stdout = open(os.devnull, "w")
try:
    runpy.run_path(script, run_name="__main__")
finally:
    sys.stdout = real
print(json.dumps(sorted(sys.modules)))
"""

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
    cpython = set(
        json.loads(
            _cpython(target, _CLOSURE_ORACLE, json.dumps({"argv": argv}), site=False)
        )
    )
    roots: list[tuple[ProgramRootKind, Path]] = [
        ("program", entry.parent),
        ("stdlib", _stdlib_root_path()),
    ]
    with _RustCompiler() as compiler:
        result, error = compiler.discover(target, entry, roots)
        print(f"rust closure: {compiler.seconds:.2f} s, error={error}")
    # Runtime-only providers hold no graph slot; the request declared them.
    rust = (
        set() if result is None else set(result.module_names) | RUNTIME_BUILTIN_MODULES
    )
    assert error is None
    assert cpython <= rust | set(RUNTIME_BUILTIN_MODULES)
