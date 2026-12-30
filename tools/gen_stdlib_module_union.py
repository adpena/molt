#!/usr/bin/env python3
"""
Generate the versioned CPython stdlib top-level union baseline.

This script is the single writer for `tools/stdlib_module_union.json`,
`src/molt/_python_release_generated.py` and the two projections of
the pyc magic numbers. It derives
the data for each supported version from the CPython source revision pinned in
`config/cpython_regrtest_sources.toml`, never from a host interpreter, whose
build may drop or add files:

1. module names: `Python/stdlib_module_names.h`, the list CPython compiles
   into `sys.stdlib_module_names`;
2. packages: the module names that are directories under `Lib/`, which is
   where `importlib.util.find_spec(name).submodule_search_locations` points on
   an unmodified install;
3. `.py` modules and packages: every `.py` file under `Lib/` whose top-level
   name is a module name; an `__init__.py` names its package;
4. the pyc magic number token: `Include/internal/pycore_magic_number.h`, in
   each version whose `Include` tree lists that header.

`config/cpython_stdlib_snapshot.json` holds those inputs with a receipt per
input (tag, revision, path, git object id, sha256), so `--check` and `--write`
run offline. `--refresh-sources` fetches the pinned tags with git, requires
each tag to resolve to its pinned revision, and fails closed, writing nothing,
when the content at an unchanged revision differs from its receipt.

Release facts come from each pinned source's `Include/patchlevel.h`. Pinned
inputs may include a pending release; only generated module baselines select
the admitted target policy (`src/molt/target_python_policy.py`). A release fact
does not admit a target, and each admitted target needs a pinned source row.

Usage::

    python3 tools/gen_stdlib_module_union.py --refresh-sources   # network
    python3 tools/gen_stdlib_module_union.py --write
    python3 tools/gen_stdlib_module_union.py --check
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import re
import sys
from collections.abc import Callable, Iterable, Mapping, Sequence
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Literal

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

ROOT = Path(__file__).resolve().parents[1]


from tools import harness_memory_guard  # noqa: E402
from tools.git_identity import read_git_blob_batch  # noqa: E402
from tools.cpython_regrtest import (  # noqa: E402
    CPYTHON_SOURCES,
    CPythonSource,
    load_cpython_sources,
)
from tools.generator_io import (  # noqa: E402
    canonical_generated_bytes,
    display_path,
    generator_main,
    write_generated_text,
)

from molt.toolchain_identity import (  # noqa: E402
    capture_stable_regular_file,
    verify_stable_regular_file_identity,
)

from molt.stdlib_sources import git_blob_id  # noqa: E402
from molt.target_python_policy import (  # noqa: E402
    DEFAULT_TARGET_PYTHON_SHORT_VERSION,
    SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS,
)

OUT_PATH = ROOT / "tools" / "stdlib_module_union.json"
OUT_RELEASE_PATH = ROOT / "src" / "molt" / "_python_release_generated.py"
OUT_PYC_MAGIC_PATH = (
    ROOT
    / "runtime/molt-runtime/src/builtins/platform_importlib_ffi/pyc_magic_generated.rs"
)
OUT_PYC_MAGIC_C_PATH = ROOT / "include/molt/shared/_molt_pyc_magic.generated.h"
SNAPSHOT_PATH = ROOT / "config" / "cpython_stdlib_snapshot.json"
PINS_PATH = CPYTHON_SOURCES
# Derived from the single admission policy
# (src/molt/target_python_policy.py) so a supported-version bump lands in exactly
# one place. tools/check_table_drift.py gates the derivation.
DEFAULT_PYTHONS = SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS
SNAPSHOT_SCHEMA = "molt.cpython-stdlib-snapshot.v2"
# Evidence inputs are source roles, not an additional supported-version catalog.
EVIDENCE_PATHS = (
    ("release", "Include/patchlevel.h"),
    ("ast_schema", "Parser/Python.asdl"),
    ("grammar", "Grammar/python.gram"),
    ("startup", "Lib/site.py"),
    ("frozen_imports", "Python/frozen.c"),
    ("import_execution", "Lib/importlib/_bootstrap.py"),
    ("stable_abi", "Misc/stable_abi.toml"),
    ("public_headers", "Include"),
    ("release_notes", "Doc/whatsnew/{python}.rst"),
    ("token_grammar", "Grammar/Tokens"),
    ("token_module", "Lib/token.py"),
    ("token_generator", "Tools/build/generate_token.py"),
    ("unicode_type_table", "Objects/unicodetype_db.h"),
    ("unicode_database_table", "Modules/unicodedata_db.h"),
    ("unicode_generator", "Tools/unicode/makeunicodedata.py"),
    ("unicode_type_implementation", "Objects/unicodectype.c"),
    ("unicode_database_implementation", "Modules/unicodedata.c"),
)
# Headers that only some versions have. The receipted `Include` tree of a version
# lists the header, with its blob id, exactly when that version must supply it.
HEADER_EVIDENCE = (("pyc_magic", "internal/pycore_magic_number.h"),)
HEADER_PATH = "Python/stdlib_module_names.h"
LIB_PATH = "Lib"
REFRESH_COMMAND = "python3 tools/gen_stdlib_module_union.py --refresh-sources"

_HEADER_ARRAY = "static const char* _Py_stdlib_module_names[] = {"
_HEADER_NAME = re.compile(r'"([A-Za-z_][A-Za-z0-9_]*)",')
_GIT_OBJECT_ID = re.compile(r"[0-9a-f]{40}")
_GIT_TIMEOUT_SECONDS = 300.0
_RELEASE_FIELDS = (
    "PY_MAJOR_VERSION",
    "PY_MINOR_VERSION",
    "PY_MICRO_VERSION",
    "PY_RELEASE_LEVEL",
    "PY_RELEASE_SERIAL",
)
_RELEASE_LEVELS = {
    "PY_RELEASE_LEVEL_ALPHA": (0xA, "alpha"),
    "PY_RELEASE_LEVEL_BETA": (0xB, "beta"),
    "PY_RELEASE_LEVEL_GAMMA": (0xC, "candidate"),
    "PY_RELEASE_LEVEL_FINAL": (0xF, "final"),
}
_RELEASE_DEFINE = re.compile(r"^\s*#\s*define\s+(PY_\w+)\b(.*)$")
_RELEASE_INTEGER = re.compile(r"(?:0|[1-9][0-9]*|0[xX][0-9A-Fa-f]+)")


@dataclass(frozen=True)
class SourceInput:
    role: str
    path: str
    git_object: str
    # Blobs preserve exact UTF-8 bytes. Trees preserve sorted ls-tree records;
    # their SHA256 covers that representation, not the Git tree encoding.
    text: str

    def sha256(self) -> str:
        return _sha256(self.text.encode("utf-8"))


@dataclass(frozen=True)
class SourceSnapshot:
    """The pinned inputs of one version and their receipts.

    ``lib_entries`` lists, relative to ``Lib/``, every directory (with a
    trailing ``/``) and every ``.py`` file whose top-level name is in the
    header; nothing else under ``Lib/`` can enter the union.
    """

    python: str
    tag: str
    revision: str
    header_object: str
    header_lines: tuple[str, ...]
    lib_object: str
    lib_entries: tuple[str, ...]
    inputs: tuple[SourceInput, ...]

    def header_bytes(self) -> bytes:
        return ("\n".join(self.header_lines) + "\n").encode("utf-8")

    def lib_listing_bytes(self) -> bytes:
        return ("\n".join(self.lib_entries) + "\n").encode("utf-8")

    def receipts(self) -> dict[str, tuple[str, str]]:
        """Each input path mapped to its (git object id, sha256)."""
        return {
            HEADER_PATH: (self.header_object, _sha256(self.header_bytes())),
            LIB_PATH: (self.lib_object, _sha256(self.lib_listing_bytes())),
            **{item.path: (item.git_object, item.sha256()) for item in self.inputs},
        }


@dataclass(frozen=True)
class VersionData:
    """The semantic union baseline of one version."""

    modules: tuple[str, ...]
    packages: tuple[str, ...]
    py_modules: tuple[str, ...]
    py_packages: tuple[str, ...]


def _sha256(payload: bytes) -> str:
    return hashlib.sha256(payload).hexdigest()


def _version_key(version: str) -> tuple[int, ...]:
    return tuple(int(part) for part in version.split("."))


def derive_python_release(snapshot: SourceSnapshot) -> tuple[int, int, int, str, int]:
    """The five release fields in the receipted CPython patchlevel header.

    Read only literal integer macros and the selected known level alias; never
    evaluate C expressions or run the reference interpreter/preprocessor.
    """
    release = [item for item in snapshot.inputs if item.role == "release"]
    where = f"CPython {snapshot.python} Include/patchlevel.h"
    if len(release) != 1 or release[0].path != "Include/patchlevel.h":
        raise ValueError(f"{where}: requires one release source input")
    text = re.sub(
        r"/\*.*?\*/|//[^\n]*",
        lambda match: " " + "\n" * match[0].count("\n"),
        release[0].text,
        flags=re.DOTALL,
    )
    if "/*" in text or "*/" in text:
        raise ValueError(f"{where}: malformed release-header comment")
    macros: dict[str, str] = {}
    for line in text.splitlines():
        match = _RELEASE_DEFINE.fullmatch(line)
        if match is None or match[1] not in (*_RELEASE_FIELDS, *_RELEASE_LEVELS):
            continue
        name = match[1]
        if name in macros:
            raise ValueError(f"{where}: duplicate release macro {name}")
        macros[name] = match[2].strip()
    missing = [name for name in _RELEASE_FIELDS if name not in macros]
    if missing:
        raise ValueError(f"{where}: missing release macros {missing}")

    def integer(name: str, maximum: int) -> int:
        value = macros.get(name)
        if value is None or _RELEASE_INTEGER.fullmatch(value) is None:
            raise ValueError(f"{where}: {name} must be a literal unsigned integer")
        result = int(value, 16 if value.lower().startswith("0x") else 10)
        if result > maximum:
            raise ValueError(f"{where}: {name} exceeds {maximum}")
        return result

    major = integer("PY_MAJOR_VERSION", 0xFF)
    minor = integer("PY_MINOR_VERSION", 0xFF)
    micro = integer("PY_MICRO_VERSION", 0xFF)
    serial = integer("PY_RELEASE_SERIAL", 0xF)
    if (major, minor) != _version_key(snapshot.python):
        raise ValueError(f"{where}: major/minor does not match source row")
    alias = macros["PY_RELEASE_LEVEL"]
    if alias not in _RELEASE_LEVELS:
        raise ValueError(f"{where}: unknown release level macro {alias!r}")
    nibble, level = _RELEASE_LEVELS[alias]
    if integer(alias, 0xF) != nibble:
        raise ValueError(f"{where}: {alias} does not define its CPython release nibble")
    if level == "final" and serial != 0:
        raise ValueError(f"{where}: a final release must have serial 0")
    suffix = "" if level == "final" else f"{_TAG_LEVELS[level]}{serial}"
    if snapshot.tag != f"v{major}.{minor}.{micro}{suffix}":
        raise ValueError(
            f"{where}: release {major}.{minor}.{micro}{suffix} does not match "
            f"pinned tag {snapshot.tag}"
        )
    return major, minor, micro, level, serial


_TAG_LEVELS = {"alpha": "a", "beta": "b", "candidate": "rc"}


def frozen_bootstrap_sources(snapshot: SourceSnapshot) -> dict[str, str]:
    """The modules CPython runs before any import, each with the Lib module whose
    source it freezes (`bootstrap_modules` and `aliases` in Python/frozen.c).

    A bootstrap module without an alias freezes the Lib module of its own name.
    """
    table = next(item for item in snapshot.inputs if item.role == "frozen_imports")

    def rows(declaration: str) -> str:
        found = re.findall(
            rf"^{declaration}\[\] = \{{(.*?)^}};",
            table.text,
            flags=re.MULTILINE | re.DOTALL,
        )
        if len(found) != 1:
            raise ValueError(f"{table.path}: expected one {declaration} table")
        return found[0]

    aliases = dict(
        re.findall(
            r'\{"([\w.]+)", "(<?[\w.]+)"\}',
            rows("static const struct _module_alias aliases"),
        )
    )
    names = re.findall(
        r'^\s*\{"([\w.]+)",',
        rows(r"static const struct _frozen bootstrap_modules"),
        re.M,
    )
    if not names:
        raise ValueError(f"{table.path}: no bootstrap modules")
    return {name: aliases[name] for name in names if name in aliases}


def _frozen_roots(snapshot: SourceSnapshot, *, include_tests: bool = True) -> set[str]:
    """Top-level names of every module CPython freezes (Python/frozen.c)."""
    table = next(item for item in snapshot.inputs if item.role == "frozen_imports")
    arrays = re.findall(
        r"^static const struct _frozen (\w+)\[\] = \{(.*?)^};",
        table.text,
        flags=re.MULTILINE | re.DOTALL,
    )
    if {name for name, _ in arrays} != {
        "bootstrap_modules",
        "stdlib_modules",
        "test_modules",
    }:
        raise ValueError(f"{table.path}: unexpected frozen import tables")
    frozen: set[str] = set()
    for kind, body in arrays:
        if kind == "test_modules" and not include_tests:
            continue
        for raw in body.splitlines():
            row = raw.strip()
            if (
                not row
                or row.startswith("/*")
                and row.endswith("*/")
                or row.startswith("{0,")
            ):
                continue
            name = re.match(r'\{"([\w.]+)",', row)
            if name is None:
                raise ValueError(f"{table.path}: unknown frozen import row {row!r}")
            frozen.add(name[1].partition(".")[0])
    return frozen


def _prepath_roots(snapshot: SourceSnapshot) -> set[str]:
    # A frozen child may be imported even when an earlier directory supplies
    # the package. Keep that whole family on the existing protected route.
    # The interpreter imports the filesystem codec package before the entry
    # directory is installed in sys.path, including with site disabled.
    return {"encodings"} | _frozen_roots(snapshot, include_tests=False)


def c_modules(snapshot: SourceSnapshot) -> frozenset[str]:
    """Top-level stdlib modules CPython implements in C: named in
    `sys.stdlib_module_names`, with no Python source in `Lib/` (module or
    package) and not frozen Python code. Molt provides these as C glue."""
    data = version_data(snapshot)
    python = {name for name in data.py_modules if "." not in name}
    frozen = _frozen_roots(snapshot)
    return frozenset(
        name
        for name in data.modules
        if "." not in name
        and name not in python
        and name not in data.packages
        and name not in frozen
    )


def absent_stdlib_roots(
    snapshots: Mapping[str, SourceSnapshot],
) -> dict[str, tuple[str, ...]]:
    # sys.stdlib_module_names owns the roots. Children can be published
    # by package execution without a file of their own (collections.abc).
    available = {
        version: set(parse_stdlib_module_names(snapshot.header_lines))
        for version, snapshot in snapshots.items()
    }
    union = set.union(*available.values())
    return {
        version: tuple(sorted(union - available[version]))
        for version in sorted(available, key=_version_key)
    }


def render_python_releases(snapshots: Mapping[str, SourceSnapshot]) -> str:
    """Tiny installed data over all source pins, independent of admission."""
    rows = [
        "# @generated by tools/gen_stdlib_module_union.py; do not edit.",
        "# Source: receipted release, Lib and frozen import tables in config/cpython_stdlib_snapshot.json.",
        "# Source releases do not admit language targets.",
        "from collections.abc import Mapping",
        "from types import MappingProxyType",
        "",
        "CPYTHON_RELEASES: Mapping[str, tuple[int, int, int, str, int]] = MappingProxyType(",
        "    {",
    ]
    for version in sorted(snapshots, key=_version_key):
        major, minor, micro, level, serial = derive_python_release(snapshots[version])
        rows.append(
            f"        {json.dumps(version)}: "
            f"({major}, {minor}, {micro}, {json.dumps(level)}, {serial}),"
        )
    protected = {
        version: _prepath_roots(source) for version, source in snapshots.items()
    }
    common = set.intersection(*protected.values())
    rows.extend(
        (
            "    }",
            ")",
            "",
            "_STDLIB_PREPATH_ROOTS = frozenset(",
            "    " + _format_tuple(tuple(sorted(common)), indent=8),
            ")",
            "",
            "STDLIB_PREPATH_BY_TARGET: Mapping[str, frozenset[str]] = MappingProxyType(",
            "    {",
        )
    )
    for version in sorted(protected, key=_version_key):
        extra = sorted(protected[version] - common)
        roots = (
            f"_STDLIB_PREPATH_ROOTS.union({json.dumps(extra)})"
            if extra
            else "_STDLIB_PREPATH_ROOTS"
        )
        rows.append(f"        {json.dumps(version)}: {roots},")
    rows.extend(("    }", ")", ""))
    # SourceOwner.C_GLUE's input (HF-1035): a Molt module standing in for one
    # of these runs as C-level code (no interior polls, no Python frame).
    rows.extend(
        (
            "CPYTHON_C_MODULES: Mapping[str, frozenset[str]] = MappingProxyType(",
            "    {",
        )
    )
    for version in sorted(snapshots, key=_version_key):
        names = tuple(sorted(c_modules(snapshots[version])))
        rows.append(f"        {json.dumps(version)}: frozenset(")
        rows.append("            " + _format_tuple(names, indent=16))
        rows.append("        ),")
    rows.extend(("    }", ")", ""))
    return "\n".join(rows)


# ---------------------------------------------------------------------------
# Derivation: the semantics of `sys.stdlib_module_names`, `find_spec` and a
# walk of the installed stdlib directory, computed from the source tree.
# ---------------------------------------------------------------------------


def parse_stdlib_module_names(lines: Sequence[str]) -> tuple[str, ...]:
    """The sorted names in CPython's `_Py_stdlib_module_names` array."""
    try:
        start = list(lines).index(_HEADER_ARRAY)
    except ValueError:
        raise ValueError(f"{HEADER_PATH}: no {_HEADER_ARRAY!r} line") from None
    names: list[str] = []
    for line in lines[start + 1 :]:
        if line == "};":
            break
        match = _HEADER_NAME.fullmatch(line)
        if match is None:
            raise ValueError(f"{HEADER_PATH}: unexpected array line {line!r}")
        names.append(match.group(1))
    else:
        raise ValueError(f"{HEADER_PATH}: the module-name array is not closed")
    if not names:
        raise ValueError(f"{HEADER_PATH}: the module-name array is empty")
    duplicates = sorted({name for name in names if names.count(name) > 1})
    if duplicates:
        raise ValueError(f"{HEADER_PATH}: duplicate module names {duplicates}")
    return tuple(sorted(names))


def _top_level_name(entry: str) -> str:
    first, _, rest = entry.partition("/")
    if not rest and first.endswith(".py"):
        return first[: -len(".py")]
    return first


def derive_version_data(
    modules: Sequence[str], lib_entries: Iterable[str]
) -> tuple[tuple[str, ...], tuple[str, ...], tuple[str, ...]]:
    """(packages, py_modules, py_packages) of one stdlib tree.

    ``lib_entries`` are paths relative to the stdlib directory: a directory
    ends with ``/``. The `.py` rules match a walk of an installed stdlib
    directory exactly, including the exclusions only an install can hold
    (``__pycache__``, ``site-packages``, ``config-*``). A module name is a
    package exactly when it names a directory: CPython has no extension or
    frozen package in `sys.stdlib_module_names`, so `find_spec` reports
    `submodule_search_locations` for that directory and for nothing else.
    """
    module_set = frozenset(modules)
    directories: set[str] = set()
    py_modules: set[str] = set()
    py_packages: set[str] = set()
    for entry in lib_entries:
        if entry.endswith("/"):
            directories.add(entry[:-1])
            continue
        if not entry.endswith(".py"):
            continue
        parts = tuple(entry.split("/"))
        if "__pycache__" in parts:
            continue
        if any(part in {"site-packages", "dist-packages"} for part in parts):
            continue
        if parts[0].startswith("config-"):
            continue
        if parts[-1] == "__init__.py":
            if len(parts) == 1:
                continue
            name = ".".join(parts[:-1])
            if name.split(".", 1)[0] not in module_set:
                continue
            py_packages.add(name)
            py_modules.add(name)
        else:
            name = ".".join((*parts[:-1], parts[-1][: -len(".py")]))
            if name.split(".", 1)[0] not in module_set:
                continue
            py_modules.add(name)
    packages = tuple(name for name in sorted(module_set) if name in directories)
    return packages, tuple(sorted(py_modules)), tuple(sorted(py_packages))


def version_data(snapshot: SourceSnapshot) -> VersionData:
    modules = parse_stdlib_module_names(snapshot.header_lines)
    packages, py_modules, py_packages = derive_version_data(
        modules, snapshot.lib_entries
    )
    if not py_modules:
        raise RuntimeError(f"empty stdlib python-module list for {snapshot.python}")
    return VersionData(
        modules=modules,
        packages=packages,
        py_modules=py_modules,
        py_packages=py_packages,
    )


# ---------------------------------------------------------------------------
# The committed snapshot: offline inputs with receipts.
# ---------------------------------------------------------------------------


def header_evidence(include_tree: str) -> tuple[tuple[str, str, str], ...]:
    """The (role, path, blob id) of each header this `Include` tree lists."""
    blobs = {}
    for record in include_tree.splitlines():
        meta, _, path = record.partition("\t")
        blobs[path] = meta.rpartition(" ")[2]
    return tuple(
        (role, f"Include/{path}", blobs[path])
        for role, path in HEADER_EVIDENCE
        if path in blobs
    )


_PYC_MAGIC = re.compile(r"^#define PYC_MAGIC_NUMBER ([1-9][0-9]*)$", re.MULTILINE)
_PYC_MAGIC_TOKEN = """\
#define PYC_MAGIC_NUMBER_TOKEN \\
    ((uint32_t)PYC_MAGIC_NUMBER | ((uint32_t)'\\r' << 16) | ((uint32_t)'\\n' << 24))
"""


def pyc_magic_token(snapshot: SourceSnapshot) -> int | None:
    """`PYC_MAGIC_NUMBER_TOKEN`, or None where `_imp` does not publish it."""
    header = next((item for item in snapshot.inputs if item.role == "pyc_magic"), None)
    if header is None:
        return None
    numbers = _PYC_MAGIC.findall(header.text)
    if len(numbers) != 1 or header.text.count(_PYC_MAGIC_TOKEN) != 1:
        raise ValueError(f"CPython {snapshot.python}: unknown pyc magic declaration")
    return int(numbers[0]) | ord("\r") << 16 | ord("\n") << 24


def render_pyc_magic(snapshots: Mapping[str, SourceSnapshot]) -> str:
    rows = []
    for version in sorted(snapshots, key=_version_key):
        token = pyc_magic_token(snapshots[version])
        if token is not None:
            major, minor = _version_key(version)
            rows.append(f"        ({major}, {minor}) => Some({token:#010x}),")
    return "\n".join(
        (
            "// @generated by tools/gen_stdlib_module_union.py; do not edit.",
            "// Source: receipted Include/internal/pycore_magic_number.h in",
            "// config/cpython_stdlib_snapshot.json.",
            "",
            "/// `PYC_MAGIC_NUMBER_TOKEN`; None where CPython's `_imp` has no such name.",
            "pub(super) const fn pyc_magic_number_token(major: i64, minor: i64) -> Option<i64> {",
            "    match (major, minor) {",
            *rows,
            "        _ => None,",
            "    }",
            "}",
            "",
        )
    )


def render_pyc_magic_c(snapshots: Mapping[str, SourceSnapshot]) -> str:
    """The same token for C, by the target that the version header selects."""
    rows = []
    for version in sorted(snapshots, key=_version_key):
        token = pyc_magic_token(snapshots[version])
        if token is not None:
            major, minor = _version_key(version)
            test = f"PY_MAJOR_VERSION == {major} && PY_MINOR_VERSION == {minor}"
            rows += [
                f"#{'el' if rows else ''}if {test}",
                f"#define MOLT_PYC_MAGIC_NUMBER_TOKEN {token:#010x}L",
            ]
    return "\n".join(
        (
            "/* @generated by tools/gen_stdlib_module_union.py; do not edit.",
            " * Source: receipted Include/internal/pycore_magic_number.h in",
            " * config/cpython_stdlib_snapshot.json. No row: that CPython has no such",
            " * header, and PyImport_GetMagicNumber is not declared for it. */",
            "#ifndef MOLT_PYC_MAGIC_H",
            "#define MOLT_PYC_MAGIC_H",
            *rows,
            *(["#endif"] if rows else []),
            "#endif",
            "",
        )
    )


def _snapshot_row(snapshot: SourceSnapshot) -> dict[str, object]:
    receipts = snapshot.receipts()
    return {
        "python": snapshot.python,
        "tag": snapshot.tag,
        "revision": snapshot.revision,
        "header": {
            "path": HEADER_PATH,
            "git_object": receipts[HEADER_PATH][0],
            "sha256": receipts[HEADER_PATH][1],
            "lines": list(snapshot.header_lines),
        },
        "inputs": [
            {
                "role": item.role,
                "path": item.path,
                "git_object": item.git_object,
                "sha256": item.sha256(),
                "text": item.text,
            }
            for item in snapshot.inputs
        ],
        "lib": {
            "path": LIB_PATH,
            "git_object": receipts[LIB_PATH][0],
            "sha256": receipts[LIB_PATH][1],
            "entries": list(snapshot.lib_entries),
        },
    }


def render_snapshot(snapshots: Mapping[str, SourceSnapshot]) -> str:
    sources = [
        _snapshot_row(snapshots[version])
        for version in sorted(snapshots, key=_version_key)
    ]
    return json.dumps({"schema": SNAPSHOT_SCHEMA, "sources": sources}, indent=2) + "\n"


def _exact_keys(row: object, keys: set[str], where: str) -> dict[str, object]:
    if not isinstance(row, dict) or set(row) != keys:
        raise ValueError(f"{where}: expected exactly the keys {sorted(keys)}")
    return row


def _string(row: Mapping[str, object], key: str, where: str) -> str:
    value = row[key]
    if not isinstance(value, str):
        raise ValueError(f"{where}: {key} must be a string")
    return value


def _strings(row: Mapping[str, object], key: str, where: str) -> tuple[str, ...]:
    value = row[key]
    if not isinstance(value, list) or not all(isinstance(v, str) for v in value):
        raise ValueError(f"{where}: {key} must be a list of strings")
    return tuple(value)


def _snapshot_from_row(
    row: object, where: str, *, refresh_prior: bool = False
) -> SourceSnapshot:
    source = _exact_keys(
        row, {"python", "tag", "revision", "header", "lib", "inputs"}, where
    )
    header = _exact_keys(
        source["header"], {"path", "git_object", "sha256", "lines"}, f"{where}.header"
    )
    lib = _exact_keys(
        source["lib"], {"path", "git_object", "sha256", "entries"}, f"{where}.lib"
    )
    if header["path"] != HEADER_PATH or lib["path"] != LIB_PATH:
        raise ValueError(f"{where}: input paths must be {HEADER_PATH} and {LIB_PATH}")
    python = _string(source, "python", where)
    inputs = source["inputs"]
    if (
        not isinstance(inputs, list)
        or not inputs
        or (not refresh_prior and len(inputs) < len(EVIDENCE_PATHS))
    ):
        raise ValueError(f"{where}: complete source evidence is required")
    inputs = [
        _exact_keys(item, {"role", "path", "git_object", "sha256", "text"}, where)
        for item in inputs
    ]
    parsed_inputs = []
    include_trees = [
        _string(item, "text", where)
        for item in inputs
        if item["role"] == "public_headers"
    ]
    headers = header_evidence("".join(include_trees))
    header_objects = {path: blob for _role, path, blob in headers}
    evidence_paths = iter(
        (*EVIDENCE_PATHS, *((role, path) for role, path, _blob in headers))
    )
    for item in inputs:
        expected = next(evidence_paths, None)
        # Only refresh may read an older ordered subset. Never normalize away
        # unknown, duplicate or reordered roles, or bypass a retained receipt.
        if refresh_prior:
            while expected is not None and expected[0] != item["role"]:
                expected = next(evidence_paths, None)
        if expected is None:
            raise ValueError(f"{where}: source evidence role/path mismatch")
        role, template = expected
        if item["role"] != role or item["path"] != template.format(python=python):
            raise ValueError(f"{where}: source evidence role/path mismatch")
        observed = SourceInput(
            role,
            _string(item, "path", where),
            _string(item, "git_object", where),
            _string(item, "text", where),
        )
        if not _GIT_OBJECT_ID.fullmatch(observed.git_object):
            raise ValueError(f"{where}: invalid evidence object id")
        if observed.sha256() != item["sha256"]:
            raise ValueError(f"{where}: source evidence sha256 mismatch")
        if (
            role != "public_headers"
            and git_blob_id(observed.text.encode("utf-8")) != observed.git_object
        ):
            raise ValueError(f"{where}: source evidence git blob mismatch")
        if header_objects.get(observed.path, observed.git_object) != (
            observed.git_object
        ):
            raise ValueError(f"{where}: {observed.path} is not the blob Include lists")
        parsed_inputs.append(observed)
    if not refresh_prior and next(evidence_paths, None) is not None:
        raise ValueError(f"{where}: complete source evidence is required")
    snapshot = SourceSnapshot(
        python=_string(source, "python", where),
        tag=_string(source, "tag", where),
        revision=_string(source, "revision", where),
        header_object=_string(header, "git_object", f"{where}.header"),
        header_lines=_strings(header, "lines", f"{where}.header"),
        lib_object=_string(lib, "git_object", f"{where}.lib"),
        lib_entries=_strings(lib, "entries", f"{where}.lib"),
        inputs=tuple(parsed_inputs),
    )
    for object_id in (snapshot.revision, snapshot.header_object, snapshot.lib_object):
        if _GIT_OBJECT_ID.fullmatch(object_id) is None:
            raise ValueError(f"{where}: {object_id!r} is not a full git object id")
    if list(snapshot.lib_entries) != sorted(set(snapshot.lib_entries)):
        raise ValueError(f"{where}.lib: entries must be sorted and unique")
    recorded = {
        HEADER_PATH: header["sha256"],
        LIB_PATH: lib["sha256"],
        **{item["path"]: item["sha256"] for item in inputs},
    }
    mismatched = [
        f"{path} (sha256)"
        for path, (_object_id, sha256) in snapshot.receipts().items()
        if sha256 != recorded[path]
    ]
    if git_blob_id(snapshot.header_bytes()) != snapshot.header_object:
        mismatched.append(f"{HEADER_PATH} (git blob id)")
    if mismatched:
        raise ValueError(
            f"{where}: content does not match its receipt for " + ", ".join(mismatched)
        )
    return snapshot


def load_snapshot(path: Path) -> dict[str, SourceSnapshot]:
    """Every version's complete inputs, each verified against its receipt."""
    return _load_snapshot(path, refresh_prior=False)


def _load_snapshot(path: Path, *, refresh_prior: bool) -> dict[str, SourceSnapshot]:
    try:
        text = canonical_generated_bytes(path.read_bytes()).decode("utf-8")
    except FileNotFoundError:
        raise RuntimeError(
            f"{display_path(path)} is missing; run `{REFRESH_COMMAND}`"
        ) from None
    data = _exact_keys(json.loads(text), {"schema", "sources"}, display_path(path))
    if data["schema"] != SNAPSHOT_SCHEMA:
        raise ValueError(f"{display_path(path)}: schema must be {SNAPSHOT_SCHEMA!r}")
    rows = data["sources"]
    if not isinstance(rows, list):
        raise ValueError(f"{display_path(path)}: sources must be a list")
    snapshots: dict[str, SourceSnapshot] = {}
    for index, row in enumerate(rows):
        snapshot = _snapshot_from_row(
            row, f"{display_path(path)} sources[{index}]", refresh_prior=refresh_prior
        )
        if snapshot.python in snapshots:
            raise ValueError(
                f"{display_path(path)}: duplicate source for {snapshot.python}"
            )
        snapshots[snapshot.python] = snapshot
    if text != render_snapshot(snapshots):
        raise ValueError(
            f"{display_path(path)} is not in canonical form; run `{REFRESH_COMMAND}`"
        )
    return snapshots


def pinned_snapshots(versions: Sequence[str] | None) -> dict[str, SourceSnapshot]:
    """The snapshot of each version, bound to the pinned source authority."""
    pins = load_cpython_sources(PINS_PATH)
    if versions is None:
        versions = tuple(pins)
    unpinned = [version for version in versions if version not in pins]
    if unpinned:
        raise RuntimeError(
            f"{display_path(PINS_PATH)} pins no CPython source for {unpinned}"
        )
    snapshots = load_snapshot(SNAPSHOT_PATH)
    problems = [f"{version} is missing" for version in pins if version not in snapshots]
    for version, snapshot in snapshots.items():
        pin = pins.get(version)
        if pin is None:
            problems.append(f"{version} is not a pinned source version")
            continue
        if snapshot is not None and (snapshot.tag, snapshot.revision) != (
            pin.tag,
            pin.revision,
        ):
            problems.append(
                f"{version} holds {snapshot.tag} ({snapshot.revision}) but the pin "
                f"is {pin.tag} ({pin.revision})"
            )
    if problems:
        raise RuntimeError(
            f"{display_path(SNAPSHOT_PATH)} does not match "
            f"{display_path(PINS_PATH)}: {'; '.join(problems)}; "
            f"run `{REFRESH_COMMAND}`"
        )
    return {version: snapshots[version] for version in versions}


# ---------------------------------------------------------------------------
# Refresh: the only network path.
# ---------------------------------------------------------------------------


def _git(args: Sequence[str], *, cwd: Path, input: bytes | None = None) -> bytes:
    command = ["git", *args]
    result = harness_memory_guard.guarded_completed_process_to_tempfiles(
        command,
        prefix="MOLT_GENERATOR",
        cwd=cwd,
        env={**os.environ, "GIT_TERMINAL_PROMPT": "0"},
        input=input,
        timeout=_GIT_TIMEOUT_SECONDS,
    )
    if result.returncode != 0:
        stderr = result.stderr.decode("utf-8", "replace") if result.stderr else ""
        raise RuntimeError(
            f"`{' '.join(command)}` failed with exit code {result.returncode}: "
            f"{stderr.strip()}"
        )
    return result.stdout or b""


def _header_lines(payload: bytes) -> tuple[str, ...]:
    text = payload.decode("utf-8")
    if not text.endswith("\n") or "\r" in text:
        raise ValueError(f"{HEADER_PATH}: expected LF lines ending in a newline")
    lines = tuple(text[:-1].split("\n"))
    if ("\n".join(lines) + "\n").encode("utf-8") != payload:
        raise ValueError(f"{HEADER_PATH}: lines do not reproduce the blob")
    return lines


def _lib_entries(listing: bytes, modules: Sequence[str]) -> tuple[str, ...]:
    """Directories and `.py` files below the top-level names in ``modules``."""
    module_set = frozenset(modules)
    entries: set[str] = set()
    for record in listing.decode("utf-8").split("\0"):
        if not record:
            continue
        meta, _, path = record.partition("\t")
        _mode, kind, _object_id = meta.split(" ")
        if _top_level_name(path) not in module_set:
            continue
        if kind == "tree":
            entries.add(path + "/")
        elif kind == "blob":
            if path.endswith(".py"):
                entries.add(path)
        else:
            raise ValueError(f"{LIB_PATH}/{path}: unsupported tree entry {kind!r}")
    return tuple(sorted(entries))


def _git_source_objects(
    repo: Path, revision: str, paths: Sequence[tuple[str, Literal["blob", "tree"]]]
) -> tuple[dict[str, str], dict[str, bytes]]:
    """Resolve all paths together, then read all blobs with the shared parser."""
    queries = "".join(f"{revision}:{path}\n" for path, _ in paths).encode("utf-8")
    metadata = _git(
        ["-C", str(repo), "cat-file", "--batch-check"], cwd=repo, input=queries
    )
    lines = metadata.split(b"\n")
    if len(lines) != len(paths) + 1 or lines[-1] != b"":
        raise ValueError("Git source batch metadata has invalid framing")
    identities: dict[str, str] = {}
    blobs = []
    for (path, expected_kind), line in zip(paths, lines[:-1], strict=True):
        # Batch lookup reports a missing path successfully; preserve the source
        # acquisition failure contract without accepting misbound responses.
        if line == f"{revision}:{path} missing".encode("utf-8"):
            raise RuntimeError(f"CPython source {revision} is missing {path}")
        match = re.fullmatch(rb"([0-9a-f]{40}) (blob|tree) (0|[1-9][0-9]*)", line)
        if match is None or match[2].decode("ascii") != expected_kind:
            raise ValueError(f"Git source batch metadata is invalid: {path}")
        oid, size = match[1].decode("ascii"), int(match[3])
        identities[path] = oid
        if expected_kind == "blob":
            blobs.append((path, oid, size))
    request = "".join(f"{oid}\n" for _, oid, _ in blobs).encode("ascii")
    payload = _git(["-C", str(repo), "cat-file", "--batch"], cwd=repo, input=request)
    verified = read_git_blob_batch(
        io.BytesIO(payload), [(oid, size) for _, oid, size in blobs]
    )
    # Exhaust the parser even after the last requested blob: trailing data fails.
    contents = {
        path: data for (path, _, _), (data, _) in zip(blobs, verified, strict=True)
    }
    return identities, contents


def fetch_pinned_source(pin: CPythonSource) -> SourceSnapshot:
    """Fetch one pinned tag without blobs and read its stdlib inputs.

    Git verifies every object id it receives, so a tag that resolves to the
    pinned revision yields exactly the tree and header at that revision.
    """
    from molt.temporary_artifacts import OwnedTemporaryDirectory

    with OwnedTemporaryDirectory(prefix="molt-cpython-stdlib-") as scratch:
        repo = Path(scratch)
        _git(["init", "--quiet", "--bare", str(repo)], cwd=repo)

        def git(*args: str) -> bytes:
            return _git(["-C", str(repo), *args], cwd=repo)

        tag_ref = f"refs/tags/{pin.tag}"
        git("remote", "add", "origin", pin.git_url)
        git(
            "fetch",
            "--quiet",
            "--no-tags",
            "--depth=1",
            "--filter=blob:none",
            "origin",
            f"+{tag_ref}:{tag_ref}",
        )
        revision = git("rev-parse", "--verify", f"{tag_ref}^{{commit}}").decode()
        revision = revision.strip()
        if revision != pin.revision:
            raise RuntimeError(
                f"CPython tag {pin.tag} resolves to {revision}, but "
                f"{display_path(PINS_PATH)} pins {pin.revision}"
            )
        paths: list[tuple[str, Literal["blob", "tree"]]] = [
            (HEADER_PATH, "blob"),
            (LIB_PATH, "tree"),
            *(
                (
                    template.format(python=pin.python),
                    "tree" if role == "public_headers" else "blob",
                )
                for role, template in EVIDENCE_PATHS
            ),
        ]
        identities, contents = _git_source_objects(repo, revision, paths)
        header_object_id = identities[HEADER_PATH]
        header = contents[HEADER_PATH]
        lib_object_id = identities[LIB_PATH]
        listing = git("ls-tree", "-r", "-t", "-z", lib_object_id)
        inputs = []
        for role, template in EVIDENCE_PATHS:
            path = template.format(python=pin.python)
            object_id = identities[path]
            if role == "public_headers":
                payload = git("ls-tree", "-r", object_id)
            else:
                payload = contents[path]
            inputs.append(SourceInput(role, path, object_id, payload.decode("utf-8")))
        include_tree = next(i.text for i in inputs if i.role == "public_headers")
        for role, path, object_id in header_evidence(include_tree):
            payload = git("cat-file", "blob", object_id)
            inputs.append(SourceInput(role, path, object_id, payload.decode("utf-8")))
    lines = _header_lines(header)
    return SourceSnapshot(
        python=pin.python,
        tag=pin.tag,
        revision=revision,
        header_object=header_object_id,
        header_lines=lines,
        lib_object=lib_object_id,
        lib_entries=_lib_entries(listing, parse_stdlib_module_names(lines)),
        inputs=tuple(inputs),
    )


def refresh_sources(
    fetch: Callable[[CPythonSource], SourceSnapshot] = fetch_pinned_source,
) -> int:
    """Re-fetch every pinned input; write the snapshot only if all agree.

    Content at a revision the snapshot already records must match its
    receipt; a moved pin replaces that version's inputs. Only this conversion
    accepts prior ordered subsets of today's evidence roles. Every fetched
    cohort must supply the complete current roles before any publication.
    """
    pins = load_cpython_sources(PINS_PATH)
    versions = tuple(sorted(pins, key=_version_key))
    unpinned = [version for version in DEFAULT_PYTHONS if version not in pins]
    if unpinned:
        raise RuntimeError(
            f"{display_path(PINS_PATH)} pins no CPython source for {unpinned}"
        )
    current = (
        _load_snapshot(SNAPSHOT_PATH, refresh_prior=True)
        if SNAPSHOT_PATH.exists()
        else {}
    )
    refreshed: dict[str, SourceSnapshot] = {}
    for version in versions:
        pin = pins[version]
        fetched = _snapshot_from_row(
            _snapshot_row(fetch(pin)), f"fetched CPython {version}"
        )
        if (fetched.python, fetched.tag, fetched.revision) != (
            pin.python,
            pin.tag,
            pin.revision,
        ):
            raise RuntimeError(
                f"fetched CPython {version} does not match its pin; nothing was written"
            )
        prior = current.get(version)
        if prior is not None and prior.revision == fetched.revision:
            expected, actual = prior.receipts(), fetched.receipts()
            mismatched = [path for path in expected if expected[path] != actual[path]]
            if mismatched:
                raise RuntimeError(
                    f"CPython {version} at {fetched.revision}: fetched "
                    f"{', '.join(mismatched)} does not match the receipt in "
                    f"{display_path(SNAPSHOT_PATH)}; nothing was written"
                )
        status = "unchanged" if prior == fetched else "refreshed"
        print(f"{version}: {fetched.tag} ({fetched.revision}) {status}")
        refreshed[version] = fetched
    text = render_snapshot(refreshed)
    if SNAPSHOT_PATH.exists() and SNAPSHOT_PATH.read_text(encoding="utf-8") == text:
        print(f"{display_path(SNAPSHOT_PATH)} current")
        return 0
    write_generated_text(SNAPSHOT_PATH, text)
    print(f"wrote {display_path(SNAPSHOT_PATH)}; now run --write")
    return 0


# ---------------------------------------------------------------------------
# Rendering.
# ---------------------------------------------------------------------------


def _format_tuple(items: tuple[str, ...], *, indent: int) -> str:
    spaces = " " * indent
    lines = ["("]
    for item in items:
        lines.append(f'{spaces}"{item}",')
    lines.append(" " * (indent - 4) + ")")
    return "\n".join(lines)


def _coverage_requirements(snapshots: Mapping[str, SourceSnapshot]) -> str:
    """Only the coverage checker reads this projection. A build selects one pin."""
    rows = [version_data(snapshots[version]) for version in DEFAULT_PYTHONS]
    return (
        json.dumps(
            {
                "versions": DEFAULT_PYTHONS,
                "modules": sorted({name for row in rows for name in row.modules}),
                "packages": sorted({name for row in rows for name in row.packages}),
                "submodules": sorted(
                    {name for row in rows for name in row.py_modules if "." in name}
                ),
                "subpackages": sorted(
                    {name for row in rows for name in row.py_packages if "." in name}
                ),
            },
            indent=2,
        )
        + "\n"
    )


def generated_outputs() -> dict[Path, str]:
    snapshots = pinned_snapshots(None)
    unpinned = [version for version in DEFAULT_PYTHONS if version not in snapshots]
    if unpinned:
        raise RuntimeError(
            f"{display_path(PINS_PATH)} pins no CPython source for {unpinned}"
        )
    return {
        OUT_PATH: _coverage_requirements(snapshots),
        OUT_RELEASE_PATH: render_python_releases(snapshots),
        OUT_PYC_MAGIC_PATH: render_pyc_magic(snapshots),
        OUT_PYC_MAGIC_C_PATH: render_pyc_magic_c(snapshots),
    }


def _source_change_detail(before: str, after: str) -> dict[str, object] | None:
    """One linear changed span, not an inferred minimal/semantic edit script.

    Offsets and lengths count Unicode code points. Each side emits at most
    2048 code points even for one enormous line; complete text stays in the
    hash-bound snapshot. Prefix/suffix never overlap an insertion/deletion.
    """
    if before == after:
        return None
    shared = min(len(before), len(after))
    prefix = 0
    while prefix < shared and before[prefix] == after[prefix]:
        prefix += 1
    suffix = 0
    while suffix < shared - prefix and before[-suffix - 1] == after[-suffix - 1]:
        suffix += 1

    def interval(text: str) -> dict[str, object]:
        end = len(text) - suffix
        length = end - prefix
        head_length = min(length, 1024)
        tail_length = min(length - head_length, 1024)
        return {
            "start_char": prefix,
            "end_char": end,
            "total_chars": len(text),
            "changed_chars": length,
            "head": text[prefix : prefix + head_length],
            "tail": text[end - tail_length : end] if tail_length else "",
            "omitted_chars": length - head_length - tail_length,
        }

    return {
        "common_prefix_chars": prefix,
        "common_suffix_chars": suffix,
        "before": interval(before),
        "after": interval(after),
    }


@dataclass(frozen=True)
class ModuleAssessment:
    module: str
    change: Literal["added", "removed", "changed"]
    upstream_kind: Literal["package", "module"]
    upstream_source: Literal["python", "native-or-builtin", "namespace"]
    current_status: str | None
    current_path: str | None
    current_kind: Literal["package", "module"] | None
    current_sha256: str | None
    status_assessed: bool
    missing: bool
    kind_matches: bool | None
    retention: Literal["retain-for-owning-version-review"] | None
    owner: str = "UNKNOWN"
    witness: str = "UNKNOWN"
    execution_evidence: Literal["UNKNOWN"] = "UNKNOWN"


@dataclass(frozen=True)
class NumericAssessment:
    context: str
    operation: str
    operand_kind: str
    error_class: str
    candidate: str
    declared_observation: bool
    message: str | None
    owner: str = "tools/gen_python_numeric_errors.py"
    witness: str = "UNKNOWN"
    execution_evidence: Literal["UNKNOWN"] = "UNKNOWN"


def _prerequisite_assessment(
    before: VersionData, after: VersionData, *, base: str, candidate: str
) -> dict[str, object]:
    """Join existing implementation/declaration facts, never infer parity."""
    from tools import check_stdlib_intrinsics as stdlib
    from tools import gen_python_numeric_errors as numeric
    from molt.compiler_analysis.python_syntax import PYTHON_SYNTAX_DELTAS
    from molt.target_python import _parse_target_python_version

    syntax_owner = ROOT / "src/molt/compiler_analysis/python_syntax.py"

    analysis_target = _parse_target_python_version(DEFAULT_TARGET_PYTHON_SHORT_VERSION)

    def namespace_paths() -> tuple[tuple[Path, Path], ...]:
        return tuple(stdlib._provider_sources(analysis_target))

    left = set(before.modules) | set(before.py_modules)
    right = set(after.modules) | set(after.py_modules)

    def membership(name: str, data: VersionData) -> tuple[bool, ...]:
        return tuple(
            name in getattr(data, field)
            for field in ("modules", "packages", "py_modules", "py_packages")
        )

    changes = (
        ("added", right - left, after),
        ("removed", left - right, before),
        (
            "changed",
            {
                name
                for name in left & right
                if membership(name, before) != membership(name, after)
            },
            after,
        ),
    )
    namespace = namespace_paths()
    current_paths = {
        stdlib._module_entry(logical)[0]: path for logical, path in namespace
    }
    logical_paths = {path: logical for logical, path in namespace}
    needs_status = any(
        names & current_paths.keys()
        for change, names, _ in changes
        if change != "removed"
    )
    removed_paths = tuple(
        current_paths[name] for name in sorted(left - right) if name in current_paths
    )
    # Absence needs only namespace membership; removed names need physical
    # retention facts. Added/changed status needs the full namespace, once.
    paths = (
        (*current_paths.values(), stdlib.STDLIB_FULL_COVERAGE_MANIFEST, numeric.SOURCE)
        if needs_status
        else (*removed_paths, numeric.SOURCE)
    )
    identities = {
        path: capture_stable_regular_file(path, label="source assessment input")[0]
        for path in paths
    }
    statuses = stdlib.stdlib_module_statuses(analysis_target) if needs_status else {}
    contexts = numeric.load_policy(numeric.SOURCE)
    if namespace_paths() != namespace:
        raise RuntimeError("current stdlib membership changed during source assessment")
    rows = []
    for change, names, upstream in changes:
        for name in sorted(names):
            package = name in upstream.packages or name in upstream.py_packages
            source = (
                "python"
                if name in upstream.py_modules
                else "namespace"
                if package
                else "native-or-builtin"
            )
            path = current_paths.get(name)
            assessed = change != "removed" and path is not None
            status = statuses[name][0] if assessed else "UNKNOWN" if path else None
            current_kind = (
                ("package" if path.name == "__init__.py" else "module")
                if path
                else None
            )
            expected_kind = "package" if package else "module"
            rows.append(
                ModuleAssessment(
                    module=name,
                    change=change,
                    upstream_kind=expected_kind,
                    upstream_source=source,
                    current_status=status,
                    current_path=stdlib._display_path(logical_paths[path])
                    if path
                    else None,
                    current_kind=current_kind,
                    current_sha256=identities[path].sha256 if path else None,
                    status_assessed=assessed,
                    missing=path is None,
                    kind_matches=current_kind == expected_kind if path else None,
                    retention="retain-for-owning-version-review"
                    if change == "removed"
                    else None,
                )
            )
    numeric_rows = [
        NumericAssessment(
            context=context.name,
            operation=context.operation,
            operand_kind=context.operand_kind,
            error_class=context.error_class,
            candidate=candidate,
            declared_observation=candidate in context.messages,
            message=context.messages.get(candidate),
        )
        for context in contexts
    ]
    syntax_rows = [
        {
            "family": delta.family.value,
            "minimum_version": ".".join(map(str, delta.minimum_version)),
            "introduced_in_delta": (
                _version_key(base) < delta.minimum_version <= _version_key(candidate)
            ),
            "pep_url": delta.pep_url,
            "admission_disposition": delta.disposition,
            "owner": stdlib._display_path(syntax_owner),
            "witness_paths": list(delta.witness_paths),
            "execution_evidence": "UNKNOWN",
        }
        for delta in PYTHON_SYNTAX_DELTAS
    ]
    for identity in identities.values():
        verify_stable_regular_file_identity(
            identity, label="source assessment input", hash_content=True
        )
    source_rows = [
        {
            "path": stdlib._display_path(logical_paths.get(path, path)),
            "sha256": identity.sha256,
        }
        for path, identity in identities.items()
    ]
    return {
        "analysis_target": analysis_target.short,
        "current_namespace_sha256": _sha256(
            json.dumps(
                [stdlib._display_path(logical) for logical, _ in namespace]
            ).encode("utf-8")
        ),
        "status_analysis_used": needs_status,
        "current_source_inputs": source_rows,
        "modules": [asdict(row) for row in rows],
        "numeric_contexts": [asdict(row) for row in numeric_rows],
        "syntax_families": syntax_rows,
        "syntax_metadata_sha256": _sha256(
            json.dumps(syntax_rows, sort_keys=True, separators=(",", ":")).encode(
                "utf-8"
            )
        ),
        "syntax_source_binding": "loaded-canonical-metadata; owner-path-is-a-review-pointer",
        "syntax_inventory_scope": "known-tracked-families-only",
        "interpretation": (
            "Current-source status and declared observations are prerequisites, "
            "not candidate-target execution or full-coverage attestations. "
            "UNKNOWN owner, witness and execution evidence require owning review."
        ),
    }


def source_comparison(base: str, candidate: str) -> dict[str, object]:
    """Compare pinned source facts without admitting or qualifying a target."""
    pins_identity, _ = capture_stable_regular_file(
        PINS_PATH, label="CPython source pins"
    )
    snapshot_identity, _ = capture_stable_regular_file(
        SNAPSHOT_PATH, label="CPython source snapshot"
    )
    snapshots = pinned_snapshots((base, candidate))
    if (
        capture_stable_regular_file(PINS_PATH, label="CPython source pins")[0]
        != pins_identity
        or capture_stable_regular_file(SNAPSHOT_PATH, label="CPython source snapshot")[
            0
        ]
        != snapshot_identity
    ):
        raise RuntimeError("CPython source evidence changed during comparison")
    before, after = snapshots[base], snapshots[candidate]

    def coordinate(snapshot: SourceSnapshot) -> dict[str, object]:
        # Reference patches derive from these pinned sources, so there is no
        # configured copy to compare (docs/design/python_version_authority.md).
        return {
            "python": snapshot.python,
            "tag": snapshot.tag,
            "revision": snapshot.revision,
            "admitted_target": snapshot.python in DEFAULT_PYTHONS,
            "qualification": "requires-source-bound-execution-receipts",
        }

    left, right = version_data(before), version_data(after)
    membership = {}
    for field in ("modules", "packages", "py_modules", "py_packages"):
        a, b = set(getattr(left, field)), set(getattr(right, field))
        membership[field] = {"added": sorted(b - a), "removed": sorted(a - b)}
    evidence = []
    old = {item.role: item for item in before.inputs}
    new = {item.role: item for item in after.inputs}

    def receipt(item: SourceInput | None) -> dict[str, object] | None:
        if item is None:
            return None
        return {
            "path": item.path,
            "git_object": item.git_object,
            "sha256": item.sha256(),
        }

    for role in dict.fromkeys((*old, *new)):
        a, b = old.get(role), new.get(role)
        texts = (a.text if a else "", b.text if b else "")
        evidence.append(
            {
                "role": role,
                "before": receipt(a),
                "after": receipt(b),
                "changed": texts[0] != texts[1],
                "changed_interval": _source_change_detail(*texts),
            }
        )
    assessment = _prerequisite_assessment(left, right, base=base, candidate=candidate)
    for identity in (pins_identity, snapshot_identity):
        verify_stable_regular_file_identity(
            identity, label="CPython comparison authority", hash_content=True
        )
    return {
        "schema": "molt.cpython-source-comparison.v2",
        "custody": {
            "pins_sha256": pins_identity.sha256,
            "snapshot_sha256": snapshot_identity.sha256,
            "admitted_catalog": list(DEFAULT_PYTHONS),
        },
        "before": coordinate(before),
        "after": coordinate(after),
        "stdlib_membership": membership,
        "source_inputs": evidence,
        "prerequisites": assessment,
        "interpretation": "Source changes require owning-contract review; unchanged bytes are not behavioral qualification.",
    }


def main(argv: list[str] | None = None) -> int:
    # Refreshing the pinned inputs is this generator's own mode; checking and
    # writing the outputs stay with the shared generator command line.
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--refresh-sources", action="store_true")
    parser.add_argument("--compare-sources", nargs=2, metavar=("BASE", "CANDIDATE"))
    parser.add_argument("--report", type=Path)
    refresh, rest = parser.parse_known_args(argv)
    if refresh.compare_sources:
        if refresh.refresh_sources or rest or refresh.report is None:
            parser.error(
                "--compare-sources requires --report and takes no generator/refresh options"
            )
        report = (
            json.dumps(source_comparison(*refresh.compare_sources), indent=2) + "\n"
        )
        write_generated_text(refresh.report, report)
        return 0
    if refresh.report is not None:
        parser.error("--report requires --compare-sources")
    if refresh.refresh_sources:
        if rest:
            parser.error("--refresh-sources takes no other option")
        return refresh_sources()
    return generator_main(generated_outputs, rest, description=__doc__)


if __name__ == "__main__":
    raise SystemExit(main())
