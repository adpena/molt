"""Read the root Cargo membership authority without launching Cargo.

These are declared workspace members, not a substitute for Cargo's dependency
resolver. Isolated workspaces and unrelated manifests are never discovered by a
recursive fallback. Malformed or missing input is an error, not an empty suite.
"""

from __future__ import annotations

import os
import tomllib
from dataclasses import dataclass
from pathlib import Path, PureWindowsPath
from collections.abc import Callable, Mapping
from typing import Any, Literal


def _read_manifest(path: Path) -> dict[str, Any]:
    try:
        with path.open("rb") as stream:
            return tomllib.load(stream)
    except (OSError, UnicodeError, tomllib.TOMLDecodeError) as exc:
        raise ValueError(f"Cargo manifest {path}: {exc}") from exc


def crate_build_inputs(
    crate_root: Path, data: Mapping[str, object], project_root: Path
) -> tuple[Path, ...]:
    """Read crate-relative build inputs from ``[package.metadata.molt]``.

    Build-read checks verify the declaration against Cargo's observations.
    """
    package = data.get("package", {})
    metadata = package.get("metadata", {}) if isinstance(package, dict) else {}
    molt = metadata.get("molt", {}) if isinstance(metadata, dict) else {}
    declared = molt.get("build-inputs", []) if isinstance(molt, dict) else []
    if not isinstance(declared, list) or not all(
        isinstance(item, str) and item for item in declared
    ):
        raise ValueError(
            f"{crate_root / 'Cargo.toml'}: package.metadata.molt.build-inputs "
            "must be a list of paths"
        )
    inputs: list[Path] = []
    for item in declared:
        path = Path(os.path.normpath(crate_root / item))
        if not Path(os.path.realpath(path)).is_relative_to(project_root):
            raise ValueError(
                f"{crate_root / 'Cargo.toml'}: build input escapes the source root: {item}"
            )
        if not path.exists():
            raise ValueError(
                f"{crate_root / 'Cargo.toml'}: declared build input does not exist: {item}"
            )
        inputs.append(path)
    return tuple(inputs)


def _patterns(value: object, *, field: str, manifest: Path) -> tuple[str, ...]:
    if not isinstance(value, list):
        raise ValueError(f"{manifest}: {field} must be a list of nonempty paths")
    patterns: list[str] = []
    for item in value:
        if not isinstance(item, str) or not item or item != item.strip():
            raise ValueError(f"{manifest}: {field} must be a list of nonempty paths")
        if (
            Path(item).is_absolute()
            or PureWindowsPath(item).anchor
            or ".." in Path(item).parts
            or "\\" in item
        ):
            raise ValueError(
                f"{manifest}: {field} path must be root-relative: {item!r}"
            )
        patterns.append(item)
    return tuple(patterns)


def workspace_edition(project_root: Path) -> str:
    """The Rust edition the workspace declares (``[workspace.package]``).

    Tools that format or check Rust read it here, so the next edition needs
    one manifest change.
    """
    manifest = project_root / "Cargo.toml"
    package = _read_manifest(manifest).get("workspace", {}).get("package", {})
    edition = package.get("edition") if isinstance(package, dict) else None
    if not isinstance(edition, str) or not edition:
        raise ValueError(f"{manifest}: workspace.package.edition must be declared")
    return edition


def workspace_member_manifests(project_root: Path) -> tuple[Path, ...]:
    """Return unique declared member manifests in deterministic manifest order."""
    root = project_root.resolve()
    manifest = root / "Cargo.toml"
    data = _read_manifest(manifest)
    workspace = data.get("workspace")
    if not isinstance(workspace, dict):
        raise ValueError(f"{manifest}: missing [workspace] authority")
    # Cargo's rule: a root package is always a member, so its `members` may be
    # absent; a virtual manifest without members would be an empty suite.
    rooted = "package" in data
    members = _patterns(
        workspace.get("members", [] if rooted else None),
        field="workspace.members",
        manifest=manifest,
    )
    excludes = _patterns(
        workspace.get("exclude", []), field="workspace.exclude", manifest=manifest
    )
    result: dict[Path, None] = {manifest: None} if rooted else {}
    for pattern in members:
        candidates = (
            sorted(root.glob(pattern))
            if any(char in pattern for char in "*?[")
            else [root / pattern]
        )
        if not candidates:
            raise ValueError(
                f"{manifest}: workspace member pattern has no matches: {pattern!r}"
            )
        for candidate in candidates:
            relative = candidate.relative_to(root)
            if any(relative.match(exclude) for exclude in excludes):
                continue
            member = (candidate / "Cargo.toml").resolve()
            if not member.is_relative_to(root):
                raise ValueError(
                    f"{manifest}: workspace member escapes root: {candidate}"
                )
            if not member.is_file():
                raise ValueError(
                    f"{manifest}: workspace member manifest is missing: {member}"
                )
            result[member] = None
    return tuple(result)


def workspace_member_packages(project_root: Path) -> dict[str, Path]:
    """Map each member's package name to its manifest, in manifest order."""
    names: dict[str, Path] = {}
    for manifest in workspace_member_manifests(project_root):
        package = _read_manifest(manifest).get("package")
        name = package.get("name") if isinstance(package, dict) else None
        if not isinstance(name, str) or not name.strip():
            raise ValueError(f"{manifest}: missing package.name")
        if name in names:
            raise ValueError(
                f"{manifest}: duplicate package.name {name!r}; also in {names[name]}"
            )
        names[name] = manifest
    return names


CargoProfileRoot = Literal["dev", "release"]


def cargo_profile_root(project_root: Path, profile: str) -> CargoProfileRoot:
    """The built-in profile ``profile`` inherits from, through the root
    manifest's ``inherits`` chain (``test`` is dev's, ``bench`` release's).

    The root decides debug assertions and overflow checks unless a profile
    sets them itself; a profile that does is refused, so two profiles with
    one root always share those semantics.
    """
    profiles = _read_manifest(project_root / "Cargo.toml").get("profile", {})
    seen: set[str] = set()
    current = profile
    while True:
        if current in seen:
            raise ValueError(f"Cargo profile inheritance cycle at {current!r}")
        seen.add(current)
        table = profiles.get(current, {})
        if not isinstance(table, dict):
            raise ValueError(f"Cargo profile {current!r} is not a table")
        if current not in {"dev", "release"} and (
            "debug-assertions" in table or "overflow-checks" in table
        ):
            raise ValueError(
                f"Cargo profile {current!r} overrides debug-assertions or "
                "overflow-checks; its semantics are not its root's"
            )
        parent = table.get("inherits")
        if parent is None:
            if current in {"dev", "test"}:
                return "dev"
            if current in {"release", "bench"}:
                return "release"
            raise ValueError(f"Cargo profile {current!r} names no inherits")
        if not isinstance(parent, str):
            raise ValueError(f"Cargo profile {current!r} inherits must be a string")
        current = parent


def workspace_package_names(project_root: Path) -> tuple[str, ...]:
    """Return package identities, never directory aliases or partial results."""
    return tuple(workspace_member_packages(project_root))


@dataclass(frozen=True)
class LocalCargoDependency:
    source_manifest: Path
    dependency_manifest: Path
    dependency_name: str
    kind: Literal["normal", "build", "dev"]
    target: str | None


@dataclass(frozen=True)
class LocalCargoManifestFacts:
    input_manifests: tuple[Path, ...]
    dependencies: tuple[LocalCargoDependency, ...]

    def build_inputs(
        self, root: Path, read: Callable[[str], bytes]
    ) -> dict[Path, tuple[Path, ...]]:
        """Declared build inputs by manifest, including overlapping owners."""
        inputs = {}
        for manifest in self.input_manifests:
            data = tomllib.loads(read(manifest.relative_to(root).as_posix()).decode())
            paths = crate_build_inputs(manifest.parent, data, root)
            if paths:
                inputs[manifest] = paths
        return inputs


def workspace_build_input_paths(read: Callable[[str], bytes]) -> tuple[str, ...]:
    """Literal paths for the proof plan's changed-crate rules."""
    root = Path(__file__).resolve().parents[2]
    inputs = workspace_manifest_facts(root).build_inputs(root, read)
    return tuple(
        sorted(
            {p.relative_to(root).as_posix() for paths in inputs.values() for p in paths}
        )
    )


def _table(value: object, field: str, manifest: Path) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise ValueError(f"{manifest}: {field} must be a table")
    result: dict[str, Any] = {}
    for key, item in value.items():
        if not isinstance(key, str):
            raise ValueError(f"{manifest}: {field} keys must be strings")
        result[key] = item
    return result


def require_cargo_workspace_root(manifest: Path) -> None:
    """An independently executed Cargo project must stop ancestor discovery.

    A parent's exclude list does not make this manifest a workspace boundary;
    Cargo may keep looking into an enclosing checkout. Callers supply known
    project roots, not ordinary member or vendored dependency manifests.
    """
    data = _read_manifest(manifest)
    if "workspace" not in data:
        raise ValueError(
            f"{manifest}: independent Cargo project requires an explicit [workspace]"
        )
    _table(data["workspace"], "workspace", manifest)


def _local_manifest(value: object, base: Path, field: str) -> Path:
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"{base}: {field} must be a nonempty path")
    return (base.parent / value / "Cargo.toml").resolve()


def cargo_workspace_manifest(
    manifest: Path,
    load: Callable[[Path], dict[str, Any]] = _read_manifest,
    *,
    data: dict[str, Any] | None = None,
) -> Path | None:
    """Return the manifest of the workspace ``manifest`` belongs to.

    This is Cargo's rule: a manifest with ``[workspace]`` is its own root,
    ``package.workspace`` names the root, and otherwise the nearest ancestor
    manifest with ``[workspace]`` is. None means a standalone package. Cargo
    builds a workspace into ``<root>/target`` by default.
    """
    data = load(manifest) if data is None else data
    if "workspace" in data:
        _table(data["workspace"], "workspace", manifest)
        return manifest
    package = _table(data.get("package", {}), "package", manifest)
    if "workspace" in package:
        owner = _local_manifest(package["workspace"], manifest, "package.workspace")
        _table(load(owner).get("workspace"), "workspace", owner)
        return owner
    for directory in manifest.parent.parents:
        owner = directory / "Cargo.toml"
        if not owner.is_file():
            continue
        owner_data = load(owner)
        if "workspace" in owner_data:
            _table(owner_data["workspace"], "workspace", owner)
            return owner
    return None


def workspace_manifest_facts(project_root: Path) -> LocalCargoManifestFacts:
    """Collect conservative local inputs and declared edges, not resolved facts.

    Start with root and declared members, then follow explicit local dependency
    paths, including optional, dev, build, and every target's dependencies. Root
    patch/replace paths also participate. Exclusion from workspace membership
    does not exclude a dependency from lock custody. External local paths are
    valid inputs too; unrelated directories and isolated workspaces are never
    scanned. Patches/replacements add lock inputs, not package dependency edges;
    package inheritance also adds inputs without inventing dependency edges.
    Cargo still validates versions, features, and actual resolution.
    """
    root_manifest = project_root.resolve() / "Cargo.toml"
    documents: dict[Path, dict[str, Any]] = {}
    pending: list[Path] = []
    edges: dict[LocalCargoDependency, None] = {}

    def include(manifest: Path) -> dict[str, Any]:
        manifest = manifest.resolve()
        if manifest not in documents:
            documents[manifest] = _read_manifest(manifest)
            pending.append(manifest)
        return documents[manifest]

    def inheritance_workspace(manifest: Path, data: dict[str, Any]) -> Path:
        owner = cargo_workspace_manifest(manifest, include, data=data)
        if owner is None:
            raise ValueError(
                f"{manifest}: inherited dependency has no workspace authority"
            )
        return owner

    def dependencies(
        specs: object,
        manifest: Path,
        field: str,
        *,
        kind: Literal["normal", "build", "dev"] | None = None,
        target: str | None = None,
    ) -> None:
        for name, spec in _table(specs, field, manifest).items():
            if isinstance(spec, str):
                continue
            spec = _table(spec, f"{field}.{name}", manifest)
            base = manifest
            if "workspace" in spec:
                if spec["workspace"] is not True:
                    raise ValueError(
                        f"{manifest}: {field}.{name}.workspace must be true"
                    )
                base = inheritance_workspace(manifest, documents[manifest])
                shared = _table(
                    documents[base]["workspace"].get("dependencies", {}),
                    "workspace.dependencies",
                    base,
                )
                if name not in shared:
                    raise ValueError(f"{base}: missing workspace.dependencies.{name}")
                spec = shared[name]
                if isinstance(spec, str):
                    continue
                spec = _table(spec, f"workspace.dependencies.{name}", base)
                if "workspace" in spec:
                    raise ValueError(
                        f"{base}: workspace dependency cannot inherit itself: {name}"
                    )
            if "path" in spec:
                dependency = _local_manifest(spec["path"], base, f"{field}.{name}.path")
                include(dependency)
                if kind is not None:
                    edges[
                        LocalCargoDependency(manifest, dependency, name, kind, target)
                    ] = None

    include(root_manifest)
    for manifest in workspace_member_manifests(project_root):
        include(manifest)
    dependency_tables: dict[str, Literal["normal", "build", "dev"]] = {
        "dependencies": "normal",
        "build-dependencies": "build",
        "dev-dependencies": "dev",
        "build_dependencies": "build",
        "dev_dependencies": "dev",
    }
    index = 0
    while index < len(pending):
        manifest = pending[index]
        index += 1
        data = documents[manifest]
        package = _table(data.get("package", {}), "package", manifest)
        if "workspace" in package or any(
            isinstance(value, dict) and value.get("workspace") is True
            for value in package.values()
        ):
            # An external dependency may inherit its version (a lockfile input)
            # even when none of its dependencies use workspace inheritance.
            inheritance_workspace(manifest, data)
        for field, kind in dependency_tables.items():
            if field in data:
                dependencies(data[field], manifest, field, kind=kind)
        for target, target_data in _table(
            data.get("target", {}), "target", manifest
        ).items():
            target_data = _table(target_data, f"target.{target}", manifest)
            for field, kind in dependency_tables.items():
                if field in target_data:
                    dependencies(
                        target_data[field],
                        manifest,
                        f"target.{target}.{field}",
                        kind=kind,
                        target=target,
                    )
        # Cargo honors patches/replacements only at the workspace being resolved.
        if manifest == root_manifest:
            for source, specs in _table(
                data.get("patch", {}), "patch", manifest
            ).items():
                dependencies(specs, manifest, f"patch.{source}")
            if "replace" in data:
                dependencies(data["replace"], manifest, "replace")
    return LocalCargoManifestFacts(tuple(pending), tuple(edges))
