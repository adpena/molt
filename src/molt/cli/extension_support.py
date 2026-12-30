from __future__ import annotations

from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any, NamedTuple

from molt.backend_protocol_generated import InitializationImports
from molt.cli.extension_manifest import (
    ExtensionSupportFile,
    _manifest_support_file_payloads,
)
from molt.cli.module_source import PythonSourceSnapshot
from molt.cli.syntax_facts import default_syntax_facts_table
from molt.stdlib_intrinsic_policy import require_inventory_modules
from molt.python_module_names import module_prefixes
from molt.target_python import TargetPythonVersion


def _dotted_parts(name: str) -> tuple[str, ...] | None:
    parts = tuple(name.split("."))
    if any(not part.isidentifier() for part in parts):
        return None
    return parts


def _support_source_path_for_module(
    *,
    source_root: Path,
    module_name: str,
) -> Path | None:
    parts = _dotted_parts(module_name)
    if parts is None:
        return None
    module_path = source_root.joinpath(*parts).with_suffix(".py")
    init_path = source_root.joinpath(*parts, "__init__.py")
    for candidate in (init_path, module_path):
        if candidate.is_file():
            return candidate
    return None


def _support_module_name_for_path(
    *,
    source_root: Path,
    source_path: Path,
) -> str | None:
    try:
        rel_path = source_path.relative_to(source_root)
    except ValueError:
        return None
    if rel_path.suffix != ".py":
        return None
    parts = list(rel_path.parts)
    if not parts:
        return None
    if parts[-1] == "__init__.py":
        module_parts = parts[:-1]
    else:
        module_parts = [*parts[:-1], rel_path.stem]
    if not module_parts or any(not part.isidentifier() for part in module_parts):
        return None
    return ".".join(module_parts)


class PackageSupport(NamedTuple):
    # A parent initializer contributes bytes and edges to the seal. Only
    # an explicit request can also make it a runtime dispatch root.
    files: tuple[ExtensionSupportFile, ...]
    imports: frozenset[str]


class PackageSupportSources:
    """One target and import policy per manifest production or catalog read."""

    def __init__(
        self, target_python: TargetPythonVersion, *, statements_only: bool
    ) -> None:
        self.target_python = target_python
        self.statements_only = statements_only
        self.snapshots: dict[Path, PythonSourceSnapshot] = {}
        self._edges: dict[tuple[str, Path], InitializationImports] = {}
        self._facts = default_syntax_facts_table()

    def snapshot(self, path: Path) -> PythonSourceSnapshot:
        resolved = path.resolve()
        if resolved not in self.snapshots:
            self.snapshots[resolved] = PythonSourceSnapshot.capture(resolved)
        return self.snapshots[resolved]

    def closure(
        self,
        *,
        source_root: Path,
        package: str,
        roots: set[str],
        errors: list[str],
    ) -> PackageSupport:
        root = source_root.resolve()
        support: dict[str, ExtensionSupportFile] = {}
        seen: set[str] = set()
        requested = set(roots)
        # A star can arrive after its package, including in a later call
        # sharing these snapshots. Demand belongs to this closure alone.
        stars: set[str] = set()
        exports: dict[str, tuple[str, ...] | None] = {}
        pending = roots
        while pending:
            wave: list[tuple[str, Path, str, None]] = []
            following: set[str] = set()
            admitted: dict[str, InitializationImports] = {}
            # A leaf can be native or absent. Its parents can still run,
            # change the seal and introduce their own support dependencies.
            names = {
                prefix
                for leaf in pending
                if leaf == package or leaf.startswith(f"{package}.")
                for prefix in module_prefixes(leaf)
                if len(prefix) >= len(package)
            } - seen
            seen.update(names)
            for name in sorted(names):
                path = _support_source_path_for_module(
                    source_root=root, module_name=name
                )
                if path is None:
                    continue
                if self.statements_only:
                    path = path.resolve()
                    discovered = _support_module_name_for_path(
                        source_root=root, source_path=path
                    )
                    if discovered is None or discovered in support:
                        continue
                    name = discovered
                try:
                    source = self.snapshot(path)
                    support[name] = ExtensionSupportFile(
                        path.relative_to(root).as_posix(), source.sha256, path
                    )
                    if (name, path) in self._edges:
                        admitted[name] = self._edges[name, path]
                    else:
                        wave.append((name, path, source.text, None))
                except (OSError, SyntaxError) as exc:
                    if self.statements_only and isinstance(exc, SyntaxError):
                        continue
                    errors.append(
                        f"{package}: cannot read runtime import source {path}: {exc}"
                    )
            inventories = (
                self._facts.initialization_imports(self.target_python, tuple(wave))
                if wave
                else ()
            )
            for (name, path, _, _), inventory in zip(wave, inventories, strict=True):
                if inventory is None:
                    if not self.statements_only:
                        errors.append(
                            f"{package}: cannot read runtime import source {path}: "
                            f"invalid Python syntax for {self.target_python.tag}"
                        )
                    continue
                admitted[name] = self._edges[name, path] = inventory
            for name, inventory in admitted.items():
                exports[name] = inventory.star_children
                stars.update(
                    star.owner
                    for star in inventory.stars
                    if star.statement or not self.statements_only
                )
                if self.statements_only:
                    following.update(
                        require_inventory_modules(
                            inventory.statements, consumer="extension support graph"
                        )
                    )
                else:
                    following.update(inventory.immediate)
                    following.update(inventory.deferred)
            for owner in sorted(stars.intersection(exports)):
                stars.remove(owner)
                if (children := exports[owner]) is None:
                    errors.append(f"{package}: unresolved star exports for {owner!r}")
                else:
                    following.update(children)
            requested.update(following)
            pending = following - seen
        return PackageSupport(
            tuple(support.values()), frozenset(support.keys() & requested)
        )


def _module_attr_provider_modules(
    *,
    extension_module: str,
    callable_exports: Sequence[Mapping[str, Any]],
) -> set[str]:
    modules: set[str] = set()
    for export in callable_exports:
        if export.get("binding") != "module_attr":
            continue
        provider = export.get("provider_module")
        if not isinstance(provider, str) or not provider.strip():
            provider = extension_module
        provider = provider.strip()
        if provider != extension_module:
            modules.add(provider)
    return modules


def module_attr_support_files(
    raw_support_files: Sequence[Any],
    *,
    field_name: str,
    source_root: Path,
    package: str,
    extension_module: str,
    callable_exports: Sequence[Mapping[str, Any]],
    target_python: TargetPythonVersion,
    errors: list[str],
) -> tuple[ExtensionSupportFile, ...]:
    """Combine explicit support files with source-derived module-attr providers.

    Module-attr callable exports are backed by upstream Python provider modules.
    Those providers and their package-internal import-time dependencies must be
    checksummed in the manifest so external-native staging can compile/support
    them without package-specific file lists.
    """
    sources = PackageSupportSources(target_python, statements_only=True)
    explicit = _manifest_support_file_payloads(
        list(raw_support_files),
        field_name=field_name,
        root=source_root,
        snapshots=sources.snapshots,
        errors=errors,
    )
    derived = sources.closure(
        source_root=source_root,
        package=package,
        roots=_module_attr_provider_modules(
            extension_module=extension_module, callable_exports=callable_exports
        ),
        errors=errors,
    )
    support_by_rel = {entry.rel_path: entry for entry in explicit}
    for entry in derived.files:
        support_by_rel.setdefault(entry.rel_path, entry)
    return tuple(support_by_rel[rel_path] for rel_path in sorted(support_by_rel))
