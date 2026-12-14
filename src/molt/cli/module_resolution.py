from __future__ import annotations

from molt.compiler_analysis.python_string_facts import (
    SourceStringArguments,
)
from molt.compiler_analysis.native_support_slice import ModuleBodySelection

import ast
from collections import Counter
from collections.abc import Callable, Generator, Mapping, Sequence, Set as AbstractSet
from contextlib import contextmanager
import functools
import hashlib
import os
from dataclasses import dataclass, field
from pathlib import Path
from time import perf_counter
from typing import Literal, TYPE_CHECKING, TypedDict

if TYPE_CHECKING:
    from molt.cli.python_import_resolution import LocalPythonModuleResolver
    from molt.cli.stdlib_source_summaries import InstalledStdlibSourceSummaries

from molt._python_release_generated import (
    CPYTHON_C_MODULES,
    ABSENT_STDLIB_ROOTS_BY_TARGET,
)
from molt._stdlib_members_generated import (
    CPYTHON_RUNTIME_IMPORTS,
    CPYTHON_SOURCE_MODULES,
)
from molt.backend_protocol_generated import StdlibMember
from molt.cli import module_source as _module_source
from molt.cli.python_import_topology import ExactEntryKind, PythonImportTopology
from molt.source_root import compiler_source_root
from molt.compiler_analysis.python_imports import ImportScanMode
from molt.cli.models import (
    _RuntimeImportScanCustody,
    ImportQueryClosure,
    ImportScanAdmission,
    ImportScanObservation,
    PersistedImportScanObservation,
    ImportScanEvidence,
    ImportScanQuery,
    _CompleteImportScan,
)
from molt.compiler_analysis.python_imports import _ImportDiscoveryProjection
from molt.compiler_analysis.python_import_scan import (
    ScanPremiseReads,
    SourceImportPurpose,
    collect_scan_premise_reads,
    replay_scan_premise_reads,
)
from molt.compiler_analysis.python_namespace_graph import (
    SourceModulePublications,
    PythonNamespacePremise,
)
from molt.compiler_analysis.python_identity_catalog_generated import (
    CANONICAL_IMPORT_IDENTITIES,
)
from molt.compiler_analysis.python_source_keys import (
    PythonSourceKey,
    PythonSourceLocations,
    _PythonAstDigestAdmission,
)
from molt.python_canonical_ast import canonical_module_digest
from molt.target_python import (
    TargetPythonVersion,
    _DEFAULT_TARGET_PYTHON_VERSION,
    _parse_source_for_target,
)
from molt.cli.env_paths import (
    _molt_venv_site_packages,
    _vendor_roots,
    _venv_site_packages,
)
from molt.cli.project_roots import _is_path_within
from molt.cli.syntax_facts import SyntaxFactsTable, default_syntax_facts_table
from molt.logical_source_paths import ToolchainPackageRoot

_ModuleRootAliases = tuple[tuple[str, Path], ...]
_ResolutionContext = tuple[tuple[Path, ...], Path, frozenset[str]]
_ImportScanCacheKey = tuple[
    Path,
    str | None,
    bool,
    ImportScanMode,
    PythonSourceKey | None,
    SourceStringArguments,
    str,
    str | None,
    str,
    # A runtime-import owner's scan: it defers to the catalog, any generation.
    bool,
    SourceImportPurpose,
]
_ImportScanCacheEntry = tuple[_ImportDiscoveryProjection, ScanPremiseReads]


@dataclass(frozen=True, slots=True)
class ModuleRootResolution:
    roots: tuple[Path, ...]
    external_roots: tuple[Path, ...]
    # Project, cwd, src and vendor roots: the program's own source.
    program_roots: tuple[Path, ...]
    # MOLT_MODULE_ROOTS entries whose paths do not exist. Explicit env roots
    # are operator intent; dropping one silently turns a one-line config error
    # into an unattributable downstream custody failure, so callers fail
    # closed on any missing entry.
    missing_env_roots: tuple[str, ...] = ()
    module_root_aliases: tuple[tuple[str, Path], ...] = ()


def resolve_module_roots(
    project_root: Path,
    cwd_root: Path,
    *,
    entry_search_root: Path | None,
    respect_pythonpath: bool,
    lib_paths: list[str] | None = None,
    env: Mapping[str, str] | None = None,
    source_cwd: Path | None = None,
    import_topology: PythonImportTopology | None = None,
) -> ModuleRootResolution:
    topology = import_topology or PythonImportTopology()
    request_env = os.environ if env is None else env
    request_cwd = Path.cwd() if source_cwd is None else source_cwd
    module_roots: list[Path] = []
    external_roots: list[Path] = []
    internal_roots: set[Path] = set()

    def add_root(path: Path, *, external: bool) -> None:
        selected = topology.probe(path)
        resolved = selected.path if selected is not None else path.resolve()
        module_roots.append(resolved)
        if external and resolved not in internal_roots:
            external_roots.append(resolved)
        if not external:
            internal_roots.add(resolved)

    # Search order starts with the entry's sys.path[0], independently of
    # program ownership. Project/cwd roots still own program sources below,
    # but must not make an enclosing package importable from a script.
    if entry_search_root is not None:
        # The entry authority already chose physical POSIX or lexical Windows
        # semantics. Observe custody without canonicalizing that choice again.
        topology.probe(entry_search_root)
        module_roots.append(entry_search_root)
        internal_roots.add(entry_search_root)
    hermetic_module_roots = request_env.get(
        "MOLT_HERMETIC_MODULE_ROOTS", ""
    ).lower() in {
        "1",
        "true",
        "yes",
        "on",
    }
    missing_env_roots: list[str] = []
    module_root_aliases: list[tuple[str, Path]] = []
    extra_roots = request_env.get("MOLT_MODULE_ROOTS", "")
    if extra_roots:
        for entry in extra_roots.split(os.pathsep):
            if not entry:
                continue
            alias_entry = _parse_module_root_alias_entry(
                entry, import_topology=topology, source_cwd=request_cwd
            )
            if alias_entry is not None:
                module_root_aliases.append(alias_entry)
            entry_path = (
                alias_entry[1] if alias_entry is not None else Path(entry).expanduser()
            )
            entry_path = request_cwd / entry_path
            if topology.probe(entry_path) is not None:
                add_root(entry_path, external=True)
            else:
                missing_env_roots.append(entry)
    for root in (project_root, cwd_root):
        selected = topology.probe(root)
        if selected is not None:
            internal_roots.add(selected.path)
        src_root = root / "src"
        if topology.probe(src_root) is not None:
            add_root(src_root, external=False)
        for vendor_root in _vendor_roots(root, import_topology=topology):
            add_root(vendor_root, external=False)
    if respect_pythonpath:
        pythonpath = request_env.get("PYTHONPATH", "")
        if pythonpath:
            for entry in pythonpath.split(os.pathsep):
                if not entry:
                    continue
                entry_path = request_cwd / Path(entry).expanduser()
                if topology.probe(entry_path) is not None:
                    add_root(entry_path, external=True)
    # --lib-path / [tool.molt] lib-paths: explicit third-party package roots
    for lp in lib_paths or []:
        lp_path = request_cwd / Path(lp).expanduser()
        if topology.probe(lp_path) is not None:
            add_root(lp_path, external=True)
    # Auto-detect active venv site-packages when no explicit lib paths given
    if not lib_paths and not hermetic_module_roots:
        for sp in _venv_site_packages(project_root / ".venv", import_topology=topology):
            add_root(sp, external=True)
    # Auto-detect .molt-venv site-packages (UV-managed venv)
    if not hermetic_module_roots:
        for sp in _molt_venv_site_packages(project_root, import_topology=topology):
            add_root(sp, external=True)
    roots = tuple(dict.fromkeys(module_roots))
    external = tuple(
        root
        for root in dict.fromkeys(external_roots)
        if root in roots and root not in internal_roots
    )
    return ModuleRootResolution(
        roots=roots,
        external_roots=external,
        program_roots=tuple(sorted(internal_roots)),
        missing_env_roots=tuple(missing_env_roots),
        module_root_aliases=tuple(dict.fromkeys(module_root_aliases)),
    )


def _is_ascii_identifier_part(part: str) -> bool:
    if not part:
        return False
    first = part[0]
    if not (first == "_" or "A" <= first <= "Z" or "a" <= first <= "z"):
        return False
    return all(
        ch == "_" or "A" <= ch <= "Z" or "a" <= ch <= "z" or "0" <= ch <= "9"
        for ch in part[1:]
    )


def _is_dotted_module_root_alias(prefix: str) -> bool:
    return all(_is_ascii_identifier_part(part) for part in prefix.split("."))


def _parse_module_root_alias_entry(
    entry: str,
    *,
    import_topology: PythonImportTopology | None = None,
    source_cwd: Path | None = None,
) -> tuple[str, Path] | None:
    prefix, sep, raw_path = entry.partition("=")
    if not sep:
        return None
    prefix = prefix.strip()
    raw_path = raw_path.strip()
    if not raw_path or not _is_dotted_module_root_alias(prefix):
        return None
    path = Path(raw_path).expanduser()
    if source_cwd is not None:
        path = source_cwd / path
    if import_topology is not None:
        selected = import_topology.probe(path)
        return None if selected is None else (prefix, selected.path)
    if not path.exists():
        return None
    return prefix, path.resolve()


def _module_root_aliases_from_env(
    *, import_topology: PythonImportTopology | None = None
) -> _ModuleRootAliases:
    raw_roots = os.environ.get("MOLT_MODULE_ROOTS", "")
    if not raw_roots:
        return ()
    aliases: list[tuple[str, Path]] = []
    for entry in raw_roots.split(os.pathsep):
        if not entry:
            continue
        parsed = _parse_module_root_alias_entry(entry, import_topology=import_topology)
        if parsed is not None:
            aliases.append(parsed)
    return tuple(dict.fromkeys(aliases))


def _module_root_alias_match(
    module_name: str,
    aliases: _ModuleRootAliases | None = None,
) -> tuple[str, Path, str] | None:
    best: tuple[str, Path, str] | None = None
    best_len = -1
    alias_entries = aliases if aliases is not None else _module_root_aliases_from_env()
    for prefix, root in alias_entries:
        if module_name == prefix:
            suffix = ""
        elif module_name.startswith(prefix + "."):
            suffix = module_name[len(prefix) + 1 :]
        else:
            continue
        if len(prefix) > best_len:
            best = (prefix, root, suffix)
            best_len = len(prefix)
    return best


def _resolve_module_alias_path(
    module_name: str,
    aliases: _ModuleRootAliases | None = None,
    *,
    import_topology: PythonImportTopology | None = None,
) -> Path | None:
    topology = import_topology or PythonImportTopology()
    match = _module_root_alias_match(
        module_name,
        aliases
        if aliases is not None
        else _module_root_aliases_from_env(import_topology=topology),
    )
    if match is None:
        return None
    _prefix, root, suffix = match
    if not suffix:
        package_init = root / "__init__.py"
        if topology.is_file(package_init):
            return package_init
        module_file = root.with_suffix(".py")
        if topology.is_file(module_file):
            return module_file
        return None
    parts = tuple(part for part in suffix.split(".") if part)
    return _resolve_module_path_parts(parts, [root], import_topology=topology)


def _module_name_from_alias_path(
    resolved: Path,
    aliases: _ModuleRootAliases | None = None,
) -> str | None:
    resolved_parts = resolved.parts
    best_name: str | None = None
    best_len = -1
    alias_entries = aliases if aliases is not None else _module_root_aliases_from_env()
    for prefix, root in alias_entries:
        root_resolved = root.resolve()
        rel_parts = _relative_parts_if_within(resolved_parts, root_resolved.parts)
        if rel_parts is None or len(root_resolved.parts) <= best_len:
            continue
        if rel_parts == ("__init__.py",):
            best_name = prefix
            best_len = len(root_resolved.parts)
            continue
        suffix = _module_name_from_relative_parts(
            rel_parts, fallback_parent=resolved.parent.name
        )
        best_name = prefix if suffix is None else f"{prefix}.{suffix}"
        best_len = len(root_resolved.parts)
    return best_name


def _module_name_from_path(
    path: Path,
    roots: list[Path],
    stdlib_root: Path,
    *,
    module_root_aliases: _ModuleRootAliases | None = None,
) -> str:
    resolved = path.resolve()
    resolved_roots = tuple(root.resolve() for root in roots)
    resolved_stdlib_root = stdlib_root.resolve()
    cpython_test_root: Path | None = None
    cpython_dir = os.environ.get("MOLT_REGRTEST_CPYTHON_DIR")
    if cpython_dir:
        cpython_test_root = (Path(cpython_dir) / "Lib" / "test").resolve()
    return _module_name_from_resolved_path(
        resolved,
        resolved_roots=resolved_roots,
        resolved_stdlib_root=resolved_stdlib_root,
        cpython_test_root=cpython_test_root,
        module_root_aliases=(
            _module_root_aliases_from_env()
            if module_root_aliases is None
            else module_root_aliases
        ),
    )


def _module_name_from_resolved_path(
    resolved: Path,
    *,
    resolved_roots: tuple[Path, ...],
    resolved_stdlib_root: Path,
    cpython_test_root: Path | None,
    module_root_aliases: _ModuleRootAliases | None = None,
) -> str:
    resolved_parts = resolved.parts
    rel_parts = _relative_parts_if_within(resolved_parts, resolved_stdlib_root.parts)
    if rel_parts is not None:
        module_name = _module_name_from_relative_parts(
            rel_parts, fallback_parent=resolved.parent.name
        )
        if module_name is not None:
            return module_name

    alias_name = _module_name_from_alias_path(resolved, module_root_aliases)
    if alias_name is not None:
        return alias_name

    best_rel_parts: tuple[str, ...] | None = None
    best_len = -1
    for root_resolved in resolved_roots:
        if cpython_test_root is not None and root_resolved == cpython_test_root:
            continue
        candidate_parts = _relative_parts_if_within(resolved_parts, root_resolved.parts)
        if candidate_parts is None:
            continue
        root_len = len(root_resolved.parts)
        if root_len > best_len:
            best_len = root_len
            best_rel_parts = candidate_parts
    if best_rel_parts is None:
        # Paths outside known module roots still compile deterministically.
        if resolved.name == "__init__.py":
            return resolved.parent.name or "__init__"
        return resolved.stem
    module_name = _module_name_from_relative_parts(
        best_rel_parts, fallback_parent=resolved.parent.name
    )
    if module_name is not None:
        return module_name
    return resolved.parent.name or resolved.stem


def _stdlib_root_path() -> Path:
    # Compiler and stdlib inputs always come from the same selected source.
    # Missing installation data must never borrow a guest/cwd stdlib tree.
    return (compiler_source_root() / "src/molt/stdlib").resolve(strict=False)


def _resolve_module_path(
    module_name: str,
    roots: list[Path],
    *,
    import_topology: PythonImportTopology | None = None,
    module_root_aliases: _ModuleRootAliases | None = None,
) -> Path | None:
    topology = import_topology or PythonImportTopology()
    alias_path = _resolve_module_alias_path(
        module_name, module_root_aliases, import_topology=topology
    )
    if alias_path is not None:
        return alias_path
    return _resolve_module_path_parts(
        tuple(module_name.split(".")), roots, import_topology=topology
    )


def _case_exact_file_under(
    root_text: str, rel_parts: tuple[str, ...], *, import_topology: PythonImportTopology
) -> bool:
    if not rel_parts:
        return False
    current = Path(root_text)
    last = len(rel_parts) - 1
    for index, part in enumerate(rel_parts):
        kind: ExactEntryKind = "file" if index == last else "directory"
        if not import_topology.contains_exact(current, part, kind):
            return False
        current /= part
    return import_topology.is_file(current)


def _case_exact_file(
    root: Path, path: Path, *, import_topology: PythonImportTopology | None = None
) -> bool:
    """Whether ``path`` is a file whose components below ``root`` match case.

    CPython's FileFinder matches case only inside the directory it searches,
    and uses the search root as given. ``root`` is such a root: its ancestors
    are never listed, so a change above it, such as a new entry in a shared
    temporary directory, cannot change or fail the lookup.
    """
    try:
        parts = path.relative_to(root).parts
    except ValueError:
        return False
    return _case_exact_file_under(
        os.fspath(root),
        parts,
        import_topology=import_topology or PythonImportTopology(),
    )


def _python_module_resolver(
    roots: tuple[Path, ...], import_topology: PythonImportTopology
) -> "LocalPythonModuleResolver":
    from molt.cli.python_import_resolution import LocalPythonModuleResolver

    # Import admission owns external source permission; this resolver selects
    # candidates. Tooling keeps its stricter source-root containment by default.
    return LocalPythonModuleResolver(
        roots,
        import_topology=import_topology,
        case_exact=True,
        restrict_sources=False,
    )


def _resolve_module_path_parts(
    parts: tuple[str, ...],
    roots: list[Path],
    *,
    import_topology: PythonImportTopology | None = None,
) -> Path | None:
    if not parts or not roots:
        return None
    topology = import_topology or PythonImportTopology()
    return _python_module_resolver(tuple(roots), topology).source_for_module(
        ".".join(parts)
    )


@dataclass(frozen=True)
class _ParsedModuleAst:
    """One parsed source generation; discovery and analysis keep it read-only."""

    tree: ast.Module

    @functools.cached_property
    def admission(self) -> _PythonAstDigestAdmission:
        return _PythonAstDigestAdmission(self.tree)


# Source text digest, target tag and native roots -> pruned AST digest. The key
# names the content, so entries stay valid across builds; FIFO bounds it.
_MODULE_AST_DIGESTS: dict[tuple[bytes, str, tuple[str, ...]], str] = {}
_MODULE_AST_DIGEST_LIMIT = 4096


@dataclass
class _ImportScanWork:
    loads: Counter[ImportScanAdmission] = field(default_factory=Counter)
    source_parses: int = 0
    elapsed_ns: Counter[ImportScanAdmission] = field(default_factory=Counter)


class _ImportScanDiagnosticRow(TypedDict):
    loads: dict[ImportScanAdmission, int]
    load_seconds: float
    load_seconds_by_admission: dict[ImportScanAdmission, float]
    source_parses: int
    observations: int
    syntax_scopes: int
    premise_reuse_observations: int


type _ImportGraphStage = Literal["replay", "discovery", "publication"]


class _ImportScanDiagnostics:
    """One build's import work, including attempts discarded during replay."""

    def __init__(self) -> None:
        self._modules: dict[str, _ImportScanWork] = {}
        self.graph_stage_sec: dict[str, float] = {}

    @contextmanager
    def graph_stage(self, stage: _ImportGraphStage) -> Generator[None]:
        began = perf_counter()
        published_before = self.graph_stage_sec.get("publication", 0.0)
        try:
            yield
        finally:
            elapsed = perf_counter() - began
            if stage == "replay":
                # An accepted edit may republish while replay still owns the
                # verified graph. Charge those seconds only to publication.
                elapsed -= (
                    self.graph_stage_sec.get("publication", 0.0) - published_before
                )
            self.graph_stage_sec[stage] = self.graph_stage_sec.get(stage, 0.0) + max(
                0.0, elapsed
            )

    def record(
        self,
        module: str,
        admission: ImportScanAdmission,
        *,
        source_parsed: bool,
        elapsed_ns: int,
    ) -> None:
        work = self._modules.get(module)
        if work is None:
            work = self._modules[module] = _ImportScanWork()
        work.loads[admission] += 1
        work.source_parses += int(source_parsed)
        work.elapsed_ns[admission] += elapsed_ns

    def payload(
        self, closure: ImportQueryClosure
    ) -> dict[str, _ImportScanDiagnosticRow]:
        observations: Counter[str] = Counter()
        reused_premises: Counter[str] = Counter()
        scopes: dict[str, set[tuple[object, ...]]] = {}
        for evidence in closure.observations:
            query = evidence.query
            module = query.module_name
            observations[module] += 1
            reused_premises[module] += (
                ImportScanAdmission.PREMISE_REUSE in evidence.admissions
            )
            scopes.setdefault(module, set()).add(
                (
                    query.source_path,
                    query.purpose,
                    query.mode,
                    query.source_owner,
                    query.source_arguments,
                    query.body_selection,
                )
            )
        rows: dict[str, _ImportScanDiagnosticRow] = {}
        for module in sorted(observations.keys() | self._modules.keys()):
            work = self._modules.get(module)
            rows[module] = {
                "loads": {} if work is None else dict(sorted(work.loads.items())),
                "load_seconds": 0.0
                if work is None
                else sum(work.elapsed_ns.values()) / 1_000_000_000,
                "load_seconds_by_admission": {}
                if work is None
                else {
                    admission: elapsed / 1_000_000_000
                    for admission, elapsed in sorted(work.elapsed_ns.items())
                },
                "source_parses": 0 if work is None else work.source_parses,
                "observations": observations[module],
                "syntax_scopes": len(scopes.get(module, ())),
                "premise_reuse_observations": reused_premises[module],
            }
        return rows


@dataclass
class _ModuleResolutionCache:
    entry_source: tuple[str, _module_source.PythonSourceSnapshot] | None = field(
        default=None, init=False
    )
    # One source-analysis operation; None denotes genuinely unknown runtime OS.
    target_sys_platform: str | None = None
    target_python: TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION
    import_topology: PythonImportTopology = field(default_factory=PythonImportTopology)
    import_scan_diagnostics: _ImportScanDiagnostics | None = None
    import_scan_queries: dict[ImportScanQuery, ImportScanEvidence] = field(
        default_factory=dict, init=False, repr=False
    )
    # Complete publication inputs and the union of named namespace writes
    # seen before narrowing scan premises to the source's lexical names.
    import_publications: dict[tuple[Path, str], SourceModulePublications] = field(
        default_factory=dict, init=False, repr=False
    )
    import_foreign_writes: dict[str, set[str]] = field(
        default_factory=dict, init=False, repr=False
    )
    coalesced_import_arguments: set[tuple[Path, str]] = field(
        default_factory=set, init=False, repr=False
    )
    _import_query_allowlists: dict[frozenset[str], frozenset[str]] = field(
        default_factory=dict, init=False, repr=False
    )
    _import_query_source_leases: dict[
        tuple[Path, str], _module_source._ModuleSourceLease
    ] = field(default_factory=dict, init=False, repr=False)
    # Module-local syntax facts from the Rust producer, one wave at a time.
    syntax_facts: SyntaxFactsTable = field(
        default_factory=default_syntax_facts_table, repr=False, compare=False
    )

    def module_universe(
        self,
        text: str | None,
        target_python: TargetPythonVersion,
        snapshot: _module_source.PythonSourceSnapshot | None = None,
    ) -> frozenset[str] | None:
        """The names a module's own code can spell (``SyntaxFactsTable.universe``)."""
        if snapshot is not None and text is not None:
            return self.syntax_facts.universe(
                text, target_python, snapshot.path, utf8_file=snapshot.utf8_file
            )
        return self.syntax_facts.universe(text, target_python)

    def source_publications(
        self,
        snapshot: _module_source.PythonSourceSnapshot,
        target_python: TargetPythonVersion,
    ) -> SourceModulePublications | None:
        names = self.syntax_facts.names(
            snapshot.text, target_python, snapshot.path, utf8_file=snapshot.utf8_file
        )
        return None if names is None else names.publications

    def observe_import_foreign_writes(
        self, module: str, premise: PythonNamespacePremise
    ) -> None:
        # An open writer set is never narrowed and needs no hidden-name guard.
        if premise.foreign_writes is not None:
            assert premise.foreign_universe is None
            self.import_foreign_writes.setdefault(module, set()).update(
                premise.foreign_writes
            )

    def import_query_source_lease(
        self, snapshot: _module_source.PythonSourceSnapshot
    ) -> _module_source._ModuleSourceLease:
        key = (snapshot.path, snapshot.sha256)
        lease = self._import_query_source_leases.get(key)
        if lease is None:
            lease = _module_source._ModuleSourceLease.path_backed(
                snapshot.path, snapshot=snapshot
            )
            self._import_query_source_leases[key] = lease
        return lease

    def import_query_allowlist(
        self, allowlist: set[str] | None
    ) -> frozenset[str] | None:
        if allowlist is None:
            return None
        frozen = frozenset(allowlist)
        return self._import_query_allowlists.setdefault(frozen, frozen)

    def observe_import_scan(
        self,
        query: ImportScanQuery,
        result: _CompleteImportScan,
        admission: ImportScanAdmission,
        source_record_digest: str | None = None,
    ) -> None:
        previous = self.import_scan_queries.get(query)
        admissions = frozenset((admission,))
        if previous is not None:
            if not self._same_import_result(
                previous, ImportScanObservation(query, result, admissions)
            ):
                raise ValueError(
                    f"equal import queries produced different results: {query.module_name!r}"
                )
            admissions |= previous.admissions
        self.import_scan_queries[query] = ImportScanObservation(
            query, result, admissions, source_record_digest
        )

    @staticmethod
    def _same_import_result(
        left: ImportScanEvidence, right: ImportScanEvidence
    ) -> bool:
        if isinstance(left, PersistedImportScanObservation):
            if isinstance(right, PersistedImportScanObservation):
                return left.result_digest == right.result_digest
        elif isinstance(right, PersistedImportScanObservation):
            left, right = right, left
        else:
            return left.result == right.result
        from molt.cli.import_graph_record import ImportResultDigests

        return left.result_digest == ImportResultDigests().digest(
            right.query, right.result, left.result_locations
        )

    def observe_persisted_import_scan(
        self,
        query: ImportScanQuery,
        result_digest: str,
        result_locations: PythonSourceLocations,
    ) -> None:
        current = PersistedImportScanObservation(query, result_digest, result_locations)
        previous = self.import_scan_queries.get(query)
        if previous is not None and not self._same_import_result(previous, current):
            raise ValueError("persisted import query changed its semantic result")
        if previous is None:
            self.import_scan_queries[query] = current

    def import_query_closure(
        self, previous: ImportQueryClosure | None = None
    ) -> ImportQueryClosure:
        if previous is not None:
            if previous.import_topology is not self.import_topology:
                raise ValueError("import query closure changed resolver custody")
            for observed in previous.observations:
                current = self.import_scan_queries.get(observed.query)
                if current is None or not self._same_import_result(current, observed):
                    raise ValueError("import query closure lost a prepared observation")
        return ImportQueryClosure(
            tuple(self.import_scan_queries.values()), self.import_topology
        )

    module_root_aliases: _ModuleRootAliases | None = None
    normal_none_intrinsics: int = 0
    python_resolvers: dict[tuple[Path, ...], "LocalPythonModuleResolver"] = field(
        default_factory=dict
    )
    canonical_provider_exclusions: dict[_ResolutionContext, tuple[str, ...]] = field(
        default_factory=dict
    )

    @functools.cached_property
    def installed_stdlib_source_summaries(
        self,
    ) -> InstalledStdlibSourceSummaries | None:
        from molt.cli.stdlib_source_summaries import InstalledStdlibSourceSummaries

        return InstalledStdlibSourceSummaries.selected()

    def installed_stdlib_initializer(self, key: str) -> bytes | None:
        summaries = self.installed_stdlib_source_summaries
        return None if summaries is None else summaries.initializer(key)

    def noncanonical_imports(
        self, roots: tuple[Path, ...], stdlib_root: Path, allowlist: frozenset[str]
    ) -> tuple[str, ...]:
        """Resolve canonical names through the operation's actual source topology."""
        context = (roots, stdlib_root, allowlist)
        if context not in self.canonical_provider_exclusions:
            compiler_sources = compiler_source_root() / "src"
            excluded = []
            for module in CANONICAL_IMPORT_IDENTITIES:
                resolved = self.resolve_module(module, roots, stdlib_root, allowlist)
                if resolved is None:
                    # Runtime-owned canonical modules need no Python body.
                    continue
                relative = Path(*module.split("."))
                providers = (
                    stdlib_root / relative.with_suffix(".py"),
                    stdlib_root / relative / "__init__.py",
                )
                if module == "molt" or module.startswith("molt."):
                    providers += (
                        compiler_sources / relative.with_suffix(".py"),
                        compiler_sources / relative / "__init__.py",
                    )
                if self.resolved_path(resolved) not in {
                    self.resolved_path(path) for path in providers
                }:
                    excluded.append(module)
            self.canonical_provider_exclusions[context] = tuple(sorted(excluded))
        return self.canonical_provider_exclusions[context]

    def __post_init__(self) -> None:
        from molt.python_interpreter import target_release_request

        self._source_release = target_release_request(self.target_python).selector
        if self.module_root_aliases is None:
            self.module_root_aliases = _module_root_aliases_from_env(
                import_topology=self.import_topology
            )
        else:
            for _prefix, path in self.module_root_aliases:
                self.import_topology.probe(path)

    def _python_resolver(self, roots: list[Path]) -> "LocalPythonModuleResolver":
        key = tuple(roots)
        if key not in self.python_resolvers:
            self.python_resolvers[key] = _python_module_resolver(
                key, self.import_topology
            )
        return self.python_resolvers[key]

    roots_cache: dict[tuple[str, _ResolutionContext], list[Path]] = field(
        default_factory=dict
    )
    resolve_cache: dict[
        tuple[str, _ModuleRootAliases, _ResolutionContext], Path | None
    ] = field(default_factory=dict)
    resolved_path_cache: dict[Path, Path] = field(default_factory=dict)
    resolved_roots_cache: dict[tuple[Path, ...], tuple[Path, ...]] = field(
        default_factory=dict
    )
    source_cache: dict[Path, _module_source.PythonSourceSnapshot] = field(
        default_factory=dict
    )
    ast_cache: dict[tuple[Path, str, str], _ParsedModuleAst] = field(
        default_factory=dict
    )
    ast_error_cache: dict[tuple[Path, str, str, str], SyntaxError] = field(
        default_factory=dict
    )
    module_name_cache: dict[
        tuple[Path, tuple[Path, ...], Path, Path | None, _ModuleRootAliases], str
    ] = field(default_factory=dict)
    module_name_context_key: (
        tuple[tuple[Path, ...], Path, Path | None, _ModuleRootAliases] | None
    ) = None
    module_name_context_cache: dict[Path, str] = field(default_factory=dict)
    stdlib_path_cache: dict[tuple[Path, Path], bool] = field(default_factory=dict)
    # Exact premises serve their projection directly. A revised premise may
    # reuse it when the scan's reads still hold (HF-938 M1).
    graph_import_scan_cache: dict[
        _ImportScanCacheKey, dict[PythonNamespacePremise | None, _ImportScanCacheEntry]
    ] = field(default_factory=dict)
    path_stat_cache: dict[Path, os.stat_result] = field(default_factory=dict)
    path_stat_error_cache: dict[Path, OSError] = field(default_factory=dict)
    cpython_test_root_cache: Path | None = None
    cpython_test_root_cache_populated: bool = False
    source_parse_count: int = 0
    source_prune_count: int = 0
    native_support_view_cache: dict[
        tuple[Path, str], tuple[str, ModuleBodySelection, _ParsedModuleAst]
    ] = field(default_factory=dict)

    def roots_for_module(
        self,
        module_name: str,
        roots: Sequence[Path],
        stdlib_root: Path,
        stdlib_allowlist: AbstractSet[str],
    ) -> list[Path]:
        key = (module_name, (tuple(roots), stdlib_root, frozenset(stdlib_allowlist)))
        candidate_roots = self.roots_cache.get(key)
        if candidate_roots is None:
            candidate_roots = _roots_for_module(
                module_name,
                roots if isinstance(roots, list) else list(roots),
                stdlib_root,
                stdlib_allowlist,
                self.target_python,
            )
            self.roots_cache[key] = candidate_roots
        return candidate_roots

    upstream_sources: dict[Path, str] = field(default_factory=dict, init=False)
    _managed_lib: Path | None = field(default=None, init=False)

    def runtime_imports(self, path: Path) -> tuple[str, ...]:
        member = self.upstream_sources.get(path)
        if member is None:
            return ()
        return CPYTHON_RUNTIME_IMPORTS.get((self._source_release, member), ())

    def upstream_children(self, package: str) -> frozenset[str]:
        release = self._source_release
        return frozenset(
            module.rpartition(".")[2]
            for module in CPYTHON_SOURCE_MODULES[release]
            if module.rpartition(".")[0] == package
        )

    def _stdlib_source(self, module: str, root: Path) -> Path | None:
        from molt.uv_environment import managed_stdlib_root

        release = self._source_release
        if (
            module.partition(".")[0]
            in ABSENT_STDLIB_ROOTS_BY_TARGET[self.target_python.short]
        ):
            return None
        if module not in CPYTHON_SOURCE_MODULES[release]:
            return self._python_resolver([root]).source_for_module(module)
        if self._managed_lib is None:
            self._managed_lib = managed_stdlib_root(compiler_source_root(), release)
        path = self._managed_lib.joinpath(*module.split(".")).with_suffix(".py")
        if path not in self.upstream_sources:
            digest = self.syntax_facts.admit_stdlib_member(
                self.target_python.minor,
                StdlibMember(
                    module=module, release=release, lib=str(self._managed_lib)
                ),
            )
            if self.resolved_path(path) != path:
                raise ValueError(
                    f"{module}: CPython {release} source changed path: {path}"
                )
            snapshot = _module_source.PythonSourceSnapshot.capture(path)
            if snapshot.sha256 != digest:
                raise _module_source.PythonSourceChangedError(
                    f"{module}: CPython {release} source changed after admission: {path}"
                )
            self.source_cache[path] = snapshot
            self.upstream_sources[path] = module
        return path

    def resolve_module(
        self,
        module_name: str,
        roots: Sequence[Path],
        stdlib_root: Path,
        stdlib_allowlist: AbstractSet[str],
    ) -> Path | None:
        cache_name = module_name
        if module_name.startswith("molt.stdlib."):
            cache_name = f"stdlib:{module_name}"
        module_root_aliases = self.module_root_aliases
        assert module_root_aliases is not None
        cache_key = (
            cache_name,
            module_root_aliases,
            (tuple(roots), stdlib_root, frozenset(stdlib_allowlist)),
        )
        if cache_key not in self.resolve_cache:
            match = _module_root_alias_match(module_name, module_root_aliases)
            if match is not None and match[2]:
                alias_path = self._python_resolver([match[1]]).source_for_module(
                    match[2]
                )
            else:
                alias_path = _resolve_module_alias_path(
                    module_name,
                    module_root_aliases,
                    import_topology=self.import_topology,
                )
            if alias_path is not None:
                self.resolve_cache[cache_key] = alias_path
            elif cache_name.startswith("stdlib:"):
                stdlib_candidate = module_name[len("molt.stdlib.") :]
                self.resolve_cache[cache_key] = self._stdlib_source(
                    stdlib_candidate, stdlib_root
                )
            else:
                candidate_roots = self.roots_for_module(
                    module_name, roots, stdlib_root, stdlib_allowlist
                )
                if candidate_roots == [stdlib_root]:
                    source = self._stdlib_source(module_name, stdlib_root)
                elif candidate_roots:
                    resolver = self._python_resolver(candidate_roots)
                    source = resolver.source_for_module(module_name)
                    # An ordinary package owns its child search path. A miss
                    # in a user package must never borrow the SDK's child.
                    if (
                        source is None
                        and stdlib_root in candidate_roots
                        and module_name
                        in CPYTHON_SOURCE_MODULES.get(self._source_release, ())
                    ):
                        parent = module_name.rpartition(".")[0]
                        if not parent or stdlib_root.joinpath(
                            *parent.split(".")
                        ) in resolver.package_locations(parent):
                            source = self._stdlib_source(module_name, stdlib_root)
                else:
                    source = None
                self.resolve_cache[cache_key] = source
        return self.resolve_cache[cache_key]

    def package_locations(
        self,
        module_name: str,
        roots: list[Path],
        stdlib_root: Path,
        stdlib_allowlist: set[str],
    ) -> tuple[Path, ...]:
        aliases = self.module_root_aliases
        assert aliases is not None
        match = _module_root_alias_match(module_name, aliases)
        if match is not None:
            _prefix, root, suffix = match
            if not suffix:
                if self.import_topology.is_file(root / "__init__.py"):
                    return (root,)
                if self.import_topology.is_file(root.with_suffix(".py")):
                    return ()
                alias_locations = (root,) if self.import_topology.is_dir(root) else ()
            else:
                resolver = self._python_resolver([root])
                alias_locations = resolver.package_locations(suffix)
                if resolver.source_for_module(suffix) is not None:
                    return alias_locations
            # A source-less alias may fall through to an ordinary source, as
            # source lookup does. Retain namespace portions only if no source
            # won the normal lookup below.
            if (
                self.resolve_module(module_name, roots, stdlib_root, stdlib_allowlist)
                is None
            ):
                if alias_locations:
                    return alias_locations
        if module_name.startswith("molt.stdlib."):
            if (
                module_name.removeprefix("molt.stdlib.").partition(".")[0]
                in ABSENT_STDLIB_ROOTS_BY_TARGET[self.target_python.short]
            ):
                return ()
            return self._python_resolver([stdlib_root]).package_locations(
                module_name[len("molt.stdlib.") :]
            )
        candidates = self.roots_for_module(
            module_name, roots, stdlib_root, stdlib_allowlist
        )
        return (
            self._python_resolver(candidates).package_locations(module_name)
            if candidates
            else ()
        )

    def has_namespace_dir(
        self,
        module_name: str,
        roots: list[Path],
        stdlib_root: Path,
        stdlib_allowlist: set[str],
    ) -> bool:
        return self.resolve_module(
            module_name, roots, stdlib_root, stdlib_allowlist
        ) is None and bool(
            self.package_locations(module_name, roots, stdlib_root, stdlib_allowlist)
        )

    def resolved_path(self, path: Path) -> Path:
        resolved = self.resolved_path_cache.get(path)
        if resolved is None:
            selected = self.import_topology.probe(path)
            if selected is not None:
                resolved = selected.path
            elif (
                path.is_absolute() and "." not in path.parts and ".." not in path.parts
            ):
                resolved = path
            else:
                resolved = path.resolve()
            self.resolved_path_cache[path] = resolved
        return resolved

    def resolved_roots(self, roots: list[Path]) -> tuple[Path, ...]:
        roots_key = tuple(roots)
        resolved = self.resolved_roots_cache.get(roots_key)
        if resolved is None:
            resolved = tuple(self.resolved_path(root) for root in roots)
            self.resolved_roots_cache[roots_key] = resolved
        return resolved

    def module_name_from_path(
        self, path: Path, roots: list[Path], stdlib_root: Path
    ) -> str:
        resolved = self.resolved_path(path)
        if resolved in self.upstream_sources:
            return self.upstream_sources[resolved]
        resolved_roots = self.resolved_roots(roots)
        resolved_stdlib_root = self.resolved_path(stdlib_root)
        cpython_test_root = self.cpython_test_root()
        module_root_aliases = self.module_root_aliases
        assert module_root_aliases is not None
        context_key = (
            resolved_roots,
            resolved_stdlib_root,
            cpython_test_root,
            module_root_aliases,
        )
        if self.module_name_context_key == context_key:
            cached = self.module_name_context_cache.get(resolved)
            if cached is not None:
                return cached
        else:
            self.module_name_context_key = context_key
            self.module_name_context_cache.clear()
        cache_key = (
            resolved,
            resolved_roots,
            resolved_stdlib_root,
            cpython_test_root,
            module_root_aliases,
        )
        cached = self.module_name_cache.get(cache_key)
        if cached is not None:
            self.module_name_context_cache[resolved] = cached
            return cached
        module_name = _module_name_from_resolved_path(
            resolved,
            resolved_roots=resolved_roots,
            resolved_stdlib_root=resolved_stdlib_root,
            cpython_test_root=cpython_test_root,
            module_root_aliases=module_root_aliases,
        )
        self.module_name_cache[cache_key] = module_name
        self.module_name_context_cache[resolved] = module_name
        return module_name

    def cpython_test_root(self) -> Path | None:
        if not self.cpython_test_root_cache_populated:
            cpython_dir = os.environ.get("MOLT_REGRTEST_CPYTHON_DIR")
            if cpython_dir:
                self.cpython_test_root_cache = self.resolved_path(
                    Path(cpython_dir) / "Lib" / "test"
                )
            self.cpython_test_root_cache_populated = True
        return self.cpython_test_root_cache

    def is_stdlib_path(self, path: Path, stdlib_root: Path) -> bool:
        resolved_path = self.resolved_path(path)
        resolved_stdlib_root = self.resolved_path(stdlib_root)
        cache_key = (resolved_path, resolved_stdlib_root)
        if resolved_path in self.upstream_sources:
            return True
        cached = self.stdlib_path_cache.get(cache_key)
        if cached is None:
            cached = _is_stdlib_resolved_path(resolved_path, resolved_stdlib_root)
            self.stdlib_path_cache[cache_key] = cached
        return cached

    def read_module_source(self, path: Path, *, retain: bool = True) -> str:
        cache_key = self.resolved_path(path)
        if not retain and cache_key not in self.upstream_sources:
            return _module_source._read_module_source(path)
        snapshot = self.source_cache.get(cache_key)
        if snapshot is None:
            snapshot = self.source_cache[cache_key] = (
                _module_source.PythonSourceSnapshot.capture(path)
            )
        elif snapshot.path.resolve() != cache_key:
            raise _module_source.PythonSourceChangedError(
                f"cached source lost path custody: {path}"
            )
        return snapshot.text_for_filename(str(path))

    def path_stat(self, path: Path) -> os.stat_result:
        cache_key = self.resolved_path(path)
        cached = self.path_stat_cache.get(cache_key)
        if cached is not None:
            return cached
        cached_error = self.path_stat_error_cache.get(cache_key)
        if cached_error is not None:
            raise cached_error
        try:
            stat_result = path.stat()
        except OSError as exc:
            self.path_stat_error_cache[cache_key] = exc
            raise
        self.path_stat_cache[cache_key] = stat_result
        return stat_result

    def parse_module_ast(
        self,
        path: Path,
        source: str,
        *,
        filename: str,
        target_python: TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION,
        retain: bool = True,
    ) -> _ParsedModuleAst:
        cache_key = (self.resolved_path(path), target_python.tag, source)
        tree = self.ast_cache.get(cache_key)
        if tree is not None:
            return tree
        # Analysis may borrow discovery's read-only tree without retaining a
        # newly parsed miss. A successful AST has no diagnostic filename;
        # physical discovery and logical analysis names share the same source
        # generation and target. Mutating lowering owns its separate tree.
        if not retain:
            self.source_parse_count += 1
            return _ParsedModuleAst(
                _parse_source_for_target(
                    source,
                    filename=filename,
                    target_python=target_python,
                )
            )
        error_key = (cache_key[0], filename, target_python.tag, source)
        cached_error = self.ast_error_cache.get(error_key)
        if cached_error is not None:
            raise cached_error
        try:
            self.source_parse_count += 1
            tree = _ParsedModuleAst(
                _parse_source_for_target(
                    source,
                    filename=filename,
                    target_python=target_python,
                )
            )
        except SyntaxError as exc:
            self.ast_error_cache[error_key] = exc
            raise
        self.ast_cache[cache_key] = tree
        return tree

    def hold_entry_source(
        self,
        module: str,
        snapshot: _module_source.PythonSourceSnapshot,
        tree: ast.Module,
    ) -> None:
        self.entry_source = module, snapshot
        self.ast_cache[
            self.resolved_path(snapshot.path), self.target_python.tag, snapshot.text
        ] = _ParsedModuleAst(tree)

    def module_ast_digest(
        self,
        path: Path,
        *,
        native_roots: tuple[str, ...],
        target_python: TargetPythonVersion,
        snapshot: _module_source.PythonSourceSnapshot | None = None,
    ) -> str:
        """The AST digest of an admitted source, pruned to ``native_roots``.

        The digest is a function of the source text, the target and the roots,
        so it is memoized by those values: finalization asks once per round
        for every runtime-import owner, and a resident process asks again on
        every build.
        """
        if snapshot is not None and snapshot.path != path:
            raise ValueError(f"AST digest snapshot lost path custody: {path}")
        source = (
            self.read_module_source(path, retain=False)
            if snapshot is None
            else snapshot.text_for_filename(str(path))
        )
        key = (
            hashlib.sha256(source.encode("utf-8", "surrogatepass")).digest(),
            target_python.tag,
            native_roots,
        )
        digest = _MODULE_AST_DIGESTS.get(key)
        if digest is not None:
            return digest
        parsed = self.parse_module_ast(
            path,
            source,
            filename=str(path),
            retain=bool(native_roots),
            target_python=target_python,
        )
        if native_roots:
            parsed, _pruned = self.native_support_view(
                path,
                parsed.tree,
                ModuleBodySelection.from_requested_roots(native_roots),
                ast_digest_admission=parsed.admission,
                target_python=target_python,
            )
        digest = canonical_module_digest(parsed.tree)
        if len(_MODULE_AST_DIGESTS) >= _MODULE_AST_DIGEST_LIMIT:
            _MODULE_AST_DIGESTS.pop(next(iter(_MODULE_AST_DIGESTS)))
        _MODULE_AST_DIGESTS[key] = digest
        return digest

    def native_support_view(
        self,
        path: Path,
        tree: ast.Module,
        selection: ModuleBodySelection,
        *,
        ast_digest_admission: _PythonAstDigestAdmission,
        target_python: TargetPythonVersion,
    ) -> tuple[_ParsedModuleAst, bool]:
        from molt.compiler_analysis.native_support_slice import (
            prune_native_support_module,
        )

        admission = _PythonAstDigestAdmission.for_tree(tree, ast_digest_admission)
        key = (self.resolved_path(path), target_python.tag)
        cached = self.native_support_view_cache.get(key)
        if cached is not None and cached[:2] == (admission.digest, selection):
            return cached[2], False
        self.source_prune_count += 1
        tree, _reachable, missing = prune_native_support_module(tree, selection)
        if missing:
            raise ValueError(
                f"native support roots lack source custody in {path}: {list(missing)}"
            )
        selected = _ParsedModuleAst(tree)
        # One current view per source/target, never a retained AST per root prefix.
        self.native_support_view_cache[key] = (admission.digest, selection, selected)
        return selected, True

    def collect_graph_imports(
        self,
        path: Path,
        tree: ast.AST,
        *,
        collector: Callable[..., _ImportDiscoveryProjection],
        module_name: str | None = None,
        is_package: bool = False,
        import_scan_mode: ImportScanMode = "full",
        source_owner: PythonSourceKey | None = None,
        source_arguments: SourceStringArguments = (),
        target_python: TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION,
        runtime_import_custody: _RuntimeImportScanCustody | None = None,
        ast_digest_admission: _PythonAstDigestAdmission | None = None,
        namespace_premise: PythonNamespacePremise | None = None,
        purpose: SourceImportPurpose = SourceImportPurpose.EXECUTION,
    ) -> _ImportDiscoveryProjection:
        """Cache source graph facts, never strict import acceptance or live edges."""
        ast_digest_admission = _PythonAstDigestAdmission.for_tree(
            tree, ast_digest_admission
        )
        runtime_catalog_owner = False
        if runtime_import_custody is not None:
            source_path = path.resolve()
            if runtime_import_custody.owns(module_name, source_path):
                if source_owner is not None:
                    raise ValueError(
                        "runtime import custody requires full-depth owner scans"
                    )
                runtime_import_custody.validate_scan_mode(
                    module_name, source_path, import_scan_mode
                )
                runtime_import_custody.admits_scan(
                    module_name, source_path, ast_digest_admission.digest
                )
                runtime_catalog_owner = True
        # An owner's scan defers to the catalog, so every custody generation of
        # one owner source shares it; completion applies each live catalog.
        cache_key = (
            self.resolved_path(path),
            module_name,
            is_package,
            import_scan_mode,
            source_owner,
            source_arguments,
            target_python.tag,
            self.target_sys_platform,
            ast_digest_admission.digest,
            runtime_catalog_owner,
            purpose,
        )
        entries = self.graph_import_scan_cache.setdefault(cache_key, {})
        cached = entries.get(namespace_premise)
        if cached is None:
            # The discovery cutoff may have kept a scan under a refined
            # premise. Use its read-set authority before re-running it here.
            cached = next(
                (
                    entry
                    for entry in entries.values()
                    if entry[1].holds_under(namespace_premise)
                ),
                None,
            )
            if cached is None:
                owner_kwargs = (
                    {"runtime_catalog_owner": True} if runtime_catalog_owner else {}
                )
                with collect_scan_premise_reads(namespace_premise) as freeze:
                    result = collector(
                        tree,
                        module_name,
                        is_package,
                        import_scan_mode=import_scan_mode,
                        source_owner=source_owner,
                        source_arguments=source_arguments,
                        target_python=target_python,
                        target_sys_platform=self.target_sys_platform,
                        ast_digest_admission=ast_digest_admission,
                        namespace_premise=namespace_premise,
                        purpose=purpose,
                        **owner_kwargs,
                    )
                cached = (result, freeze())
            entries[namespace_premise] = cached
        # A served result still read these premise answers.
        replay_scan_premise_reads(cached[1])
        return cached[0]


def _has_namespace_dir(
    module_name: str,
    roots: list[Path],
    *,
    import_topology: PythonImportTopology | None = None,
) -> bool:
    if not roots:
        return False
    resolver = _python_module_resolver(
        tuple(roots), import_topology or PythonImportTopology()
    )
    return resolver.source_for_module(module_name) is None and bool(
        resolver.package_locations(module_name)
    )


def _is_stdlib_resolved_path(resolved: Path, resolved_stdlib_root: Path) -> bool:
    return (
        _relative_parts_if_within(resolved.parts, resolved_stdlib_root.parts)
        is not None
    )


def _relative_parts_if_within(
    candidate_parts: tuple[str, ...], root_parts: tuple[str, ...]
) -> tuple[str, ...] | None:
    if len(candidate_parts) < len(root_parts):
        return None
    if candidate_parts[: len(root_parts)] != root_parts:
        return None
    return candidate_parts[len(root_parts) :]


def _module_name_from_relative_parts(
    rel_parts: tuple[str, ...], *, fallback_parent: str
) -> str | None:
    if not rel_parts:
        return None
    if rel_parts[-1] == "__init__.py":
        package_parts = rel_parts[:-1]
        if package_parts:
            return ".".join(package_parts)
        return fallback_parent or None
    last = rel_parts[-1]
    if last.endswith(".py"):
        rel_parts = (*rel_parts[:-1], last[:-3])
    filtered = tuple(part for part in rel_parts if part)
    if not filtered:
        return fallback_parent or None
    return ".".join(filtered)


def _is_stdlib_module(name: str, stdlib_allowlist: AbstractSet[str]) -> bool:
    if name.startswith("molt."):
        return False
    if name in stdlib_allowlist:
        return True
    top = name.split(".", 1)[0]
    return top in stdlib_allowlist


def _roots_for_module(
    module_name: str,
    roots: list[Path],
    stdlib_root: Path,
    stdlib_allowlist: AbstractSet[str],
    target_python: TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION,
) -> list[Path]:
    # A release difference removes only the SDK candidate. User sources and
    # explicitly mapped roots still resolve under normal Python precedence.
    if (
        module_name.partition(".")[0]
        in ABSENT_STDLIB_ROOTS_BY_TARGET[target_python.short]
    ):
        return [root for root in roots if root != stdlib_root]
    if _is_stdlib_module(module_name, stdlib_allowlist):
        if module_name == "test.tokenizedata" or module_name.startswith(
            "test.tokenizedata."
        ):
            return [stdlib_root] + [root for root in roots if root != stdlib_root]
        if module_name == "test" or module_name.startswith("test."):
            if os.environ.get("MOLT_REGRTEST_CPYTHON_DIR"):
                return roots
            return [stdlib_root]
        return [stdlib_root]
    if module_name.partition(".")[0] in CPYTHON_C_MODULES[target_python.short]:
        # Paths in the SDK can stand in for target C providers. Look for an
        # admitted SDK member first and keep ordinary lookup after a miss.
        return [stdlib_root, *(root for root in roots if root != stdlib_root)]
    if _is_runtime_owned_module(module_name, stdlib_root):
        # The selected compiler ships these with its stdlib; a program that
        # does not provide them imports them from it (HF-970: `molt run` of a
        # program outside a project built with only the program's directory
        # as a root, so `molt.gpu` compiled out and failed at run time).
        toolchain_sources = stdlib_root.parent.parent
        return [
            *(root for root in roots if root != toolchain_sources),
            toolchain_sources,
        ]
    return roots


# Submodules a non-package stdlib module publishes from another module's body.
# A registry alias row serves each (``backend_ir`` registry construction), so
# the publisher writes no import state (HF-841, bedrock §13 D8): CPython 3.15's
# math publishes ``_math_integer`` as ``math.integer``.
STDLIB_SUBMODULE_ALIASES: dict[str, str] = {"math.integer": "_math_integer"}


def _runtime_owned_module_roots(stdlib_root: Path | None = None) -> tuple[Path, ...]:
    stdlib_root = (stdlib_root or _stdlib_root_path()).resolve()
    package_root = stdlib_root.parent
    return (
        stdlib_root,
        package_root / "gpu",
        package_root / "lib",
    )


def _is_runtime_owned_module(module_name: str, stdlib_root: Path) -> bool:
    """``molt`` itself, or a module of a package the toolchain ships."""
    if module_name == "molt":
        return True
    sources = stdlib_root.resolve().parent.parent
    for root in _runtime_owned_module_roots(stdlib_root):
        package = ".".join(root.relative_to(sources).parts)
        if module_name == package or module_name.startswith(package + "."):
            return True
    return False


def _is_runtime_owned_module_path(module_path: Path) -> bool:
    return any(
        _is_path_within(module_path, root) for root in _runtime_owned_module_roots()
    )


def _toolchain_package_root() -> ToolchainPackageRoot:
    """The selected compiler's ``molt`` package directory, resolved once."""
    return ToolchainPackageRoot(_stdlib_root_path().resolve().parent)
