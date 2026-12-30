"""Logical module registry, including stable row IDs and build diagnostics.

The compiler admits these rows and owns the packed runtime image and
initializer relocations. The registry digest binds the original logical rows
to both the emitted diagnostics and the linked runtime registry.
"""

from __future__ import annotations

import hashlib
import json
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from typing import TYPE_CHECKING, NamedTuple, TypedDict

from molt._python_release_generated import CPYTHON_C_MODULES
from molt.cli.models import ModuleSourceRole
from molt.target_python import TargetPythonVersion
from molt.wasm_artifact import wasm_data_object
from molt._intrinsic_symbols import (
    INTRINSIC_MANIFEST_FINGERPRINT,
    RUNTIME_ROOTS,
    RUNTIME_ROOTS_FINGERPRINT,
)
from molt._wasm_abi_generated import (
    MODULE_FLAG_FIXED,
    MODULE_FLAG_HAS_BODY,
    MODULE_FLAG_HAS_LOCATION,
    MODULE_FLAG_KNOWN_MASK,
    MODULE_FLAG_PACKAGE,
    MODULE_FLAG_REINIT_RESURRECT,
    MODULE_FLAG_STDLIB_PROVIDER,
    MODULE_KIND_CODES,
    MODULE_REGISTRY_SCHEMA_VERSION,
    MODULE_SOURCE_DIGESTS_HEADER,
    MODULE_SOURCE_DIGESTS_SYMBOL,
    MODULE_SOURCE_DIGEST_ROW,
    NO_MODULE_ID,
    ModuleRegistryKind,
)

if TYPE_CHECKING:
    from molt.capability_manifest import ResolvedRuntimePolicy
    from molt.cli.module_source import SourceFileDigest, _ModuleSourceCatalog

MODULE_REGISTRY_BLOB_SYMBOL = "molt_module_registry_blob"
MODULE_READY_SYMBOL = "molt_module_ready"


# Reinit policy after `del sys.modules[name]` (design §4.3 / parity row 5.8):
# source modules fully re-execute. The runtime extension initializer owns
# phase-aware reinit: legacy single-phase m_size==-1 uses its first successful
# dict snapshot; reinitializable single-phase and multi-phase modules rerun.
def is_dunder_name(name: str) -> bool:
    """Dunder names keep the by-name namespace path (metadata windows, PEP
    649 hooks, ModuleType descriptors); they never receive a global slot."""
    return len(name) > 4 and name.startswith("__") and name.endswith("__")


def _valid_global_layout(names: object) -> bool:
    return (
        isinstance(names, tuple)
        and all(
            isinstance(name, str) and name and not is_dunder_name(name)
            for name in names
        )
        and list(names) == sorted(set(names))
    )


def _row_deps(value: object) -> tuple[object, ...]:
    if isinstance(value, list | tuple):
        return tuple(value)
    return ()


def _optional_row_index(
    value: object,
    *,
    row_name: object,
    field: str,
    names: Sequence[str],
    problems: list[str],
) -> int | None:
    if value is None:
        return None
    if not isinstance(value, int):
        problems.append(f"row {row_name!r} {field} is not an integer: {value!r}")
        return None
    if value < 0 or value >= len(names):
        problems.append(f"row {row_name!r} {field} index out of range: {value}")
        return None
    return value


# The runtime itself participates in the construction of these two (sys
# populates argv/stdio during publication), so every build initializes them.
# They still initialize through MODULE_INIT_TABLE.
RUNTIME_BUILTIN_MODULES = frozenset({"sys", "builtins"})


@dataclass(frozen=True)
class ModuleRegistryEntry:
    """One module admitted to the binary image closure."""

    name: str
    kind: ModuleRegistryKind
    has_location: bool
    is_stdlib_provider: bool
    init_symbol: str = ""
    alias_of: str = ""
    # On the `__main__` row of a program that runs a module by name (`-m`):
    # that module. Its row gives `__main__` its spec. A script has none.
    runs_module: str = ""
    deps: tuple[str, ...] = ()
    is_package: bool = False
    origin: str = ""
    portions: tuple[str, ...] = ()
    # The module namespace's global slot layout: strictly sorted non-dunder
    # names (call_anatomy.md 4.5). Slot k of the runtime table is globals[k].
    globals: tuple[str, ...] = ()
    # No code can change what ``import name`` yields (MODULE_FLAG_FIXED).
    fixed: bool = False
    # Source/namespace proof for compiler fromlist lowering, outside the blob.
    import_path_probe_observable: bool = False

    def __post_init__(self) -> None:
        if not _valid_global_layout(self.globals):
            raise ValueError(
                f"module registry entry '{self.name}' globals must be strictly "
                "sorted non-dunder names"
            )
        if self.kind not in MODULE_KIND_CODES:
            raise ValueError(
                f"module registry entry '{self.name}' has unknown kind '{self.kind}'"
            )
        if not isinstance(self.has_location, bool):
            raise TypeError("module registry has_location must be bool")
        if not isinstance(self.is_stdlib_provider, bool):
            raise TypeError("module registry is_stdlib_provider must be bool")
        if self.kind == "namespace_parent":
            if (
                not isinstance(self.portions, tuple)
                or not self.portions
                or any(
                    not isinstance(portion, str) or not portion
                    for portion in self.portions
                )
                or not self.is_package
                or self.has_location
                or self.origin
                or self.init_symbol
                or self.is_stdlib_provider
            ):
                raise ValueError(
                    f"namespace registry entry '{self.name}' requires portions and a package with no origin, location or body"
                )
        elif self.portions:
            raise ValueError(
                f"non-namespace registry entry '{self.name}' carries portions"
            )
        if self.kind == "runtime_builtin" and not self.init_symbol:
            raise ValueError(
                f"runtime builtin registry entry '{self.name}' requires init_symbol"
            )
        if self.kind == "alias":
            if not self.alias_of:
                raise ValueError(
                    f"alias registry entry '{self.name}' requires alias_of"
                )
            if self.init_symbol:
                raise ValueError(
                    "alias registry entries own no init lane: "
                    f"'{self.name}' must not carry init_symbol "
                    "(alias resolution happens inside molt_module_ensure)"
                )
        elif self.alias_of:
            raise ValueError(
                f"registry entry '{self.name}' has alias_of but kind '{self.kind}'"
            )
        if self.runs_module and (self.name != "__main__" or self.kind != "source"):
            raise ValueError(
                f"registry entry '{self.name}' cannot run module '{self.runs_module}'"
            )


@dataclass(frozen=True)
class ModuleRegistryRow:
    id: int
    name: str
    kind: ModuleRegistryKind
    kind_code: int
    parent: int | None
    # The provider of an alias, or the module that `__main__` runs by name.
    alias_target: int | None
    init_symbol: str
    flags: int
    deps: tuple[str, ...] = ()
    origin: str = ""
    portions: tuple[str, ...] = ()
    globals: tuple[str, ...] = ()
    # Index into ``RUNTIME_ROOTS`` when the runtime imports this row.
    runtime_root: int | None = None
    import_path_probe_observable: bool = False

    @property
    def leaf_attr(self) -> str:
        return self.name.rsplit(".", 1)[-1]


# A module without proven builtin loads.
_NO_BUILTINS: tuple[int, ...] = (0, 0, 0, 0)


class _RegistryCatalogRow(NamedTuple):
    name: str
    init_symbol: str | None
    parent: int | None
    alias_target: int | None
    kind: int
    flags: int
    runtime_root: int | None
    origin: str
    portions: tuple[str, ...]
    globals: tuple[str, ...]
    static_cells: int | None
    # IdentityMask words: the builtins every global load of the module finds.
    builtins: tuple[int, ...]


class _RegistryCatalog(TypedDict):
    schema: int
    registry_digest: str
    roots_fingerprint: int
    manifest_fingerprint: int
    catalog_rows: list[_RegistryCatalogRow]


@dataclass(frozen=True)
class ModuleRegistry:
    schema: int
    digest: str
    rows: tuple[ModuleRegistryRow, ...]
    _id_by_name: Mapping[str, int] = field(
        repr=False, hash=False, compare=False, default_factory=dict
    )

    def id_of(self, name: str) -> int | None:
        return self._id_by_name.get(name)

    def row_of(self, name: str) -> ModuleRegistryRow | None:
        row_id = self.id_of(name)
        return None if row_id is None else self.rows[row_id]

    def _terminal_row(self, row: ModuleRegistryRow) -> ModuleRegistryRow:
        while row.kind == "alias":
            assert row.alias_target is not None
            row = self.rows[row.alias_target]
        return row

    def ensure_lane_id(self, name: str) -> int | None:
        """The row id when ``molt_module_ensure(id)`` can fully own this
        import: the row (after alias resolution) must carry an init lane.
        Rows without one keep the dynamic import lane so the importlib
        fallback ladder (runtime-root spec imports) is preserved."""
        row = self.row_of(name)
        if row is None:
            return None
        return row.id if self._terminal_row(row).init_symbol else None

    def closed_import_id(self, name: str) -> int | None:
        """The row id when an import of ``name`` may take the closed lowering
        (bedrock §13 IC3): an init lane, and the row is Fixed (no redirect
        and no spec writer), so its ready word may be set."""
        row_id = self.ensure_lane_id(name)
        if row_id is None or not self.rows[row_id].flags & MODULE_FLAG_FIXED:
            return None
        return row_id

    def requires_fromlist_path_probe(self, name: str) -> bool:
        """Whether eliding the probe could change the result or skip a hook."""
        row = self.row_of(name)
        if row is None:
            return True
        terminal = self._terminal_row(row)
        return (
            bool(terminal.flags & MODULE_FLAG_PACKAGE)
            or row.import_path_probe_observable
            or terminal.import_path_probe_observable
        )

    def source_digests(self, file_digests: Mapping[str, SourceFileDigest]) -> bytes:
        """The data object of the program's source digests: one row for each
        module whose origin is a captured source file.

        ``file_digests`` gives the digest of each captured file by path. A
        module of the toolchain reports a fixed virtual path, never its file
        (``molt.logical_source_paths``), so it has no row here.
        """
        rows = [
            MODULE_SOURCE_DIGEST_ROW.pack(row.id, *file_digests[row.origin])
            for row in self.rows
            if row.origin in file_digests
        ]
        header = MODULE_SOURCE_DIGESTS_HEADER.pack(
            bytes.fromhex(self.digest)[:16], len(rows)
        )
        return header + b"".join(rows)

    def init_symbols(self) -> tuple[str, ...]:
        return tuple(sorted({row.init_symbol for row in self.rows if row.init_symbol}))

    def registry_json_payload(self) -> dict[str, object]:
        """The ``module_registry.json`` diagnostics projection."""
        return {
            "schema": self.schema,
            "registry_digest": self.digest,
            "blob_symbol": MODULE_REGISTRY_BLOB_SYMBOL,
            "rows": [
                {
                    "id": row.id,
                    "name": row.name,
                    "kind": row.kind,
                    "parent": row.parent,
                    "alias_target": row.alias_target,
                    "init_symbol": row.init_symbol,
                    "flags": row.flags,
                    "deps": list(row.deps),
                    "origin": row.origin,
                    "portions": list(row.portions),
                    "globals": list(row.globals),
                    "runtime_root": row.runtime_root,
                }
                for row in self.rows
            ],
        }

    def backend_ir_payload(
        self,
        static_cells: Mapping[str, int] | None = None,
        builtins: Mapping[str, tuple[int, ...]] | None = None,
    ) -> _RegistryCatalog:
        """Carry logical rows to the compiler's existing program-header admission."""
        return {
            "schema": self.schema,
            "registry_digest": self.digest,
            "roots_fingerprint": RUNTIME_ROOTS_FINGERPRINT,
            "manifest_fingerprint": INTRINSIC_MANIFEST_FINGERPRINT,
            "catalog_rows": [
                _RegistryCatalogRow(
                    name=row.name,
                    init_symbol=row.init_symbol or None,
                    parent=row.parent,
                    alias_target=row.alias_target,
                    kind=row.kind_code,
                    flags=row.flags,
                    runtime_root=row.runtime_root,
                    origin=row.origin,
                    portions=row.portions,
                    globals=row.globals,
                    static_cells=static_cells.get(row.name)
                    if static_cells is not None
                    else None,
                    builtins=builtins.get(row.name, _NO_BUILTINS)
                    if builtins is not None
                    else _NO_BUILTINS,
                )
                for row in self.rows
            ],
        }


def registry_digest_for_rows(
    rows: Iterable[Mapping[str, object]], *, schema: int
) -> str:
    """Canonical registry digest: sha256 over the sorted canonical row JSON.

    ``rows`` must provide ``name``, ``kind``, ``parent``, ``alias_target``,
    ``init_symbol``, ``flags``, ``deps`` and ``runtime_root``.  ``id`` is derived (sorted-name
    order), so it does not participate in the digest.
    """
    canonical = [
        {
            "name": row["name"],
            "kind": row["kind"],
            "parent": row["parent"],
            "alias_target": row["alias_target"],
            "init_symbol": row["init_symbol"],
            "flags": row["flags"],
            "deps": list(_row_deps(row.get("deps", ()))),
            "origin": row.get("origin", ""),
            "portions": list(_row_deps(row.get("portions", ()))),
            "globals": list(_row_deps(row.get("globals", ()))),
            "runtime_root": row.get("runtime_root"),
        }
        for row in rows
    ]
    canonical.sort(key=lambda row: str(row["name"]))
    payload = json.dumps(
        {"schema": schema, "rows": canonical},
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


def build_module_registry(
    entries: Iterable[ModuleRegistryEntry],
) -> ModuleRegistry:
    """Assemble the per-build registry from the closure plan entries.

    Ids are dense and assigned in sorted-canonical-name order (deterministic
    and reproducible-build-stable for a given closure, design §2.1).
    """
    by_name: dict[str, ModuleRegistryEntry] = {}
    for entry in entries:
        if not entry.name:
            raise ValueError("module registry entry with empty name")
        existing = by_name.get(entry.name)
        if existing is None:
            by_name[entry.name] = entry
            continue
        if existing == entry:
            continue
        raise ValueError(
            f"conflicting module registry entries for '{entry.name}': "
            f"{existing} vs {entry}"
        )
    ordered_names = sorted(by_name)
    if len(ordered_names) > NO_MODULE_ID:
        raise ValueError("module registry row count exceeds the u32 ModuleId domain")
    id_by_name = {name: idx for idx, name in enumerate(ordered_names)}

    # Alias targets must exist and terminate (no alias-of-alias cycles).
    # A write reached through any spelling can affect the shared module.
    alias_path_probes: set[str] = set()
    for name, entry in by_name.items():
        if entry.kind != "alias":
            continue
        seen = {name}
        cursor = entry.alias_of
        while True:
            target = by_name.get(cursor)
            if target is None:
                raise ValueError(
                    f"alias module '{name}' targets '{cursor}' which is not in "
                    "the compiled closure"
                )
            if target.kind != "alias":
                if entry.import_path_probe_observable:
                    alias_path_probes.add(cursor)
                break
            if cursor in seen:
                raise ValueError(f"alias cycle through module '{cursor}'")
            seen.add(cursor)
            cursor = target.alias_of

    rows: list[ModuleRegistryRow] = []
    for idx, name in enumerate(ordered_names):
        entry = by_name[name]
        parent: int | None = None
        if "." in name:
            parent_name = name.rsplit(".", 1)[0]
            parent = id_by_name.get(parent_name)
        alias_target: int | None = None
        if entry.kind == "alias":
            alias_target = id_by_name[entry.alias_of]
        elif entry.runs_module:
            alias_target = id_by_name[entry.runs_module]
        flags = 0
        if entry.kind == "extension":
            flags |= MODULE_FLAG_REINIT_RESURRECT
        if entry.is_package:
            flags |= MODULE_FLAG_PACKAGE
        if entry.init_symbol:
            flags |= MODULE_FLAG_HAS_BODY
        if entry.has_location:
            flags |= MODULE_FLAG_HAS_LOCATION
        if entry.is_stdlib_provider:
            flags |= MODULE_FLAG_STDLIB_PROVIDER
        if entry.fixed:
            flags |= MODULE_FLAG_FIXED
        rows.append(
            ModuleRegistryRow(
                id=idx,
                name=name,
                kind=entry.kind,
                kind_code=MODULE_KIND_CODES[entry.kind],
                parent=parent,
                alias_target=alias_target,
                init_symbol=entry.init_symbol,
                flags=flags,
                deps=tuple(sorted(set(entry.deps))),
                origin=entry.origin,
                portions=entry.portions,
                globals=entry.globals,
                runtime_root=(
                    RUNTIME_ROOTS.index(name) if name in RUNTIME_ROOTS else None
                ),
                import_path_probe_observable=(
                    entry.import_path_probe_observable or name in alias_path_probes
                ),
            )
        )
    digest = registry_digest_for_rows(
        (
            {
                "name": row.name,
                "kind": row.kind,
                "parent": None if row.parent is None else rows[row.parent].name,
                "alias_target": (
                    None if row.alias_target is None else rows[row.alias_target].name
                ),
                "init_symbol": row.init_symbol,
                "flags": row.flags,
                "deps": row.deps,
                "origin": row.origin,
                "portions": row.portions,
                "globals": row.globals,
                "runtime_root": row.runtime_root,
            }
            for row in rows
        ),
        schema=MODULE_REGISTRY_SCHEMA_VERSION,
    )
    return ModuleRegistry(
        schema=MODULE_REGISTRY_SCHEMA_VERSION,
        digest=digest,
        rows=tuple(rows),
        _id_by_name=id_by_name,
    )


def program_source_digests(
    registry: ModuleRegistry,
    sources: _ModuleSourceCatalog,
    policy: ResolvedRuntimePolicy,
) -> bytes:
    """The source digests that the program carries. A denial of ``fs.read``
    empties them: the runtime sees grants only, so without a digest it shows no
    source line that the grant does not cover."""
    return registry.source_digests(
        {} if policy.denies_source_lines else sources.program_file_digests()
    )


def wasm_source_digests_object(source_digests: bytes) -> bytes:
    """The digests as a wasm32 link input of their own."""
    return wasm_data_object(MODULE_SOURCE_DIGESTS_SYMBOL, source_digests)


def compiled_module_kind(
    name: str,
    *,
    source_role: ModuleSourceRole,
    has_init: bool,
    target_python: TargetPythonVersion,
) -> ModuleRegistryKind:
    """Kind of a row with a compiled body.

    A provider of a module that CPython implements in C is a built-in module:
    the runtime gives it `BuiltinImporter`, the origin `built-in` and no
    `__file__` (HF-1407). A row without a body cannot be imported.
    """
    if name in RUNTIME_BUILTIN_MODULES or (
        has_init
        and source_role == "stdlib"
        and name in CPYTHON_C_MODULES[target_python.short]
    ):
        return "runtime_builtin"
    return "source"


def check_registry_json_payload(payload: Mapping[str, object]) -> list[str]:
    """G1/G7 check: re-derive the digest from a ``module_registry.json``
    payload and report every projection-consistency violation."""
    problems: list[str] = []
    schema = payload.get("schema")
    if schema != MODULE_REGISTRY_SCHEMA_VERSION:
        problems.append(
            f"schema mismatch: payload has {schema!r}, authority is "
            f"{MODULE_REGISTRY_SCHEMA_VERSION}"
        )
    raw_rows = payload.get("rows")
    if not isinstance(raw_rows, list):
        return problems + ["payload has no rows list"]
    rows: list[dict[str, object]] = []
    for idx, row in enumerate(raw_rows):
        if not isinstance(row, Mapping):
            problems.append(f"row {idx} is not an object")
            continue
        rows.append({str(key): value for key, value in row.items()})
    names: list[str] = []
    for idx, row in enumerate(rows):
        name = row.get("name")
        if not isinstance(name, str):
            problems.append(f"row {idx} has non-string name {name!r}")
            name = str(name)
        names.append(name)
    if names != sorted(names):  # id order is sorted-name order
        problems.append("rows are not in sorted-name (id) order")
    name_to_id = {name: idx for idx, name in enumerate(names)}
    canonical_rows = []
    for idx, row in enumerate(rows):
        if row.get("id") != idx:
            problems.append(f"row {row.get('name')!r} has id {row.get('id')} != {idx}")
        row_name = row.get("name")
        init_symbol = row.get("init_symbol", "")
        flags = row.get("flags")
        portions = row.get("portions")
        if not isinstance(portions, list) or any(
            not isinstance(portion, str) or not portion for portion in portions
        ):
            problems.append(
                f"row {row_name!r} portions must be a required list of nonempty strings"
            )
        if row.get("kind") == "namespace_parent":
            if (
                not portions
                or init_symbol
                or row.get("origin")
                or not isinstance(flags, int)
                or flags & ~MODULE_FLAG_FIXED != MODULE_FLAG_PACKAGE
            ):
                problems.append(
                    f"namespace registry row {row_name!r} requires portions and no origin, location or body"
                )
        elif portions:
            problems.append(f"non-namespace registry row {row_name!r} carries portions")
        global_layout = row.get("globals")
        if not isinstance(global_layout, list) or not _valid_global_layout(
            tuple(global_layout)
        ):
            problems.append(
                f"row {row_name!r} globals must be a required strictly sorted list "
                "of non-dunder names"
            )
        valid_flags = (
            type(flags) is int
            and 0 <= flags <= 0xFF
            and flags & ~MODULE_FLAG_KNOWN_MASK == 0
        )
        if not valid_flags:
            problems.append(
                f"row {row_name!r} flags must be a required integer byte "
                f"containing only known bits: {flags!r}"
            )
        if row.get("kind") == "runtime_builtin" and (
            not isinstance(init_symbol, str)
            or not init_symbol
            or not valid_flags
            or not flags & MODULE_FLAG_HAS_BODY
        ):
            problems.append(
                f"runtime builtin registry row {row_name!r} requires an init body"
            )
        parent = _optional_row_index(
            row.get("parent"),
            row_name=row_name,
            field="parent",
            names=names,
            problems=problems,
        )
        alias_target = _optional_row_index(
            row.get("alias_target"),
            row_name=row_name,
            field="alias_target",
            names=names,
            problems=problems,
        )
        runtime_root = row.get("runtime_root")
        expected_root = (
            RUNTIME_ROOTS.index(str(row_name)) if row_name in RUNTIME_ROOTS else None
        )
        if runtime_root != expected_root:
            problems.append(
                f"row {row_name!r} runtime_root {runtime_root!r} != {expected_root!r}"
            )
        canonical_rows.append(
            {
                "name": row_name,
                "kind": row.get("kind"),
                "parent": None if parent is None else names[parent],
                "alias_target": None if alias_target is None else names[alias_target],
                "init_symbol": row.get("init_symbol", ""),
                "flags": flags,
                "deps": _row_deps(row.get("deps", ())),
                "origin": row.get("origin", ""),
                "portions": _row_deps(portions),
                "globals": _row_deps(global_layout),
                "runtime_root": runtime_root,
            }
        )
        expected_parent = (
            name_to_id.get(str(row_name).rsplit(".", 1)[0])
            if "." in str(row_name)
            else None
        )
        if parent != expected_parent:
            problems.append(
                f"row {row.get('name')!r} parent {parent} != derived {expected_parent}"
            )
    digest = registry_digest_for_rows(
        canonical_rows, schema=MODULE_REGISTRY_SCHEMA_VERSION
    )
    if payload.get("registry_digest") != digest:
        problems.append(
            "registry_digest mismatch: payload has "
            f"{payload.get('registry_digest')!r}, recomputed {digest!r}"
        )
    return problems
