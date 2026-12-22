from __future__ import annotations


import ast
from collections.abc import Mapping
import functools
import os
from dataclasses import dataclass, field
from pathlib import Path
from typing import Literal, TYPE_CHECKING

if TYPE_CHECKING:
    from molt.cli.python_import_resolution import LocalPythonModuleResolver

from molt.cli import module_source as _module_source
from molt.cli.python_import_topology import ExactEntryKind, PythonImportTopology
from molt.source_root import compiler_source_root
from molt.compiler_analysis.python_source_keys import (
    _PythonAstDigestAdmission,
)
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
from molt.cli.syntax_facts import SyntaxFactsTable, default_syntax_facts_table
from molt.logical_source_paths import ToolchainPackageRoot

_ModuleRootAliases = tuple[tuple[str, Path], ...]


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


type _ImportGraphStage = Literal["replay", "discovery", "publication"]


@dataclass
class _ModuleResolutionCache:
    # One source-analysis operation; None denotes genuinely unknown runtime OS.
    target_sys_platform: str | None = None
    target_python: TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION
    import_topology: PythonImportTopology = field(default_factory=PythonImportTopology)
    # Module-local syntax facts from the Rust producer, one wave at a time.
    syntax_facts: SyntaxFactsTable = field(
        default_factory=default_syntax_facts_table, repr=False, compare=False
    )

    module_root_aliases: _ModuleRootAliases | None = None
    normal_none_intrinsics: int = 0

    def __post_init__(self) -> None:
        if self.module_root_aliases is None:
            self.module_root_aliases = _module_root_aliases_from_env(
                import_topology=self.import_topology
            )
        else:
            for _prefix, path in self.module_root_aliases:
                self.import_topology.probe(path)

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
    cpython_test_root_cache: Path | None = None
    cpython_test_root_cache_populated: bool = False
    source_parse_count: int = 0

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

    def read_module_source(self, path: Path, *, retain: bool = True) -> str:
        cache_key = self.resolved_path(path)
        if not retain:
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


# Submodules a non-package stdlib module publishes from another module's body.
# A registry alias row serves each (``backend_ir`` registry construction), so
# the publisher writes no import state (HF-841, bedrock §13 D8): CPython 3.15's
# math publishes ``_math_integer`` as ``math.integer``.
STDLIB_SUBMODULE_ALIASES: dict[str, str] = {"math.integer": "_math_integer"}


def _runtime_owned_module_roots(stdlib_root: Path | None = None) -> tuple[Path, ...]:
    stdlib_root = (stdlib_root or _stdlib_root_path()).resolve()
    package_root = stdlib_root.parent
    sources = package_root.parent
    # Guest support shipped in the same distribution. The source directory
    # also contains host startup code and the compiler's private modules.
    return (
        stdlib_root,
        package_root / "_version.py",
        package_root / "gpu",
        sources / "moltlib",
        sources / "molt_buffer",
        sources / "molt_cbor",
        sources / "molt_json",
        sources / "molt_msgpack",
    )


def _toolchain_package_root() -> ToolchainPackageRoot:
    """The selected compiler's ``molt`` package directory, resolved once."""
    return ToolchainPackageRoot(_stdlib_root_path().resolve().parent)
