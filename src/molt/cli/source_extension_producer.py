from __future__ import annotations

from molt import python_environment_contract as _contract
from molt.compilation_target import admit_target

from molt.process_environment import ProcessEnvironment, ProcessEnvironmentBuilder

import contextlib
import hashlib
import io
import json
import os
import platform
import subprocess
import sys
import sysconfig
import tempfile
import tomllib
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, replace
from pathlib import Path, PurePath, PurePosixPath
from typing import Any, Literal

from packaging.requirements import Requirement
from molt.source_root import compiler_source_root
from molt.cli.source_build_inventory import SourceBuildInventory
from molt.source_build_requirements import ResolvedBuildRequirement
from molt.cli.source_extension_python_provider import (
    SourceExtensionPythonProvider,
    source_extension_python_provider,
)
from molt.python_file_node_custody import VerifiedTreeFile
from molt.toolchain_identity import stable_executable_probe

from molt.cli import extension_commands
from molt.cli import source_extension_cython as _source_extension_cython
from molt.cli.atomic_io import (
    _atomic_copy_file,
    _atomic_write_bytes,
    _atomic_write_json,
    _atomic_write_text,
)
from molt.cli.extension_manifest import (
    _default_molt_c_api_version,
    _manifest_dotted_name_tuple,
    _validate_extension_manifest,
)
from molt.file_hashing import _sha256_file
from molt.cli.extension_wheel import _rewrite_staged_extension_wheel
from molt.cli.source_extension_input_custody import (
    project_source_extension_manifest_inputs,
    source_extension_input_custody_path,
    source_extension_manifest_input_rows,
    stage_source_extension_manifest_inputs,
    validate_source_extension_manifest_input_custody,
)
from molt.cli.source_extension_invocation import SourceExtensionSetInvocation
from molt.cli.output import emit_json as _emit_json
from molt.cli.output import fail as _fail
from molt.cli.output import json_payload as _json_payload
from molt.cli.source_extensions import (
    _MESON_EXTENSION_TARGET_TYPES,
    _load_ninja_build_all_inputs,
    _load_meson_intro_targets_source_extension_plan,
    _meson_static_library_projection,
    _meson_target_filename_names,
    _meson_target_output_paths,
    canonicalize_source_extension_manifest_required_capsules,
    canonicalize_source_extension_manifest_runtime_python_imports,
    source_extension_manifest_path,
    validate_source_extension_artifact_object_closure,
)
from molt.source_build_environment_schema import (
    LockedSourceBuildEnvironment,
    active_source_build_requirements,
    canonical_source_marker_environment,
)
from molt.source_build_environment import source_build_environment
from molt.file_locks import (
    _acquire_file_lock,
    _release_file_lock,
    lock_wait_timeout_message,
)
from molt.cli.source_extension_reproducibility import (
    _canonical_extension_manifest_for_wheel,
    _canonicalize_location_string,
    _canonicalize_locations,
    _canonicalize_meson_metadata,
    _require_location_neutral,
    require_source_extension_machine_file_location_neutral,
)
from molt.cli.source_extension_compiler_inputs import (
    source_extension_compiler_environment,
    compiler_sysroot_arg_value,
)
from molt.cli.source_extension_manifest_codec import (
    _compact_source_extension_manifest,
    _validate_compact_source_extension_manifest,
)
from molt.cli.source_extension_object_closure import (
    SourceExtensionObjectClosureError,
    finalize_source_extension_object_closure,
    validate_source_extension_object_closure,
    validate_source_extension_object_closure_sources,
)
from molt.cli.source_extension_link_requirements import (
    materialize_source_extension_link_requirements,
    parse_source_extension_link_requirements,
)
from molt.cli.source_extension_target import (
    SourceExtensionTargetPlan,
    resolve_source_extension_target_plan,
    source_extension_artifact_kind,
)
from molt.cli.source_extension_set_identity import (
    SOURCE_EXTENSION_SET_SCHEMA_VERSION,
    _source_extension_reproduction_comparison,
)
from molt.cli.source_extension_set_registry import (
    SourceExtensionRegistry,
    SourceExtensionSet,
    SourceExtensionVariant,
    load_source_extension_registry,
    source_extension_set,
    source_extension_set_expected_identity,
    source_extension_set_root,
    verify_source_extension_abi_headers,
    verify_source_extension_checkout,
    validate_source_extension_meson_setup_args,
)
from molt.cli.source_extension_set_validation_target import (
    _source_extension_tool_role_contract,
)
from molt.cli.source_extension_set_validation import (
    validate_source_extension_set_candidate_seal,
    validate_source_extension_set_seal_contents,
    require_source_extension_set_receipt_identity,
    rebind_source_extension_set_receipt,
)
from molt.cli.source_extension_candidate_attestation import (
    finalize_source_extension_candidate_attestation,
    resolve_source_extension_candidate_custody_path,
    resolve_source_extension_candidate_output,
)
from molt.cli.source_extension_candidate_transaction import (
    SourceExtensionCandidateTransactionCustody,
    begin_source_extension_candidate_transaction,
    fail_source_extension_candidate_transaction,
    recover_and_prune_source_extension_candidate_transactions,
    source_extension_candidate_transaction_custody,
)
from molt.file_publication import RetirementError
from molt.exact_json import write_exact
from molt.cli.source_extension_publication import (
    SOURCE_EXTENSION_DESTINATION_LOCK_TIMEOUT_S,
    SourceExtensionPublicationCustody,
    complete_source_extension_publication_transaction,
    _source_extension_publication_custody,
    publish_source_extension_candidate,
    recover_and_prune_source_extension_transactions,
)
from molt.cli.source_extension_toolchain import (
    MOLT_PKGCONF_REQUIREMENT,
    _materialize_source_extension_target_metadata,
    _meson_array,
)
from molt.cli.source_package_seal import (
    SourcePackageInput,
    SourcePackageSealError,
    SourcePackageSealVerificationError,
    commit_source_package_seal,
    prepare_source_package_seal_commit,
    stage_source_package_seal,
    validate_source_package_relative_path,
    verify_source_package_seal,
)
from molt.target_python import TargetPythonVersion, _parse_target_python_version
from molt import process_guard


_GENERATED_INPUT_SUFFIXES = {
    ".c",
    ".cc",
    ".cpp",
    ".cxx",
    ".h",
    ".hh",
    ".hpp",
    ".hxx",
    ".inc",
    ".pxd",
    ".py",
    ".pyi",
}


class SourceExtensionProducerError(ValueError):
    pass


@dataclass(frozen=True)
class _ProducedExtension:
    module: str
    target: str
    capabilities: tuple[str, ...]
    output_root: Path
    manifest_path: Path
    artifact_path: Path
    artifact_manifest_path: Path
    wheel_path: Path
    artifact_sha256: str
    wheel_sha256: str
    object_closure_sha256: str


@dataclass(frozen=True)
class _SourceBuildEnvironment:
    python_executable: str
    requirements: tuple[str, ...]
    marker_environment: Mapping[str, str]
    active_requirements: tuple[str, ...]
    resolved: tuple[ResolvedBuildRequirement, ...]
    custody: Mapping[str, object]
    inventory: SourceBuildInventory

    def manifest_payload(self) -> dict[str, Any]:
        return {
            "python": {
                "implementation": self.marker_environment["implementation_name"],
                "version": self.marker_environment["python_full_version"],
                "executable": Path(self.python_executable).name,
            },
            "requirements": list(self.requirements),
            "marker_environment": dict(self.marker_environment),
            "active_requirements": list(self.active_requirements),
            "resolved": [item.manifest_payload() for item in self.resolved],
            "custody": dict(self.custody),
        }


@dataclass(frozen=True)
class _SourceBuildConfigTool:
    name: str
    image: VerifiedTreeFile
    distribution: str
    version: str

    @property
    def path(self) -> Path:
        return self.image.path

    def manifest_payload(self) -> dict[str, str]:
        with stable_executable_probe(
            self.path, label=self.name, identity=self.image.content
        ):
            return {
                "name": self.name,
                "path": self.path.name,
                "distribution": self.distribution,
                "version": self.version,
                "sha256": self.image.content.sha256,
            }


@dataclass(frozen=True)
class _SourceMesonDriver:
    command: tuple[str, ...]
    manifest: Mapping[str, str]

    def manifest_payload(self) -> dict[str, str]:
        return dict(self.manifest)


@dataclass(frozen=True)
class _SourceNinjaDriver:
    image: VerifiedTreeFile
    manifest: Mapping[str, str]

    @property
    def command(self) -> tuple[str, ...]:
        with stable_executable_probe(
            self.image.path, label="Ninja", identity=self.image.content
        ):
            return (str(self.image.path),)

    def manifest_payload(self) -> dict[str, str]:
        with stable_executable_probe(
            self.image.path, label="Ninja", identity=self.image.content
        ):
            return dict(self.manifest)


@dataclass(frozen=True)
class _SourceSubmoduleIdentity:
    path: str
    commit: str

    def manifest_payload(self) -> dict[str, str]:
        return {"path": self.path, "commit": self.commit}


def _run_process(
    argv: Sequence[str], *, cwd: Path, env: Mapping[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    return process_guard.run_completed_command(
        list(argv),
        cwd=cwd,
        env=source_extension_compiler_environment(os.environ if env is None else env),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )


def _verify_recursive_submodules(
    source_root: Path,
) -> tuple[_SourceSubmoduleIdentity, ...]:
    result = _run_process(
        (
            "git",
            "--no-optional-locks",
            "-c",
            "core.longpaths=true",
            "-C",
            str(source_root),
            "submodule",
            "status",
            "--recursive",
        ),
        cwd=source_root,
    )
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise SourceExtensionProducerError(
            f"failed to verify recursive submodules for {source_root}: "
            f"{detail or f'returncode={result.returncode}'}"
        )
    raw_rows = tuple(line for line in result.stdout.splitlines() if line.strip())
    invalid = [row.strip() for row in raw_rows if row[0] in {"-", "+", "U"}]
    if invalid:
        raise SourceExtensionProducerError(
            "source checkout has missing, unpinned, or conflicted recursive "
            "submodules: " + "; ".join(invalid)
        )
    identities = _run_process(
        (
            "git",
            "--no-optional-locks",
            "-c",
            "core.longpaths=true",
            "-C",
            str(source_root),
            "submodule",
            "foreach",
            "--recursive",
            "--quiet",
            'printf "%s\\t%s\\n" "$displaypath" "$(git --no-optional-locks rev-parse HEAD)"',
        ),
        cwd=source_root,
    )
    if identities.returncode != 0:
        detail = (identities.stderr or identities.stdout).strip()
        raise SourceExtensionProducerError(
            "failed to attest recursive submodule identities: "
            f"{detail or f'returncode={identities.returncode}'}"
        )
    parsed: list[_SourceSubmoduleIdentity] = []
    seen_paths: set[str] = set()
    for row in identities.stdout.splitlines():
        fields = row.split("\t")
        if len(fields) != 2:
            raise SourceExtensionProducerError(
                f"cannot parse recursive submodule identity row: {row!r}"
            )
        try:
            path = validate_source_package_relative_path(
                fields[0], field="recursive submodule path"
            )
        except SourcePackageSealVerificationError as exc:
            raise SourceExtensionProducerError(str(exc)) from exc
        commit = fields[1]
        if (
            path in seen_paths
            or len(commit) != 40
            or any(character not in "0123456789abcdef" for character in commit)
        ):
            raise SourceExtensionProducerError(
                f"invalid or duplicate recursive submodule identity: {row!r}"
            )
        seen_paths.add(path)
        parsed.append(_SourceSubmoduleIdentity(path=path, commit=commit))
    dirty: list[str] = []
    for identity in parsed:
        submodule_path = source_root / identity.path
        tracked = _run_process(
            (
                "git",
                "--no-optional-locks",
                "-c",
                "core.longpaths=true",
                "-C",
                str(submodule_path),
                "status",
                "--porcelain=v1",
                "--untracked-files=no",
            ),
            cwd=source_root,
        )
        if tracked.returncode == 0 and tracked.stdout.strip():
            dirty.append(identity.path)
        elif tracked.returncode != 0:
            detail = (tracked.stderr or tracked.stdout).strip()
            raise SourceExtensionProducerError(
                f"failed to verify pinned submodule worktree {submodule_path}: "
                f"{detail or f'returncode={tracked.returncode}'}"
            )
    if dirty:
        raise SourceExtensionProducerError(
            "source checkout has modified or incomplete pinned submodule "
            "worktrees: " + ", ".join(dirty)
        )
    return tuple(sorted(parsed, key=lambda identity: identity.path))


def _provision_recursive_submodules(source_root: Path) -> None:
    result = _run_process(
        (
            "git",
            "-c",
            "core.longpaths=true",
            "-C",
            str(source_root),
            "submodule",
            "update",
            "--init",
            "--recursive",
        ),
        cwd=source_root,
    )
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise SourceExtensionProducerError(
            f"failed to provision pinned recursive submodules for {source_root}: "
            f"{detail or f'returncode={result.returncode}'}"
        )


def prepare_source_extension_prerequisites(
    extension_set: SourceExtensionSet,
    source_root: Path,
    *,
    repo_root: Path,
    planned_environment: LockedSourceBuildEnvironment,
    registry: SourceExtensionRegistry | None = None,
) -> LockedSourceBuildEnvironment:
    """Own setup mutations before a prepared producer takes immutable custody."""
    verify_source_extension_checkout(extension_set, source_root, registry=registry)
    _provision_recursive_submodules(source_root)
    _verify_recursive_submodules(source_root)
    realized = source_build_environment(
        repo_root, extension_set.build_dependency_group, provision=True
    )
    for field in ("root", "python_executable", "manifest_path"):
        expected = Path(os.path.abspath(getattr(planned_environment, field)))
        actual = Path(os.path.abspath(getattr(realized, field)))
        if actual != expected:
            raise SourceExtensionProducerError(
                "source-extension setup changed its content-addressed environment "
                f"{field}: expected {expected}, got {actual}"
            )
    if not realized.python_executable.is_file():
        raise SourceExtensionProducerError(
            "provisioned source-build interpreter is unavailable: "
            f"{realized.python_executable}"
        )
    return realized


def _git_head(source_root: Path) -> str:
    result = _run_process(
        ("git", "--no-optional-locks", "-C", str(source_root), "rev-parse", "HEAD"),
        cwd=source_root,
    )
    head = result.stdout.strip()
    if result.returncode != 0 or not head:
        raise SourceExtensionProducerError(
            f"cannot resolve source checkout HEAD for {source_root}"
        )
    return head


def _require_fresh_build_root(build_root: Path) -> None:
    if build_root.exists():
        if not build_root.is_dir():
            raise SourceExtensionProducerError(
                f"Meson build root is not a directory: {build_root}"
            )
        if any(build_root.iterdir()):
            raise SourceExtensionProducerError(
                "Meson build root must be absent or empty so producer metadata "
                f"cannot mix with a prior configuration: {build_root}"
            )
    else:
        ancestor = next(path for path in build_root.parents if path.exists())
        if not ancestor.is_dir():
            raise SourceExtensionProducerError(
                f"Meson build root parent is not a directory: {ancestor}"
            )


def resolve_source_extension_destination(
    extension_set: SourceExtensionSet,
    *,
    variant: SourceExtensionVariant,
    source_root: Path,
    build_root: Path,
    candidate_output: str | None = None,
    registry: SourceExtensionRegistry | None = None,
) -> Path:
    """Validate output topology without setup, locks or filesystem mutation.

    Publication/transaction state is checked later under exclusive custody;
    immutable input/output separation and fresh build storage precede setup.
    """
    source_root = source_root.resolve()
    build_root = build_root.resolve()
    if source_root.is_relative_to(build_root) or build_root.is_relative_to(source_root):
        raise SourceExtensionProducerError(
            "Meson build root must be disjoint from the source checkout"
        )
    _require_fresh_build_root(build_root)
    destination = (
        resolve_source_extension_candidate_custody_path(candidate_output)
        if candidate_output is not None
        else source_extension_set_root(
            extension_set, variant=variant, registry=registry
        )
    ).resolve()
    if any(
        destination.is_relative_to(root) or root.is_relative_to(destination)
        for root in (source_root, build_root)
    ):
        raise SourceExtensionProducerError(
            "extension-set destination must be disjoint from the source checkout "
            "and build root"
        )
    return destination


def _source_build_requirements(
    source_root: Path,
) -> tuple[
    tuple[str, ...],
    Mapping[str, str],
    tuple[tuple[str, Requirement], ...],
]:
    pyproject_path = source_root / "pyproject.toml"
    try:
        payload = tomllib.loads(pyproject_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, tomllib.TOMLDecodeError) as exc:
        raise SourceExtensionProducerError(
            f"failed to read source build requirements from {pyproject_path}: {exc}"
        ) from exc
    build_system = payload.get("build-system")
    if not isinstance(build_system, Mapping):
        raise SourceExtensionProducerError(
            f"source pyproject has no [build-system] table: {pyproject_path}"
        )
    raw_requirements = build_system.get("requires")
    if (
        not isinstance(raw_requirements, list)
        or not raw_requirements
        or not all(isinstance(item, str) and item.strip() for item in raw_requirements)
    ):
        raise SourceExtensionProducerError(
            f"source [build-system].requires must be a non-empty string array: "
            f"{pyproject_path}"
        )
    originals = tuple(item.strip() for item in raw_requirements)
    marker_environment = canonical_source_marker_environment()
    try:
        active = active_source_build_requirements(originals, marker_environment)
    except _contract.SourceBuildEnvironmentError as exc:
        raise SourceExtensionProducerError(str(exc)) from exc
    if not active:
        raise SourceExtensionProducerError(
            "source [build-system].requires has no requirements active for the "
            "current interpreter"
        )
    return originals, marker_environment, active


def _ensure_source_build_environment(
    source_root: Path, *, custody: Mapping[str, object]
) -> _SourceBuildEnvironment:
    originals, marker_environment, active = _source_build_requirements(source_root)
    try:
        inventory = SourceBuildInventory(custody, Path(sys.prefix))
    except (OSError, ValueError) as exc:
        raise SourceExtensionProducerError(str(exc)) from exc
    resolved: list[ResolvedBuildRequirement] = []
    unsatisfied: list[str] = []
    for raw, requirement in active:
        installed = inventory.requirement(raw, requirement)
        if installed is None:
            unsatisfied.append(raw)
        else:
            resolved.append(installed)
    if unsatisfied:
        raise SourceExtensionProducerError(
            "locked source-build environment does not satisfy upstream build "
            "requirements; its configured dependency group or frozen lock is "
            "incomplete: " + ", ".join(unsatisfied)
        )
    return _SourceBuildEnvironment(
        python_executable=sys.executable,
        requirements=originals,
        marker_environment=marker_environment,
        active_requirements=tuple(raw for raw, _requirement in active),
        resolved=tuple(resolved),
        custody=custody,
        inventory=inventory,
    )


def _run_locked_source_extension_producer(
    environment: LockedSourceBuildEnvironment,
    *,
    invocation: SourceExtensionSetInvocation,
) -> int:
    argv = replace(invocation, prepared=True).module_argv(
        str(environment.python_executable)
    )
    child_environment = ProcessEnvironmentBuilder(os.environ)
    current_src = str((compiler_source_root() / "src").resolve())
    child_environment["PYTHONPATH"] = current_src
    child_environment.pop("PYTHONHOME", None)
    child_environment["PYTHONNOUSERSITE"] = "1"
    child_environment["VIRTUAL_ENV"] = str(environment.root)
    child_environment["PATH"] = _locked_console_tool_path(
        environment.python_executable.parent.resolve(),
        child_environment.get("PATH"),
    )
    return process_guard.run_completed_command(
        argv,
        cwd=compiler_source_root(),
        env=ProcessEnvironment(child_environment),
        check=False,
    ).returncode


def _locked_console_tool_path(
    scripts_root: str | Path,
    inherited_path: str | None,
    *,
    separator: str = os.pathsep,
) -> str:
    """Prepend the attested environment scripts to intentional host tools."""
    locked = str(scripts_root)
    return separator.join((locked, inherited_path)) if inherited_path else locked


def _source_build_config_tools(
    environment: _SourceBuildEnvironment,
) -> tuple[_SourceBuildConfigTool, ...]:
    inventory = environment.inventory
    tools: dict[str, _SourceBuildConfigTool] = {}
    for resolved in environment.resolved:
        distribution = inventory.distribution(resolved.distribution)
        assert distribution is not None
        for name in inventory.executable_names(distribution=resolved.distribution):
            if not name.endswith("-config"):
                continue
            image = inventory.executable(name, distribution=resolved.distribution)
            tool = _SourceBuildConfigTool(
                name=name,
                image=image,
                distribution=resolved.distribution,
                version=resolved.version,
            )
            previous = tools.get(tool.name)
            if previous is not None and previous != tool:
                raise SourceExtensionProducerError(
                    f"multiple build requirements own config tool {tool.name!r}: "
                    f"{previous.distribution}, {tool.distribution}"
                )
            tools[tool.name] = tool
    return tuple(tools[name] for name in sorted(tools))


def _ensure_meson_pkg_config(
    build_root: Path, environment: _SourceBuildEnvironment
) -> _SourceBuildConfigTool:
    inventory = environment.inventory
    requirement = Requirement(MOLT_PKGCONF_REQUIREMENT)
    resolved = inventory.requirement(MOLT_PKGCONF_REQUIREMENT, requirement)
    if resolved is None:
        raise SourceExtensionProducerError(
            "source build environment is missing Molt's locked Meson tool "
            f"requirement {MOLT_PKGCONF_REQUIREMENT}; the producer never installs "
            "into its active interpreter"
        )
    image = inventory.executable("pkg-config", distribution=resolved.distribution)
    path = image.path
    with stable_executable_probe(path, label="pkg-config", identity=image.content):
        version = _run_process((str(path), "--version"), cwd=build_root)
    if (
        version.returncode != 0
        or version.stdout.strip() != resolved.version.removesuffix(".post0")
    ):
        detail = (version.stderr or version.stdout).strip()
        raise SourceExtensionProducerError(
            f"pinned pkg-config executable {path} does not attest "
            f"{resolved.version}: {detail or f'returncode={version.returncode}'}"
        )
    return _SourceBuildConfigTool(
        name="pkg-config",
        image=image,
        distribution=resolved.distribution,
        version=resolved.version,
    )


def _materialize_meson_config_tool_cross(
    path: Path, tools: Sequence[_SourceBuildConfigTool]
) -> Path | None:
    if not tools:
        return None
    path.parent.mkdir(parents=True, exist_ok=True)
    lines = ["[binaries]"]
    lines.extend(
        f"{tool.name} = {_meson_array((str(tool.path),))}"
        for tool in sorted(tools, key=lambda item: item.name)
    )
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return path


# Install prefix of every cross build: POSIX-absolute (Meson validates the
# prefix by the host machine's rules) and free of producer identity, so the
# install_filename entries in the build metadata are reproducible as written.
MESON_INSTALL_PREFIX = "/molt-install-prefix"


def _run_meson_setup(
    *,
    source_root: Path,
    build_root: Path,
    meson_cross_files: Sequence[Path],
    meson_native: Path,
    setup_args: Sequence[str],
    driver: _SourceMesonDriver,
    backend: _SourceNinjaDriver,
) -> None:
    try:
        setup_args = validate_source_extension_meson_setup_args(setup_args)
    except ValueError as exc:
        raise SourceExtensionProducerError(str(exc)) from exc
    argv: list[str] = [
        *driver.command,
        "setup",
        str(build_root),
        str(source_root),
    ]
    for meson_cross in meson_cross_files:
        argv.extend(("--cross-file", str(meson_cross)))
    argv.extend(("--native-file", str(meson_native)))
    # Meson's default install prefix is a producer host path (`c:/` on
    # Windows, `/usr/local` elsewhere) that leaks into every install_filename
    # of the build metadata. The seal targets a POSIX host, so the prefix is
    # one fixed POSIX-absolute location that names no machine at all.
    argv.append(f"--prefix={MESON_INSTALL_PREFIX}")
    argv.extend(setup_args)
    environment = ProcessEnvironment(os.environ).updated({"NINJA": backend.command[0]})
    # Compiler detection can create a.out even when querying a linker version.
    # The existing build directory owns all Meson subprocess scratch output.
    result = _run_process(argv, cwd=build_root, env=environment)
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise SourceExtensionProducerError(
            f"upstream Meson setup failed ({result.returncode}): {detail}"
        )


def _source_meson_driver(
    source_root: Path, environment: _SourceBuildEnvironment
) -> _SourceMesonDriver:
    pyproject_path = source_root / "pyproject.toml"
    try:
        payload = tomllib.loads(pyproject_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, tomllib.TOMLDecodeError) as exc:
        raise SourceExtensionProducerError(
            f"failed to read upstream Meson authority from {pyproject_path}: {exc}"
        ) from exc
    tool = payload.get("tool")
    meson_python = tool.get("meson-python") if isinstance(tool, Mapping) else None
    raw_driver = (
        meson_python.get("meson") if isinstance(meson_python, Mapping) else None
    )
    if raw_driver is not None:
        if not isinstance(raw_driver, str) or not raw_driver.strip():
            raise SourceExtensionProducerError(
                f"{pyproject_path}: tool.meson-python.meson must be a relative path"
            )
        relative = Path(raw_driver.strip())
        if relative.is_absolute() or ".." in relative.parts:
            raise SourceExtensionProducerError(
                f"{pyproject_path}: tool.meson-python.meson escapes source custody"
            )
        driver = (source_root / relative).resolve()
        if not driver.is_relative_to(source_root.resolve()) or not driver.is_file():
            raise SourceExtensionProducerError(
                f"upstream-declared Meson driver is absent: {driver}"
            )
        return _SourceMesonDriver(
            command=(sys.executable, str(driver)),
            manifest={
                "kind": "source-vendored",
                "path": relative.as_posix(),
                "sha256": _sha256_file(driver),
            },
        )
    meson = environment.inventory.distribution("meson")
    if meson is None:
        raise SourceExtensionProducerError(
            "source build environment has no Meson distribution and upstream did "
            "not declare tool.meson-python.meson"
        )
    return _SourceMesonDriver(
        command=(sys.executable, "-m", "mesonbuild.mesonmain"),
        manifest={
            "kind": "build-environment",
            "module": "mesonbuild.mesonmain",
            "distribution": "meson",
            "version": str(meson["version"]),
        },
    )


def _source_ninja_driver(
    build_root: Path, environment: _SourceBuildEnvironment
) -> _SourceNinjaDriver:
    inventory = environment.inventory
    distribution = inventory.distribution("ninja")
    if distribution is None:
        raise SourceExtensionProducerError(
            "source build environment has no Ninja backend distribution"
        )
    image = inventory.executable("ninja", distribution="ninja")
    path = image.path
    command = (str(path),)
    with stable_executable_probe(path, label="Ninja", identity=image.content):
        result = _run_process((*command, "--version"), cwd=build_root)
    reported_version = result.stdout.strip()
    if result.returncode != 0 or not reported_version:
        detail = (result.stderr or result.stdout).strip()
        raise SourceExtensionProducerError(
            f"Ninja backend cannot attest its version: {detail}"
        )
    return _SourceNinjaDriver(
        image=image,
        manifest={
            "distribution": str(distribution["name"]),
            "version": str(distribution["version"]),
            "reported_version": reported_version,
            "path": path.name,
            "sha256": image.content.sha256,
        },
    )


def _require_real_meson_metadata(build_root: Path) -> tuple[Path, Path, Path, Path]:
    paths = (
        build_root / "meson-info" / "intro-targets.json",
        build_root / "compile_commands.json",
        build_root / "meson-info" / "intro-installed.json",
        build_root / "meson-info" / "intro-dependencies.json",
    )
    missing = [str(path) for path in paths if not path.is_file()]
    if missing:
        raise SourceExtensionProducerError(
            "Meson setup did not emit required real introspection metadata: "
            + ", ".join(missing)
        )
    return paths


def _installed_source_path(
    raw_path: str, *, source_root: Path, build_root: Path
) -> Path:
    path = Path(raw_path).expanduser()
    if path.is_absolute():
        return path.resolve()
    for root in (build_root, source_root):
        candidate = (root / path).resolve()
        if candidate.exists():
            return candidate
    return (build_root / path).resolve()


def _installed_package_relative_path(
    raw_destination: str, *, package: str
) -> Path | None:
    normalized = raw_destination.replace("\\", "/")
    parts = tuple(part for part in normalized.split("/") if part and part != ".")
    try:
        package_index = parts.index(package)
    except ValueError:
        return None
    relative = Path(*parts[package_index:])
    if any(part == ".." for part in relative.parts):
        raise SourceExtensionProducerError(
            f"Meson installed destination escapes package root: {raw_destination}"
        )
    return relative


def _stage_installed_package_files(
    *,
    intro_installed: Path,
    source_root: Path,
    build_root: Path,
    package: str,
    publish_root: Path,
    location_roots: Sequence[tuple[PurePath, str]],
    required_installed_files: Sequence[str],
) -> tuple[Path, ...]:
    try:
        payload = json.loads(intro_installed.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        raise SourceExtensionProducerError(
            f"failed to read Meson installed-file introspection {intro_installed}: {exc}"
        ) from exc
    if not isinstance(payload, Mapping):
        raise SourceExtensionProducerError(
            f"Meson installed-file introspection must be an object: {intro_installed}"
        )

    def installed_leaves(source: Path, relative: Path) -> tuple[tuple[Path, Path], ...]:
        if source.is_file():
            return ((source, relative),)
        if not source.is_dir():
            raise SourceExtensionProducerError(
                f"Meson installed source is missing: {source}"
            )
        return tuple(
            (child, relative / child.relative_to(source))
            for child in sorted(source.rglob("*"), key=lambda path: path.as_posix())
            if child.is_file()
        )

    def is_installed_package_support(relative: Path) -> bool:
        return (
            relative.suffix in {".py", ".pyi"}
            or relative.name == "py.typed"
            or "include" in relative.parts
        )

    staged_by_relative: dict[Path, Path] = {}
    for raw_source, raw_destination in sorted(
        payload.items(), key=lambda item: str(item[0])
    ):
        if not isinstance(raw_source, str) or not isinstance(raw_destination, str):
            raise SourceExtensionProducerError(
                "Meson installed-file introspection entries must map path strings "
                "to path strings"
            )
        relative = _installed_package_relative_path(raw_destination, package=package)
        if relative is None:
            continue
        source = _installed_source_path(
            raw_source, source_root=source_root, build_root=build_root
        )
        # Meson introspection covers the whole package build, including native
        # outputs outside this selected extension set. Preserve the established
        # support-file projection for leaf rows before requiring their source;
        # directory rows still expand recursively because Meson's install_subdir
        # entries are the authority for Python package structure.
        if not is_installed_package_support(relative) and not source.is_dir():
            continue
        for leaf_source, leaf_relative in installed_leaves(source, relative):
            if not is_installed_package_support(leaf_relative):
                continue
            try:
                raw_bytes = leaf_source.read_bytes()
            except OSError as exc:
                raise SourceExtensionProducerError(
                    f"cannot read installed package source {leaf_source}: {exc}"
                ) from exc
            try:
                canonical_bytes = _canonicalize_location_string(
                    raw_bytes.decode("utf-8"), location_roots
                ).encode("utf-8")
            except UnicodeError:
                canonical_bytes = raw_bytes
            previous = staged_by_relative.get(leaf_relative)
            if previous is not None:
                if (publish_root / leaf_relative).read_bytes() != canonical_bytes:
                    raise SourceExtensionProducerError(
                        "Meson installs different package files to the same path: "
                        f"{leaf_relative}"
                    )
                continue
            destination = publish_root / leaf_relative
            _atomic_write_bytes(destination, canonical_bytes)
            staged_by_relative[leaf_relative] = leaf_source

    required = tuple(required_installed_files)
    missing = [item for item in required if Path(item) not in staged_by_relative]
    if missing:
        raise SourceExtensionProducerError(
            "Meson installed-file introspection is incomplete for the package "
            f"root; missing: {', '.join(missing)}"
        )
    return tuple(sorted((publish_root / path) for path in staged_by_relative))


def _declared_wheel_path(
    manifest: Mapping[str, Any], *, output_root: Path, module: str
) -> Path:
    raw_wheel = manifest.get("wheel")
    if not isinstance(raw_wheel, str) or not raw_wheel.strip():
        raise SourceExtensionProducerError(
            f"built extension {module} has no declared wheel path"
        )
    wheel = Path(raw_wheel).expanduser()
    if not wheel.is_absolute():
        wheel = output_root / wheel
    wheel = wheel.resolve()
    resolved_output_root = output_root.resolve()
    if not wheel.is_relative_to(resolved_output_root):
        raise SourceExtensionProducerError(
            f"built extension {module} wheel escapes transactional output: {wheel}"
        )
    if not wheel.is_file():
        raise SourceExtensionProducerError(
            f"built extension {module} wheel is missing: {wheel}"
        )
    return wheel


def _audit_declared_wheel(
    manifest: Mapping[str, Any], *, output_root: Path, module: str
) -> str:
    expected_sha256 = manifest.get("wheel_sha256")
    if not isinstance(expected_sha256, str) or not expected_sha256:
        raise SourceExtensionProducerError(
            f"built extension {module} has no wheel checksum"
        )
    wheel = _declared_wheel_path(
        manifest,
        output_root=output_root,
        module=module,
    )
    actual_sha256 = _sha256_file(wheel)
    if actual_sha256 != expected_sha256:
        raise SourceExtensionProducerError(
            f"built extension {module} wheel checksum mismatch"
        )
    return actual_sha256


def _audit_producer_contract(
    manifest: Mapping[str, Any],
    *,
    module: str,
    expected_target_triple: str,
    expected_target_python: TargetPythonVersion,
    expected_package_version: str,
) -> None:
    try:
        current_abi = _default_molt_c_api_version(compiler_source_root())
    except ValueError as exc:
        raise SourceExtensionProducerError(str(exc)) from exc
    expected = {
        "deterministic": True,
        "loader_kind": "libmolt_source",
        "runtime_linkage": "static_link",
        "artifact_kind": source_extension_artifact_kind(expected_target_triple),
        "target_triple": expected_target_triple,
        "target_python": expected_target_python.tag,
        "python_tag": f"py{expected_target_python.major}",
        "version": expected_package_version,
        "abi_tier": "cpython-abi",
        "molt_c_api_version": current_abi,
        "abi_tag": f"molt_abi{current_abi.split('.', 1)[0]}",
    }
    mismatches = [
        f"{field_name}: expected {expected_value!r}, got {manifest.get(field_name)!r}"
        for field_name, expected_value in expected.items()
        if manifest.get(field_name) != expected_value
    ]
    if mismatches:
        raise SourceExtensionProducerError(
            f"built extension {module} violates producer/consumer contract: "
            + "; ".join(mismatches)
        )


def _audit_extension_output(
    *,
    output_root: Path,
    module: str,
    source_plan_target: str,
    expected_target_triple: str,
    expected_target_python: TargetPythonVersion,
    expected_package_version: str,
    python_exports: Sequence[str],
    capabilities: Sequence[str],
    provided_capsules: Sequence[str],
) -> _ProducedExtension:
    manifest_path = output_root / "extension_manifest.json"
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        raise SourceExtensionProducerError(
            f"failed to read built extension manifest {manifest_path}: {exc}"
        ) from exc
    if not isinstance(manifest, dict):
        raise SourceExtensionProducerError(
            f"built extension manifest is not an object: {manifest_path}"
        )
    validation = _validate_extension_manifest(
        manifest,
        manifest_dir=output_root,
        wheel_path=None,
        require_nonempty_capabilities=False,
        required_abi=None,
        require_checksum=True,
        warn_missing_checksum=False,
    )
    if validation.errors:
        raise SourceExtensionProducerError(
            f"built extension manifest failed audit for {module}: "
            + "; ".join(validation.errors)
        )
    if manifest.get("module") != module:
        raise SourceExtensionProducerError(
            f"built extension module mismatch: expected {module!r}, "
            f"got {manifest.get('module')!r}"
        )
    if manifest.get("capabilities") != list(capabilities):
        raise SourceExtensionProducerError(
            f"built extension {module} capabilities differ from configured exact "
            f"contract: expected {list(capabilities)}, "
            f"got {manifest.get('capabilities')!r}"
        )
    _audit_producer_contract(
        manifest,
        module=module,
        expected_target_triple=expected_target_triple,
        expected_target_python=expected_target_python,
        expected_package_version=expected_package_version,
    )
    source_plan = manifest.get("source_plan")
    if (
        not isinstance(source_plan, Mapping)
        or source_plan.get("target_selector") != source_plan_target
    ):
        raise SourceExtensionProducerError(
            "built extension "
            f"{module} did not attest configured Meson target {source_plan_target!r}"
        )
    export_errors: list[str] = []
    actual_exports = _manifest_dotted_name_tuple(
        manifest,
        "python_exports",
        package=module.split(".", 1)[0],
        errors=export_errors,
    )
    if export_errors:
        raise SourceExtensionProducerError(
            f"built extension {module} has invalid Python export custody: "
            + "; ".join(export_errors)
        )
    if set(actual_exports) != set(python_exports):
        raise SourceExtensionProducerError(
            f"built extension {module} python exports differ from configured exact "
            f"custody: expected {sorted(python_exports)}, got {sorted(actual_exports)}"
        )
    actual_capsules = manifest.get("provided_capsules")
    if actual_capsules != list(provided_capsules):
        raise SourceExtensionProducerError(
            f"built extension {module} capsule ownership differs from configured "
            f"exact custody: expected {list(provided_capsules)}, "
            f"got {actual_capsules!r}"
        )
    init_symbol = f"PyInit_{module.rsplit('.', 1)[-1]}"
    closure = manifest.get("object_closure")
    if not isinstance(closure, Mapping):
        raise SourceExtensionProducerError(
            f"built extension {module} has no object closure"
        )
    if manifest.get("init_symbol") != init_symbol:
        raise SourceExtensionProducerError(
            f"built extension {module} has wrong init symbol"
        )
    if closure.get("root_symbol") != init_symbol:
        raise SourceExtensionProducerError(
            f"built extension {module} object closure has wrong root symbol"
        )
    owner = closure.get("init_symbol_owner")
    if not isinstance(owner, str) or not owner:
        raise SourceExtensionProducerError(
            f"built extension {module} object closure has no init-symbol owner"
        )
    try:
        validate_source_extension_object_closure_sources(
            closure,
            manifest_dir=output_root,
            manifest=manifest,
        )
        validated_object_closure = validate_source_extension_object_closure(manifest)
        _closure_identity, closure_digest = validated_object_closure
    except SourceExtensionObjectClosureError as exc:
        raise SourceExtensionProducerError(
            f"built extension {module} has invalid object closure: {exc}"
        ) from exc
    extension = manifest.get("extension")
    if not isinstance(extension, str) or not extension:
        raise SourceExtensionProducerError(
            f"built extension {module} has no artifact path"
        )
    artifact_path = output_root / Path(extension)
    artifact_manifest_path = artifact_path.with_name(
        artifact_path.name + ".extension_manifest.json"
    )
    if not artifact_path.is_file() or not artifact_manifest_path.is_file():
        raise SourceExtensionProducerError(
            f"built extension {module} did not publish artifact plus sidecar"
        )
    artifact_closure_errors = validate_source_extension_artifact_object_closure(
        artifact_path=artifact_path,
        manifest=manifest,
        validated_closure=validated_object_closure,
    )
    if artifact_closure_errors:
        raise SourceExtensionProducerError(
            f"built extension {module} artifact/object closure mismatch: "
            + "; ".join(artifact_closure_errors)
        )
    try:
        artifact_manifest = json.loads(
            artifact_manifest_path.read_text(encoding="utf-8")
        )
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        raise SourceExtensionProducerError(
            f"failed to read built artifact sidecar {artifact_manifest_path}: {exc}"
        ) from exc
    try:
        validate_source_extension_manifest_input_custody(manifest)
        expected_artifact_manifest = project_source_extension_manifest_inputs(
            manifest,
            source_manifest_path=manifest_path,
            output_manifest_path=artifact_manifest_path,
            publish_root=output_root,
            staged_inputs={
                source_extension_manifest_path(
                    raw_path, manifest_path=manifest_path
                ): source_extension_input_custody_path(digest)
                for _field, raw_path, digest in source_extension_manifest_input_rows(
                    manifest
                )
            },
        )
    except ValueError as exc:
        raise SourceExtensionProducerError(
            f"built extension {module} has invalid retained input custody: {exc}"
        ) from exc
    expected_artifact_manifest["extension"] = artifact_path.name
    if artifact_manifest != expected_artifact_manifest:
        raise SourceExtensionProducerError(
            f"built extension {module} artifact sidecar differs from audited manifest"
        )
    artifact_sha256 = _sha256_file(artifact_path)
    if manifest.get("extension_sha256") != artifact_sha256:
        raise SourceExtensionProducerError(
            f"built extension {module} artifact checksum mismatch"
        )
    wheel_sha256 = _audit_declared_wheel(
        manifest, output_root=output_root, module=module
    )
    wheel_path = _declared_wheel_path(manifest, output_root=output_root, module=module)
    return _ProducedExtension(
        module=module,
        target=source_plan_target,
        capabilities=tuple(capabilities),
        output_root=output_root,
        manifest_path=manifest_path,
        artifact_path=artifact_path,
        artifact_manifest_path=artifact_manifest_path,
        wheel_path=wheel_path,
        artifact_sha256=artifact_sha256,
        wheel_sha256=wheel_sha256,
        object_closure_sha256=closure_digest,
    )


def _build_extension(
    *,
    source_root: Path,
    build_root: Path,
    intro_targets: Path,
    compile_commands: Path,
    output_root: Path,
    module: str,
    target_name: str,
    python_exports: Sequence[str],
    capabilities: Sequence[str],
    provided_capsules: Sequence[str],
    exclude_linked_static_libraries: Sequence[str],
    target: str,
    target_python: TargetPythonVersion,
    package_version: str,
    abi_tier: str,
    tool_commands: Mapping[str, Sequence[str]],
    backend: _SourceNinjaDriver,
    python_provider: SourceExtensionPythonProvider | None = None,
    inventory: SourceBuildInventory | None = None,
) -> _ProducedExtension:
    target_plan = resolve_source_extension_target_plan(
        admit_target(target),
        host_platform=sys.platform,
        host_arch=platform.machine(),
    )
    stdout = io.StringIO()
    stderr = io.StringIO()
    with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
        rc = extension_commands.extension_build(
            project=str(source_root),
            out_dir=str(output_root),
            module=module,
            capabilities=list(capabilities),
            provided_capsules=list(provided_capsules),
            python_export=list(python_exports),
            deterministic=True,
            python_version=target_python.short,
            target=target,
            source_plan=str(intro_targets),
            source_plan_target=target_name,
            source_plan_source_root=str(source_root),
            source_plan_build_root=str(build_root),
            source_plan_compile_commands=str(compile_commands),
            source_plan_exclude_linked_static_libraries=list(
                exclude_linked_static_libraries
            ),
            abi_tier=abi_tier,
            tool_commands=tool_commands,
            source_plan_ninja_command=backend.command,
            source_plan_python_provider=python_provider,
            source_build_inventory=inventory,
            json_output=False,
            verbose=False,
        )
    if rc != 0:
        detail = (stderr.getvalue() or stdout.getvalue()).strip()
        raise SourceExtensionProducerError(
            f"extension build failed for {module} ({rc}): {detail}"
        )
    return _audit_extension_output(
        output_root=output_root,
        module=module,
        source_plan_target=target_name,
        expected_target_triple=target_plan.target_triple,
        expected_target_python=target_python,
        expected_package_version=package_version,
        python_exports=python_exports,
        capabilities=capabilities,
        provided_capsules=provided_capsules,
    )


def _preflight_extension_set_plans(
    *,
    source_root: Path,
    build_root: Path,
    intro_targets: Path,
    compile_commands: Path,
    extension_set: SourceExtensionSet,
    python_provider: SourceExtensionPythonProvider | None = None,
) -> None:
    failures: list[str] = []
    for spec in extension_set.extensions:
        plan, errors = _load_meson_intro_targets_source_extension_plan(
            plan_path=intro_targets,
            project_root=source_root,
            module_name=spec.module,
            selector=spec.target,
            source_root=source_root,
            build_root=build_root,
            compile_commands=compile_commands,
            exclude_linked_static_libraries=(spec.exclude_linked_static_libraries),
            python_provider=python_provider,
        )
        if plan is None or errors:
            detail = "; ".join(errors) if errors else "no source plan"
            failures.append(f"{spec.module}: {detail}")
    if failures:
        raise SourceExtensionProducerError(
            "configured extension set has invalid Meson source plans before "
            "compilation: " + " | ".join(failures)
        )


def _relative_manifest_path(path: Path, manifest_dir: Path) -> str:
    return os.path.relpath(path, manifest_dir).replace("\\", "/")


def _stage_extension(
    produced: _ProducedExtension,
    *,
    publish_root: Path,
    location_roots: Sequence[tuple[PurePath, str]],
    plan_metadata: Mapping[str, Path],
) -> _ProducedExtension:
    relative_artifact = produced.artifact_path.relative_to(produced.output_root)
    destination = publish_root / relative_artifact
    sidecar_path = destination.with_name(destination.name + ".extension_manifest.json")
    try:
        raw_manifest = json.loads(
            produced.artifact_manifest_path.read_text(encoding="utf-8")
        )
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        raise SourceExtensionProducerError(
            f"failed to reload audited extension manifest: {exc}"
        ) from exc
    if not isinstance(raw_manifest, dict):
        raise SourceExtensionProducerError(
            "audited extension manifest is not an object"
        )
    raw_target_triple = raw_manifest.get("target_triple")
    if not isinstance(raw_target_triple, str) or not raw_target_triple:
        raise SourceExtensionProducerError(
            "audited extension manifest has no target-triple authority"
        )
    link_requirements, link_requirement_errors = (
        parse_source_extension_link_requirements(
            raw_manifest,
            expected_target_triple=raw_target_triple,
        )
    )
    if link_requirement_errors:
        raise SourceExtensionProducerError(
            "cannot publish source-extension link requirements: "
            + "; ".join(link_requirement_errors)
        )
    assert link_requirements is not None
    materialized_link_requirements, materialization_errors = (
        materialize_source_extension_link_requirements(
            link_requirements,
            package_root=produced.output_root / produced.module.split(".", 1)[0],
            manifest_dir=produced.artifact_manifest_path.parent,
            publish_root=publish_root / produced.module.split(".", 1)[0],
        )
    )
    if materialization_errors:
        raise SourceExtensionProducerError(
            "cannot relocate source-extension link requirements: "
            + "; ".join(materialization_errors)
        )
    assert materialized_link_requirements is not None
    raw_manifest["link_requirements"] = (
        materialized_link_requirements.manifest_payload()
    )
    capsule_errors = canonicalize_source_extension_manifest_required_capsules(
        raw_manifest,
        manifest_path=produced.artifact_manifest_path,
    )
    if capsule_errors:
        raise SourceExtensionProducerError(
            "cannot canonicalize source-derived capsule custody: "
            + "; ".join(capsule_errors)
        )

    raw_source_plan = raw_manifest.get("source_plan")
    raw_plan_path = (
        Path(str(raw_source_plan["plan"]))
        if isinstance(raw_source_plan, Mapping) and raw_source_plan.get("plan")
        else None
    )
    raw_compile_commands_path = (
        Path(str(raw_source_plan["compile_commands"]))
        if isinstance(raw_source_plan, Mapping)
        and raw_source_plan.get("compile_commands")
        else None
    )
    runtime_import_errors = (
        canonicalize_source_extension_manifest_runtime_python_imports(
            raw_manifest, manifest_path=produced.artifact_manifest_path
        )
    )
    if runtime_import_errors:
        raise SourceExtensionProducerError(
            "cannot derive source-owned eager imports: "
            + "; ".join(runtime_import_errors)
        )
    try:
        staged_sources = stage_source_extension_manifest_inputs(
            raw_manifest,
            manifest_path=produced.artifact_manifest_path,
            publish_root=publish_root,
        )
        embedded_inputs = project_source_extension_manifest_inputs(
            raw_manifest,
            source_manifest_path=produced.artifact_manifest_path,
            output_manifest_path=publish_root / "extension_manifest.json",
            publish_root=publish_root,
            staged_inputs=staged_sources,
        )
        sidecar_inputs = project_source_extension_manifest_inputs(
            raw_manifest,
            source_manifest_path=produced.artifact_manifest_path,
            output_manifest_path=sidecar_path,
            publish_root=publish_root,
            staged_inputs=staged_sources,
        )
    except (ValueError, OSError) as exc:
        raise SourceExtensionProducerError(
            f"cannot retain source-extension compilation inputs: {exc}"
        ) from exc
    canonical_embedded_manifest = _canonical_extension_manifest_for_wheel(
        embedded_inputs,
        location_roots=location_roots,
        meson_plan_path=raw_plan_path,
        compile_commands_path=raw_compile_commands_path,
    )
    canonical_embedded_manifest["extension"] = relative_artifact.as_posix()
    canonical_embedded_manifest = _compact_source_extension_manifest(
        canonical_embedded_manifest
    )
    _validate_compact_source_extension_manifest(canonical_embedded_manifest)
    validate_source_extension_object_closure(canonical_embedded_manifest)
    _require_location_neutral(
        canonical_embedded_manifest,
        authority=f"embedded extension manifest for {produced.module}",
    )

    manifest = _canonicalize_locations(
        sidecar_inputs,
        location_roots,
    )
    assert isinstance(manifest, dict)
    manifest["extension"] = destination.name

    wheel_relative = (
        Path("provenance")
        / "wheels"
        / Path(*produced.module.split("."))
        / produced.wheel_path.name
    )
    wheel_destination = publish_root / wheel_relative
    manifest["wheel"] = _relative_manifest_path(wheel_destination, sidecar_path.parent)

    raw_source_plan = manifest.get("source_plan")
    if isinstance(raw_source_plan, dict):
        source_plan = {
            key: raw_source_plan[key]
            for key in (
                "kind",
                "target_id",
                "target_name",
                "target_selector",
                "target_type",
                "link_projection",
                "python_provider",
            )
            if key in raw_source_plan
        }
        source_plan["schema_version"] = 1
        source_plan["plan"] = _relative_manifest_path(
            plan_metadata["intro_targets"], sidecar_path.parent
        )
        source_plan["compile_commands"] = _relative_manifest_path(
            plan_metadata["compile_commands"], sidecar_path.parent
        )
        source_plan["plan_sha256"] = _sha256_file(plan_metadata["intro_targets"])
        source_plan["compile_commands_sha256"] = _sha256_file(
            plan_metadata["compile_commands"]
        )
        source_plan["dependencies"] = _relative_manifest_path(
            plan_metadata["intro_dependencies"], sidecar_path.parent
        )
        source_plan["dependencies_sha256"] = _sha256_file(
            plan_metadata["intro_dependencies"]
        )
        source_plan_identity = dict(source_plan)
        source_plan["digest"] = hashlib.sha256(
            json.dumps(
                source_plan_identity,
                sort_keys=True,
                separators=(",", ":"),
            ).encode("utf-8")
        ).hexdigest()
        manifest["source_plan"] = source_plan
        build = manifest.get("build")
        if isinstance(build, dict):
            build["source_plan_digest"] = source_plan["digest"]

    closure = manifest.get("object_closure")
    if not isinstance(closure, dict):
        raise SourceExtensionProducerError(
            f"built extension {produced.module} lost object-closure custody"
        )
    objects = closure.get("objects")
    if not isinstance(objects, list) or not objects:
        raise SourceExtensionProducerError(
            f"built extension {produced.module} has no final object closure"
        )
    manifest["sources"] = [
        str(item["source"])
        for item in objects
        if isinstance(item, Mapping) and isinstance(item.get("source"), str)
    ]
    raw_regenerations = manifest.get("cython_standalone")
    if isinstance(raw_regenerations, list):
        manifest["cython_standalone"] = [
            {
                key: regeneration[key]
                for key in (
                    "pyx",
                    "regenerated_c",
                    "standalone",
                    "cython_version",
                    "cython_argv",
                    "compile_profile",
                    "compile_args",
                    "cimport_packages",
                    "dependencies",
                    "working_directory",
                )
                if key in regeneration
            }
            for regeneration in raw_regenerations
            if isinstance(regeneration, Mapping)
        ]
    try:
        validate_source_extension_object_closure_sources(
            closure,
            manifest_dir=sidecar_path.parent,
            manifest=manifest,
        )
        finalize_source_extension_object_closure(manifest)
    except SourceExtensionObjectClosureError as exc:
        raise SourceExtensionProducerError(
            f"cannot finalize source-extension object closure: {exc}"
        ) from exc
    manifest = _compact_source_extension_manifest(manifest)
    _validate_compact_source_extension_manifest(manifest)
    validate_source_extension_object_closure(manifest)
    _require_location_neutral(
        manifest,
        authority=f"extension manifest for {produced.module}",
    )
    try:
        wheel_sha256, _embedded_manifest = _rewrite_staged_extension_wheel(
            produced.wheel_path,
            wheel_destination,
            canonical_embedded_manifest=canonical_embedded_manifest,
            retained_inputs={
                relative.as_posix(): publish_root / relative
                for relative in staged_sources.values()
            },
        )
    except (ValueError, OSError) as exc:
        raise SourceExtensionProducerError(
            f"failed to finalize canonical extension wheel: {exc}"
        ) from exc
    manifest["wheel_sha256"] = wheel_sha256
    try:
        _atomic_copy_file(
            produced.artifact_path,
            destination,
            expected_sha256=produced.artifact_sha256,
        )
        _atomic_write_json(sidecar_path, manifest, sort_keys=True, indent=2)
    except (ValueError, OSError) as exc:
        raise SourceExtensionProducerError(
            f"cannot publish verified source-extension artifact: {exc}"
        ) from exc
    return replace(
        produced,
        artifact_path=destination,
        artifact_manifest_path=sidecar_path,
        wheel_path=wheel_destination,
        wheel_sha256=wheel_sha256,
        object_closure_sha256=str(closure["closure_sha256"]),
    )


def _stage_canonical_metadata_file(
    source: Path,
    destination: Path,
    *,
    location_roots: Sequence[tuple[PurePath, str]],
    normalize_meson_dependency_ids: bool = False,
) -> Path:
    try:
        text = source.read_text(encoding="utf-8")
    except (OSError, UnicodeError) as exc:
        raise SourceExtensionProducerError(
            f"cannot stage build metadata {source}: {exc}"
        ) from exc
    try:
        payload = json.loads(text)
    except json.JSONDecodeError:
        canonical = _canonicalize_location_string(text, location_roots)
        validate_locations = (
            require_source_extension_machine_file_location_neutral
            if source.suffix in {".cross", ".native"}
            else _require_location_neutral
        )
        validate_locations(
            canonical,
            authority=f"canonical build metadata {source}",
        )
        _atomic_write_text(destination, canonical)
    else:
        canonical_payload = (
            _canonicalize_meson_metadata(payload, location_roots)
            if normalize_meson_dependency_ids
            else _canonicalize_locations(payload, location_roots)
        )
        _require_location_neutral(
            canonical_payload,
            authority=f"canonical build metadata {source}",
        )
        _atomic_write_json(destination, canonical_payload, sort_keys=True, indent=2)
    return destination


def _stage_build_metadata(
    *,
    publish_root: Path,
    metadata_root: Path,
    intro_targets: Path,
    compile_commands: Path,
    intro_installed: Path,
    intro_dependencies: Path,
    config_tool_cross: Path | None,
    target_metadata_payload: Mapping[str, Any],
    location_roots: Sequence[tuple[PurePath, str]],
) -> tuple[dict[str, Path], dict[str, Any]]:
    metadata_publish_root = publish_root / "provenance" / "metadata"
    staged = {
        "intro_targets": _stage_canonical_metadata_file(
            intro_targets,
            metadata_publish_root / "meson" / "intro-targets.json",
            location_roots=location_roots,
            normalize_meson_dependency_ids=True,
        ),
        "compile_commands": _stage_canonical_metadata_file(
            compile_commands,
            metadata_publish_root / "meson" / "compile-commands.json",
            location_roots=location_roots,
        ),
        "intro_installed": _stage_canonical_metadata_file(
            intro_installed,
            metadata_publish_root / "meson" / "intro-installed.json",
            location_roots=location_roots,
        ),
        "intro_dependencies": _stage_canonical_metadata_file(
            intro_dependencies,
            metadata_publish_root / "meson" / "intro-dependencies.json",
            location_roots=location_roots,
            normalize_meson_dependency_ids=True,
        ),
    }
    if config_tool_cross is not None:
        staged["config_tool_cross"] = _stage_canonical_metadata_file(
            config_tool_cross,
            metadata_publish_root / "meson" / "build-config-tools.cross",
            location_roots=location_roots,
        )
    for path in sorted(metadata_root.rglob("*")):
        if not path.is_file():
            continue
        relative = path.relative_to(metadata_root)
        if relative.as_posix() == "source-extension-target-metadata.json":
            continue
        staged[f"target/{relative.as_posix()}"] = _stage_canonical_metadata_file(
            path,
            metadata_publish_root / "target" / relative,
            location_roots=location_roots,
        )
    canonical_target_metadata = _canonicalize_locations(
        target_metadata_payload,
        location_roots,
    )
    if not isinstance(canonical_target_metadata, dict):
        raise SourceExtensionProducerError("canonical target metadata is not an object")
    python_pc = staged.get("target/pkgconfig/python3.pc")
    meson_cross = staged.get("target/meson.cross")
    meson_native = staged.get("target/meson.native")
    if python_pc is None or meson_cross is None or meson_native is None:
        raise SourceExtensionProducerError(
            "canonical target metadata lost python3.pc, meson.cross or meson.native"
        )
    canonical_target_metadata["digests"] = {
        "python_pc_sha256": _sha256_file(python_pc),
        "meson_cross_sha256": _sha256_file(meson_cross),
        "meson_native_sha256": _sha256_file(meson_native),
    }
    canonical_target_metadata.pop("digest", None)
    encoded = json.dumps(
        canonical_target_metadata,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    canonical_target_metadata["digest"] = hashlib.sha256(encoded).hexdigest()
    _require_location_neutral(
        canonical_target_metadata,
        authority="canonical source-extension target metadata",
    )
    target_sidecar = (
        metadata_publish_root / "target" / "source-extension-target-metadata.json"
    )
    _atomic_write_json(
        target_sidecar,
        canonical_target_metadata,
        sort_keys=True,
        indent=2,
    )
    staged["target/source-extension-target-metadata.json"] = target_sidecar
    return staged, canonical_target_metadata


def _source_package_input_role(relative: Path) -> str:
    posix = relative.as_posix()
    if posix == "extension_set_manifest.json":
        return "set-manifest"
    if posix.endswith((".molt.wasm", ".molt.a")):
        return "extension-artifact"
    if posix.endswith(
        (".molt.wasm.extension_manifest.json", ".molt.a.extension_manifest.json")
    ):
        return "extension-manifest"
    if posix.startswith("provenance/compiled-inputs/"):
        return "compiled-input"
    if posix.startswith("provenance/wheels/"):
        return "wheel"
    if posix.startswith("provenance/metadata/"):
        return "build-metadata"
    if relative.suffix in {".py", ".pyi"} or relative.name == "py.typed":
        return "python-source"
    return "package-data"


def _target_tool_commands(
    target_plan: SourceExtensionTargetPlan,
    metadata_payload: Mapping[str, Any],
) -> dict[str, tuple[str, ...]]:
    toolchain = metadata_payload.get("toolchain")
    raw_commands = toolchain.get("commands") if isinstance(toolchain, Mapping) else None
    if not isinstance(raw_commands, Mapping):
        raise SourceExtensionProducerError(
            "target metadata has no materialized compiler/archive/symbol command family"
        )
    tool_roles, required_roles = _source_extension_tool_role_contract(
        target_plan.target_triple
    )
    commands: dict[str, tuple[str, ...]] = {}
    for raw_role, raw_command in raw_commands.items():
        if (
            not isinstance(raw_role, str)
            or not raw_role.strip()
            or raw_role != raw_role.strip()
            or not isinstance(raw_command, list)
            or not raw_command
            or not all(isinstance(item, str) and item for item in raw_command)
        ):
            raise SourceExtensionProducerError(
                f"target metadata has an invalid materialized {raw_role!r} command"
            )
        if raw_role not in tool_roles:
            raise SourceExtensionProducerError(
                f"target metadata has unknown materialized command role {raw_role!r}"
            )
        commands[raw_role] = tuple(raw_command)
    missing_roles = sorted(required_roles - commands.keys())
    if missing_roles:
        raise SourceExtensionProducerError(
            "target metadata is missing materialized command roles: "
            + ", ".join(missing_roles)
        )
    return commands


def _producer_location_roots(
    *,
    source_root: Path,
    build_root: Path,
    transaction_root: Path,
    metadata_payload: Mapping[str, Any],
    config_tools: Sequence[_SourceBuildConfigTool],
) -> tuple[tuple[PurePath, str], ...]:
    """The producer's location roots in their canonical, declared order.

    The order is the neutralization order (see ``_ordered_location_roots``):
    every root that can sit inside another is declared before its container.
    Molt's ABI include directories and an interpreter's include and scripts
    directories live inside an environment; an environment, the source, the
    build and the transaction roots may live inside the Molt checkout; a
    toolchain's bin directory, its compiler builtins archive and the WASI
    sysroot live inside the toolchain prefix. The recorded metadata is one
    function of these roles, never of where this host keeps them.
    """
    roots: list[tuple[PurePath, str]] = []
    abi = metadata_payload.get("abi")
    raw_include_dirs = abi.get("include_dirs") if isinstance(abi, Mapping) else None
    if isinstance(raw_include_dirs, list):
        roots.extend(
            (Path(raw_path), f"@molt-abi-include/{index}")
            for index, raw_path in enumerate(raw_include_dirs)
            if isinstance(raw_path, str) and raw_path
        )
    # Captured target and build-machine Darwin commands own SDK operands.
    # SDKs can live inside other producer roots, so neutralize them first.
    for family, namespace in (
        ("toolchain", "@llvm"),
        ("build_toolchain", "@build-llvm"),
    ):
        toolchain = metadata_payload.get(family)
        if not isinstance(toolchain, Mapping) or toolchain.get("wasi_sysroot"):
            continue
        commands = toolchain.get("commands")
        if not isinstance(commands, Mapping):
            continue
        sdk_roots = {
            sdk
            for role in ("c", "cpp")
            if isinstance(command := commands.get(role), (list, tuple))
            and (sdk := compiler_sysroot_arg_value(command)) is not None
        }
        if len(sdk_roots) > 1:
            raise SourceExtensionProducerError(
                "compiler roles have conflicting SDK location roots"
            )
        roots.extend((Path(sdk), f"{namespace}-sdk") for sdk in sdk_roots)
    for scheme, token in (
        ("include", "@python-include"),
        ("platinclude", "@python-platform-include"),
    ):
        raw_path = sysconfig.get_path(scheme)
        if raw_path:
            roots.append((Path(raw_path), token))
    config_by_parent: dict[Path, list[str]] = {}
    for tool in config_tools:
        config_by_parent.setdefault(tool.path.resolve().parent, []).append(tool.name)
    if len(config_by_parent) == 1:
        roots.append((next(iter(config_by_parent)), "@python-scripts"))
    else:
        config_roles = sorted(
            (
                "-".join(sorted(name.replace("_", "-") for name in names)),
                parent,
            )
            for parent, names in config_by_parent.items()
        )
        roots.extend((parent, f"@config-{role}-bin") for role, parent in config_roles)
    roots.extend(
        (
            (Path(sys.prefix), "@python-env"),
            (Path(sys.base_prefix), "@python-base"),
            (build_root, "@build"),
            (transaction_root, "@transaction"),
            (source_root, "@source"),
        )
    )
    toolchain_prefixes: list[tuple[PurePath, str]] = []
    for family, namespace in (
        ("toolchain", "@llvm"),
        ("build_toolchain", "@build-llvm"),
    ):
        toolchain = metadata_payload.get(family)
        if not isinstance(toolchain, Mapping):
            continue
        tools = toolchain.get("tools")
        if isinstance(tools, Mapping):
            tool_paths: dict[str, Path] = {}
            for role, tool in sorted(tools.items()):
                if not isinstance(tool, Mapping):
                    continue
                raw_path = tool.get("path")
                if isinstance(raw_path, str) and raw_path:
                    tool_paths[str(role)] = Path(raw_path).expanduser().resolve().parent
            tool_parents = set(tool_paths.values())
            if len(tool_parents) == 1:
                parent = next(iter(tool_parents))
                roots.append((parent, f"{namespace}-bin"))
                toolchain_prefixes.append((parent.parent, f"{namespace}-prefix"))
            else:
                for role, parent in tool_paths.items():
                    roots.append((parent, f"{namespace}-{role}-bin"))
                    toolchain_prefixes.append(
                        (parent.parent, f"{namespace}-{role}-prefix")
                    )
        archives = toolchain.get("link_probe_archives")
        compiler_rt = (
            archives.get("compiler_rt") if isinstance(archives, Mapping) else None
        )
        compiler_rt_path = (
            compiler_rt.get("path") if isinstance(compiler_rt, Mapping) else None
        )
        if isinstance(compiler_rt_path, str) and compiler_rt_path:
            builtins_path = Path(compiler_rt_path)
            roots.append((builtins_path, "@compiler-rt"))
            roots.append((builtins_path.parent, "@sdk-compiler-runtime"))
        wasi_sysroot = toolchain.get("wasi_sysroot")
        if isinstance(wasi_sysroot, str) and wasi_sysroot:
            roots.append((Path(wasi_sysroot), "@wasi-sysroot"))
    roots.extend(toolchain_prefixes)
    roots.append((compiler_source_root(), "@molt"))
    roots.append((PurePosixPath(MESON_INSTALL_PREFIX), "@install-prefix"))
    # Deduplicate by real directory but keep the spelling the producer was
    # handed: the canonicalizer neutralizes both the lexical and the resolved
    # spelling of each root, and only the lexical one can be preserved here.
    deduped: dict[PurePath, tuple[PurePath, str]] = {}
    for path, token in roots:
        key = path.resolve() if isinstance(path, Path) else path
        deduped.setdefault(key, (path, token))
    return tuple(deduped.values())


def _missing_installed_generated_inputs(
    *,
    intro_installed: Path,
    source_root: Path,
    build_root: Path,
) -> set[Path]:
    try:
        payload = json.loads(intro_installed.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        raise SourceExtensionProducerError(
            f"failed to read Meson installed-file introspection {intro_installed}: {exc}"
        ) from exc
    if not isinstance(payload, Mapping):
        raise SourceExtensionProducerError(
            f"Meson installed-file introspection must be an object: {intro_installed}"
        )
    missing: set[Path] = set()
    for raw_source in payload:
        if not isinstance(raw_source, str):
            raise SourceExtensionProducerError(
                "Meson installed-file introspection source keys must be strings"
            )
        source = _installed_source_path(
            raw_source, source_root=source_root, build_root=build_root
        )
        if (
            not source.is_file()
            and source.suffix.lower() in _GENERATED_INPUT_SUFFIXES
            and source.is_relative_to(build_root.resolve())
        ):
            missing.add(source)
    return missing


def _missing_extension_generated_inputs(
    *,
    backend: _SourceNinjaDriver,
    build_root: Path,
    intro_targets: Path,
    extension_set: SourceExtensionSet,
) -> set[Path]:
    try:
        payload = json.loads(intro_targets.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        raise SourceExtensionProducerError(
            f"failed to read Meson target introspection {intro_targets}: {exc}"
        ) from exc
    if not isinstance(payload, list):
        raise SourceExtensionProducerError(
            f"Meson target introspection must be an array: {intro_targets}"
        )
    missing: set[Path] = set()
    ninja_inputs = _load_ninja_build_all_inputs(build_root)

    def standalone_regenerable(path: Path) -> bool:
        if path.suffix.lower() not in {".c", ".cc", ".cpp", ".cxx"}:
            return False
        if not any(
            dependency.suffix.lower() == ".pyx" and dependency.is_file()
            for dependency in ninja_inputs.get(path.resolve(), ())
        ):
            return False
        pyx_input, error = _source_extension_cython.generated_c_pyx_from_ninja(
            generated_c=path,
            build_root=build_root,
            ninja_command=backend.command,
        )
        if error is not None:
            raise SourceExtensionProducerError(error)
        return pyx_input is not None

    def target_names(target: Mapping[str, Any]) -> set[str]:
        names = {
            str(target.get("id", "")),
            str(target.get("name", "")),
        }
        names.update(_meson_target_filename_names(target.get("filename")))
        return names

    for spec in extension_set.extensions:
        matches = [
            target
            for target in payload
            if isinstance(target, Mapping)
            and str(target.get("type", "")).strip() in _MESON_EXTENSION_TARGET_TYPES
            and spec.target in target_names(target)
        ]
        if len(matches) != 1:
            raise SourceExtensionProducerError(
                f"Meson target selector {spec.target!r} for {spec.module} matched "
                f"{len(matches)} extension targets"
            )
        primary = matches[0]
        try:
            projection = _meson_static_library_projection(
                primary_target=primary,
                payload=payload,
                build_root=build_root,
                exclude_linked_static_libraries=spec.exclude_linked_static_libraries,
            )
        except ValueError as exc:
            raise SourceExtensionProducerError(str(exc)) from exc
        excluded = projection.excluded_targets
        targets = (primary, *projection.targets)
        excluded_outputs = {
            output
            for target in excluded
            for output in _meson_target_output_paths(
                target.get("filename"), build_root=build_root
            )
        }
        for target in targets:
            groups = target.get("target_sources")
            if not isinstance(groups, list):
                continue
            for group in groups:
                generated = (
                    group.get("generated_sources")
                    if isinstance(group, Mapping)
                    else None
                )
                if not isinstance(generated, list):
                    continue
                for raw_path in generated:
                    if not isinstance(raw_path, str):
                        raise SourceExtensionProducerError(
                            f"Meson target {target.get('name')!r} has a non-string "
                            "generated source"
                        )
                    path = Path(raw_path).expanduser()
                    if not path.is_absolute():
                        path = build_root / path
                    path = path.resolve()
                    if not path.is_file() and not standalone_regenerable(path):
                        missing.add(path)
        queue = [
            output
            for target in targets
            for output in _meson_target_output_paths(
                target.get("filename"), build_root=build_root
            )
        ]
        seen: set[Path] = set()
        while queue:
            output = queue.pop()
            if output in seen or output in excluded_outputs:
                continue
            seen.add(output)
            for dependency in ninja_inputs.get(output, ()):
                if dependency in excluded_outputs:
                    continue
                if dependency in ninja_inputs:
                    queue.append(dependency)
                if (
                    not dependency.is_file()
                    and dependency.suffix.lower() in _GENERATED_INPUT_SUFFIXES
                    and dependency in ninja_inputs
                    and not standalone_regenerable(dependency)
                ):
                    missing.add(dependency)
    return {
        path.resolve()
        for path in missing
        if path.resolve().is_relative_to(build_root.resolve())
    }


def _materialize_generated_inputs(
    *,
    backend: _SourceNinjaDriver,
    source_root: Path,
    build_root: Path,
    intro_targets: Path,
    intro_installed: Path,
    extension_set: SourceExtensionSet,
) -> tuple[Path, ...]:
    missing = _missing_installed_generated_inputs(
        intro_installed=intro_installed,
        source_root=source_root,
        build_root=build_root,
    )
    missing.update(
        _missing_extension_generated_inputs(
            backend=backend,
            build_root=build_root,
            intro_targets=intro_targets,
            extension_set=extension_set,
        )
    )
    if not missing:
        return ()
    relative_targets = tuple(
        sorted(path.relative_to(build_root.resolve()).as_posix() for path in missing)
    )
    result = _run_process(
        (*backend.command, "-C", str(build_root), *relative_targets),
        cwd=build_root,
    )
    if result.returncode != 0:
        detail = "\n".join(
            part.strip() for part in (result.stdout, result.stderr) if part.strip()
        )
        raise SourceExtensionProducerError(
            "upstream Meson generator materialization failed "
            f"({result.returncode}): {detail}"
        )
    still_missing = [path for path in sorted(missing) if not path.is_file()]
    if still_missing:
        raise SourceExtensionProducerError(
            "upstream Meson reported successful generator materialization but "
            "outputs remain absent: " + ", ".join(str(path) for path in still_missing)
        )
    return tuple(sorted(missing))


def _build_source_extension_set(
    *,
    package: str,
    package_version: str,
    module_set: str,
    python_version: str,
    source: str,
    build_root: str,
    target: str,
    abi_tier: str = "cpython-abi",
    candidate_output: str | None = None,
    expected_identity_sha256: str | None = None,
    expected_candidate_identity_sha256: str | None = None,
    json_output: bool = False,
    prepared: bool = False,
) -> int:
    candidate_mode = candidate_output is not None
    command: Literal["produce-set", "attest-set-candidate"] = (
        "attest-set-candidate" if candidate_mode else "produce-set"
    )
    source_root = Path(source).expanduser().resolve()
    resolved_build_root = Path(build_root).expanduser().resolve()
    resolved_candidate_output: Path | None = None
    transaction_root: Path | None = None
    producer_lock = None
    publication_custody = None
    candidate_transaction_custody: SourceExtensionCandidateTransactionCustody | None = (
        None
    )
    incumbent_identity: Mapping[str, Any] | None = None
    incumbent_seal = None
    try:
        if not source_root.is_dir():
            raise SourceExtensionProducerError(
                f"source checkout is not a directory: {source_root}"
            )
        registry = load_source_extension_registry()
        extension_set = source_extension_set(
            package,
            package_version,
            module_set,
            registry=registry,
        )
        target_plan = resolve_source_extension_target_plan(
            admit_target(target),
            host_platform=sys.platform,
            host_arch=platform.machine(),
        )
        variant = SourceExtensionVariant(
            target_python=_parse_target_python_version(python_version),
            abi_tier=abi_tier,
            target_triple=target_plan.target_triple,
        )
        target_python = variant.target_python
        registered_candidate_identity_sha256: str | None = None
        if candidate_mode:
            if (
                expected_identity_sha256 is not None
                or expected_candidate_identity_sha256 is not None
            ):
                raise SourceExtensionProducerError(
                    "candidate attestation does not accept publication identities"
                )
        else:
            registered_candidate_identity_sha256 = (
                source_extension_set_expected_identity(
                    extension_set,
                    variant=variant,
                    registry=registry,
                )
            )
            if (
                expected_candidate_identity_sha256 is not None
                and expected_candidate_identity_sha256
                != registered_candidate_identity_sha256
            ):
                raise SourceExtensionProducerError(
                    "--expected-candidate-identity-sha256 differs from the "
                    "registered identity for "
                    f"{variant.cpython}/{variant.abi_tier}/{variant.target_triple}: "
                    f"expected {registered_candidate_identity_sha256}, got "
                    f"{expected_candidate_identity_sha256}"
                )
        invocation = SourceExtensionSetInvocation(
            command=command,
            prepared=prepared,
            package=package,
            package_version=package_version,
            module_set=module_set,
            python_version=python_version,
            source=str(source_root),
            build_root=str(resolved_build_root),
            target=target,
            abi_tier=abi_tier,
            json_output=json_output,
            candidate_output=candidate_output,
            expected_identity_sha256=expected_identity_sha256,
            expected_candidate_identity_sha256=expected_candidate_identity_sha256,
        )
        if not prepared:
            destination = resolve_source_extension_destination(
                extension_set,
                variant=variant,
                source_root=source_root,
                build_root=resolved_build_root,
                candidate_output=candidate_output,
                registry=registry,
            )
            if candidate_mode:
                invocation = replace(invocation, candidate_output=str(destination))
        locked_environment = source_build_environment(
            compiler_source_root(),
            extension_set.build_dependency_group,
            provision=False,
        )
        if not prepared:
            locked_environment = prepare_source_extension_prerequisites(
                extension_set,
                source_root,
                repo_root=compiler_source_root(),
                planned_environment=locked_environment,
                registry=registry,
            )
            return _run_locked_source_extension_producer(
                locked_environment,
                invocation=replace(invocation, prepared=True),
            )
        if not locked_environment.active:
            raise SourceExtensionProducerError(
                "prepared source-extension execution requires the active locked "
                "source-build interpreter; run setup before proof custody"
            )
        verify_source_extension_checkout(extension_set, source_root, registry=registry)
        submodules = _verify_recursive_submodules(source_root)
        verify_source_extension_abi_headers(variant, repo_root=compiler_source_root())
        destination = resolve_source_extension_destination(
            extension_set,
            variant=variant,
            source_root=source_root,
            build_root=resolved_build_root,
            candidate_output=candidate_output,
            registry=registry,
        )
        if candidate_mode:
            resolved_candidate_output = destination
        destination.parent.mkdir(parents=True, exist_ok=True)
        lock_role = "candidate" if candidate_mode else "producer"
        lock_path = destination.parent / f".{destination.name}.{lock_role}.lock"
        producer_lock = _acquire_file_lock(
            lock_path,
            timeout_s=SOURCE_EXTENSION_DESTINATION_LOCK_TIMEOUT_S,
            timeout_message=lock_wait_timeout_message(
                SOURCE_EXTENSION_DESTINATION_LOCK_TIMEOUT_S,
                f"the extension-set {lock_role} lock {lock_path}; "
                f"another producer owns {destination}",
                knob=None,
            ),
        )
        if candidate_mode:
            # Recover a completed rename before requiring absence for a new build.
            assert resolved_candidate_output is not None
            destination = resolved_candidate_output
            candidate_transaction_custody = (
                source_extension_candidate_transaction_custody(
                    destination,
                    producer_lock,
                )
            )
            recover_and_prune_source_extension_candidate_transactions(
                custody=candidate_transaction_custody
            )
            resolve_source_extension_candidate_output(destination)
        else:
            publication_custody = _source_extension_publication_custody(
                destination, producer_lock
            )
            recover_and_prune_source_extension_transactions(
                destination, custody=publication_custody
            )
        if not candidate_mode and destination.exists():
            if (
                expected_identity_sha256 is None
                or expected_candidate_identity_sha256 is None
            ):
                raise SourceExtensionProducerError(
                    "canonical extension seal already exists; replacement requires "
                    "both --expected-identity-sha256 and "
                    "--expected-candidate-identity-sha256 so publication proves "
                    "the complete compare-and-swap transition before mutation"
                )
            incumbent_receipt = require_source_extension_set_receipt_identity(
                validate_source_extension_set_seal_contents(destination),
                expected_identity_sha256,
            )
            incumbent_seal = incumbent_receipt.seal
            incumbent_identity = incumbent_receipt.identity_payload()
        elif not candidate_mode and expected_identity_sha256 is not None:
            raise SourceExtensionProducerError(
                "--expected-identity-sha256 requires an incumbent canonical seal"
            )
        _require_fresh_build_root(resolved_build_root)
        resolved_build_root.mkdir(parents=True, exist_ok=True)
        build_environment = _ensure_source_build_environment(
            source_root, custody=locked_environment.custody
        )
        meson_driver = _source_meson_driver(source_root, build_environment)
        ninja_driver = _source_ninja_driver(resolved_build_root, build_environment)
        discovered_config_tools = _source_build_config_tools(build_environment)
        if extension_set.use_pkg_config:
            pkg_config_tool = _ensure_meson_pkg_config(
                resolved_build_root, build_environment
            )
            if any(
                tool.name == pkg_config_tool.name for tool in discovered_config_tools
            ):
                raise SourceExtensionProducerError(
                    "upstream build requirements duplicate Molt's pkg-config "
                    "tool authority"
                )
            build_config_tools = tuple(
                sorted(
                    (*discovered_config_tools, pkg_config_tool),
                    key=lambda item: item.name,
                )
            )
        else:
            build_config_tools = discovered_config_tools
        actual_config_tools = tuple(tool.name for tool in build_config_tools)
        if actual_config_tools != extension_set.required_config_tools:
            raise SourceExtensionProducerError(
                "source build config tools differ from registered package-set "
                f"authority: expected {extension_set.required_config_tools!r}, "
                f"got {actual_config_tools!r}"
            )
        transaction_root = Path(
            tempfile.mkdtemp(
                prefix=(
                    f".{destination.name}.attest-"
                    if candidate_mode
                    else f".{destination.name}.produce-"
                ),
                dir=destination.parent,
            )
        )
        if candidate_mode:
            assert candidate_transaction_custody is not None
            begin_source_extension_candidate_transaction(
                transaction_root,
                custody=candidate_transaction_custody,
                package=extension_set.package,
                package_version=extension_set.package_version,
                module_set=extension_set.name,
                cpython=variant.cpython,
                abi_tier=variant.abi_tier,
                target_triple=variant.target_triple,
            )
        publish_root = transaction_root / "publish"
        publish_root.mkdir()
        metadata_root = transaction_root / "target-metadata"
        metadata, metadata_errors = _materialize_source_extension_target_metadata(
            molt_root=compiler_source_root(),
            out_dir=metadata_root,
            target_plan=target_plan,
            python_version=variant.cpython,
            abi_tier=abi_tier,
        )
        if metadata is None or metadata_errors:
            raise SourceExtensionProducerError(
                "failed to materialize source-extension target metadata: "
                + "; ".join(metadata_errors)
            )
        if metadata.target_triple != variant.target_triple:
            raise SourceExtensionProducerError(
                "source-extension target metadata drifted from canonical publication "
                f"variant: expected {variant.target_triple}, got "
                f"{metadata.target_triple}"
            )
        tool_commands = _target_tool_commands(target_plan, metadata.payload)
        config_tool_cross = _materialize_meson_config_tool_cross(
            metadata_root / "build-config-tools.cross",
            build_config_tools,
        )
        meson_cross_files = [metadata.meson_cross]
        if config_tool_cross is not None:
            meson_cross_files.append(config_tool_cross)
        _run_meson_setup(
            source_root=source_root,
            build_root=resolved_build_root,
            meson_cross_files=meson_cross_files,
            meson_native=metadata.meson_native,
            setup_args=extension_set.meson_setup_args,
            driver=meson_driver,
            backend=ninja_driver,
        )
        intro_targets, compile_commands, intro_installed, intro_dependencies = (
            _require_real_meson_metadata(resolved_build_root)
        )
        python_provider = source_extension_python_provider(
            dependencies_path=intro_dependencies,
            runtime=build_environment.custody["python_runtime"],
            variant=variant,
            python_base=sys.base_prefix,
            verify_live=True,
        )
        generated_inputs = _materialize_generated_inputs(
            backend=ninja_driver,
            source_root=source_root,
            build_root=resolved_build_root,
            intro_targets=intro_targets,
            intro_installed=intro_installed,
            extension_set=extension_set,
        )
        location_roots = _producer_location_roots(
            source_root=source_root,
            build_root=resolved_build_root,
            transaction_root=transaction_root,
            metadata_payload=metadata.payload,
            config_tools=build_config_tools,
        )
        staged_metadata, canonical_target_metadata = _stage_build_metadata(
            publish_root=publish_root,
            metadata_root=metadata_root,
            intro_targets=intro_targets,
            compile_commands=compile_commands,
            intro_installed=intro_installed,
            intro_dependencies=intro_dependencies,
            config_tool_cross=config_tool_cross,
            target_metadata_payload=metadata.payload,
            location_roots=location_roots,
        )
        installed_files = _stage_installed_package_files(
            intro_installed=intro_installed,
            source_root=source_root,
            build_root=resolved_build_root,
            package=extension_set.package,
            publish_root=publish_root,
            location_roots=location_roots,
            required_installed_files=extension_set.required_installed_files,
        )
        _preflight_extension_set_plans(
            source_root=source_root,
            build_root=resolved_build_root,
            intro_targets=intro_targets,
            compile_commands=compile_commands,
            extension_set=extension_set,
            python_provider=python_provider,
        )

        produced: list[_ProducedExtension] = []
        for index, spec in enumerate(extension_set.extensions):
            output_root = transaction_root / "builds" / f"{index:02d}-{spec.target}"
            result = _build_extension(
                source_root=source_root,
                build_root=resolved_build_root,
                intro_targets=intro_targets,
                compile_commands=compile_commands,
                output_root=output_root,
                module=spec.module,
                target_name=spec.target,
                python_exports=spec.python_exports,
                capabilities=spec.capabilities,
                provided_capsules=spec.provided_capsules,
                exclude_linked_static_libraries=(spec.exclude_linked_static_libraries),
                target=target,
                target_python=target_python,
                package_version=package_version,
                abi_tier=abi_tier,
                tool_commands=tool_commands,
                backend=ninja_driver,
                python_provider=python_provider,
                inventory=build_environment.inventory,
            )
            result = _stage_extension(
                result,
                publish_root=publish_root,
                location_roots=location_roots,
                plan_metadata=staged_metadata,
            )
            produced.append(result)

        set_manifest = {
            "schema_version": SOURCE_EXTENSION_SET_SCHEMA_VERSION,
            "kind": "molt-source-extension-set",
            "package": extension_set.package,
            "package_version": package_version,
            "name": extension_set.name,
            "seal_name": extension_set.seal_name,
            "cpython": variant.cpython,
            "source_head": _git_head(source_root),
            "submodules": [item.manifest_payload() for item in submodules],
            "target_triple": metadata.target_triple,
            "abi_tier": abi_tier,
            "build_environment": build_environment.manifest_payload(),
            "meson": {
                "driver": meson_driver.manifest_payload(),
                "backend": ninja_driver.manifest_payload(),
                "build_root": "@build",
                "setup_args": list(extension_set.meson_setup_args),
                "intro_targets_sha256": _sha256_file(staged_metadata["intro_targets"]),
                "compile_commands_sha256": _sha256_file(
                    staged_metadata["compile_commands"]
                ),
                "intro_installed_sha256": _sha256_file(
                    staged_metadata["intro_installed"]
                ),
                "intro_dependencies_sha256": _sha256_file(
                    staged_metadata["intro_dependencies"]
                ),
                "config_tool_cross_sha256": (
                    _sha256_file(staged_metadata["config_tool_cross"])
                    if "config_tool_cross" in staged_metadata
                    else None
                ),
                "config_tools": [
                    tool.manifest_payload() for tool in build_config_tools
                ],
                "pkg_config_requirement": (
                    MOLT_PKGCONF_REQUIREMENT if extension_set.use_pkg_config else None
                ),
                "generated_inputs": [
                    path.relative_to(resolved_build_root).as_posix()
                    for path in generated_inputs
                ],
            },
            "target_metadata": canonical_target_metadata,
            "installed_package_files": [
                relative
                for relative in sorted(
                    str(path.relative_to(publish_root)).replace("\\", "/")
                    for path in installed_files
                )
            ],
            "extensions": [
                {
                    "module": spec.module,
                    "target": spec.target,
                    "python_exports": list(spec.python_exports),
                    "capabilities": list(spec.capabilities),
                    "provided_capsules": list(spec.provided_capsules),
                    "exclude_linked_static_libraries": list(
                        spec.exclude_linked_static_libraries
                    ),
                    "artifact_sha256": item.artifact_sha256,
                    "wheel_sha256": item.wheel_sha256,
                    "object_closure_sha256": item.object_closure_sha256,
                }
                for spec, item in zip(extension_set.extensions, produced, strict=True)
            ],
        }
        _require_location_neutral(
            set_manifest,
            authority="source-extension set manifest",
        )
        _atomic_write_json(
            publish_root / "extension_set_manifest.json",
            set_manifest,
            sort_keys=True,
        )
        package_store = transaction_root / "package-store"
        seal = stage_source_package_seal(
            package_store,
            [
                SourcePackageInput(
                    path,
                    path.relative_to(publish_root).as_posix(),
                    _source_package_input_role(path.relative_to(publish_root)),
                )
                for path in sorted(publish_root.rglob("*"))
                if path.is_file()
            ],
        )
        validated_candidate = validate_source_extension_set_candidate_seal(
            seal.root,
            extension_set,
            variant=variant,
            registry=registry,
        )
        seal = validated_candidate.seal
        candidate_identity = validated_candidate.identity_payload()
        if candidate_mode:
            assert resolved_candidate_output is not None
            assert candidate_transaction_custody is not None
            attestation = finalize_source_extension_candidate_attestation(
                transaction_root=transaction_root,
                output=resolved_candidate_output,
                custody=candidate_transaction_custody,
                validated_candidate=validated_candidate,
                extension_set=extension_set,
                variant=variant,
                registry=registry,
            )
            transaction_root = None
            data = {
                "package": extension_set.package,
                "module_set": extension_set.name,
                "root": str(attestation.root),
                "report": str(attestation.report_path),
                "candidate_seal_root": str(attestation.seal.root),
                "candidate_seal_sha256": attestation.seal.seal_sha256,
                "identity_sha256": attestation.canonical_identity["canonical_sha256"],
                "registered_identity_sha256": (attestation.registered_identity_sha256),
                "publication_performed": False,
                "modules": [item.module for item in produced],
                "target": metadata.target_triple,
                "abi_tier": abi_tier,
            }
            if json_output:
                _emit_json(
                    _json_payload(
                        "extension-attest-set-candidate",
                        "ok",
                        data=data,
                    ),
                    json_output=True,
                )
            else:
                print(f"Validated detached extension-set candidate: {attestation.root}")
                print(
                    "Required registry identity: "
                    f"{attestation.canonical_identity['canonical_sha256']}"
                )
                print(f"Attestation: {attestation.report_path}")
                print("Publication performed: no")
            return 0
        assert registered_candidate_identity_sha256 is not None
        if (
            candidate_identity["canonical_sha256"]
            != registered_candidate_identity_sha256
        ):
            evidence_path = transaction_root / "identity-comparison.json"
            comparison = {
                "schema_version": 1,
                "kind": "source-extension-candidate-identity",
                "expected_candidate_identity_sha256": (
                    registered_candidate_identity_sha256
                ),
                "candidate_seal_sha256": seal.seal_sha256,
                "candidate_identity": candidate_identity,
                "reproduced": False,
            }
            _atomic_write_json(evidence_path, comparison, sort_keys=True, indent=2)
            raise SourceExtensionProducerError(
                "candidate extension seal does not match the registered canonical "
                f"identity {registered_candidate_identity_sha256}; incumbent "
                f"preserved and comparison evidence written to {evidence_path}"
            )
        if expected_identity_sha256 is not None:
            assert incumbent_identity is not None
            assert incumbent_seal is not None
            assert expected_candidate_identity_sha256 is not None
            assert publication_custody is not None
            comparison = _source_extension_reproduction_comparison(
                expected_incumbent_sha256=expected_identity_sha256,
                expected_candidate_sha256=registered_candidate_identity_sha256,
                incumbent_seal_sha256=incumbent_seal.seal_sha256,
                incumbent_identity=incumbent_identity,
                candidate_seal_sha256=seal.seal_sha256,
                candidate_identity=candidate_identity,
            )
            evidence_path = transaction_root / "identity-comparison.json"
            _atomic_write_json(evidence_path, comparison, sort_keys=True, indent=2)
            if not comparison["reproduced"]:
                raise SourceExtensionProducerError(
                    "candidate extension seal does not reproduce expected canonical "
                    f"identity {registered_candidate_identity_sha256}; incumbent preserved and "
                    f"comparison evidence written to {evidence_path}"
                )
            publication = publish_source_extension_candidate(
                custody=publication_custody,
                destination=destination,
                candidate_receipt=validated_candidate,
                transaction_root=transaction_root,
                expected_incumbent_seal_sha256=incumbent_seal.seal_sha256,
                expected_incumbent_identity_sha256=expected_identity_sha256,
                expected_candidate_identity_sha256=(
                    registered_candidate_identity_sha256
                ),
            )
            published_receipt = rebind_source_extension_set_receipt(
                validated_candidate,
                verify_source_package_seal(
                    destination, expected_sha256=seal.seal_sha256
                ),
            )
            published_seal = published_receipt.seal
            data = {
                "package": extension_set.package,
                "module_set": extension_set.name,
                "root": str(destination),
                "module_root": str(published_seal.payload_root),
                "seal_sha256": published_seal.seal_sha256,
                "candidate_seal_sha256": seal.seal_sha256,
                "identity_sha256": registered_candidate_identity_sha256,
                "reproduced": True,
                "no_op": publication["no_op"],
                "upgraded": publication["upgraded"],
                "modules": [item.module for item in produced],
                "target": metadata.target_triple,
                "abi_tier": abi_tier,
            }
            action = "without replacement" if publication["no_op"] else "by CAS upgrade"
            return _complete_producer_publication(
                transaction_root,
                custody=publication_custody,
                command=command,
                data=data,
                json_output=json_output,
                messages=(
                    f"Reproduced extension set {action}: {destination}",
                    f"Canonical identity: {registered_candidate_identity_sha256}",
                ),
            )
        if destination.exists():
            raise SourceExtensionProducerError(
                "internal publication error: incumbent identity guard did not "
                "terminate existing-destination production as a verified no-op"
            )
        commit = prepare_source_package_seal_commit(
            package_store,
            seal,
            destination,
        )
        committed = commit_source_package_seal(commit)
        published_seal = rebind_source_extension_set_receipt(
            validated_candidate,
            verify_source_package_seal(
                committed.destination,
                expected_sha256=seal.seal_sha256,
            ),
        ).seal
        data = {
            "package": extension_set.package,
            "module_set": extension_set.name,
            "root": str(destination),
            "module_root": str(published_seal.payload_root),
            "seal_sha256": published_seal.seal_sha256,
            "modules": [item.module for item in produced],
            "installed_package_file_count": len(installed_files),
            "target": metadata.target_triple,
            "abi_tier": abi_tier,
        }
        assert publication_custody is not None
        return _complete_producer_publication(
            transaction_root,
            custody=publication_custody,
            command=command,
            data=data,
            json_output=json_output,
            messages=(
                f"Published extension set: {destination}",
                "Modules: " + ", ".join(data["modules"]),
            ),
        )
    except (
        OSError,
        SourceExtensionProducerError,
        SourcePackageSealError,
        SourcePackageSealVerificationError,
        RuntimeError,
        ValueError,
    ) as exc:
        detail = str(exc)
        if isinstance(exc, RetirementError) and exc.source_path == transaction_root:
            # The old name no longer carries our transaction custody. A new
            # live generation there is not failure evidence or cleanup authority.
            transaction_root = None
        if transaction_root is not None and transaction_root.exists():
            detail += f"; preserved producer transaction: {transaction_root}"
        if (
            candidate_transaction_custody is not None
            and transaction_root is not None
            and transaction_root.exists()
        ):
            try:
                fail_source_extension_candidate_transaction(
                    transaction_root,
                    custody=candidate_transaction_custody,
                    error=str(exc),
                )
            except (OSError, RuntimeError, ValueError) as recording_error:
                detail += f"; failure evidence could not be recorded: {recording_error}"
        elif transaction_root is not None and transaction_root.exists():
            try:
                write_exact(
                    transaction_root / "producer-failure.json",
                    {
                        "schema_version": 1,
                        "command": command,
                        "error": str(exc),
                        "transaction_root": str(transaction_root),
                    },
                )
            except (OSError, ValueError) as recording_error:
                detail += f"; failure evidence could not be recorded: {recording_error}"
        return _fail(detail, json_output, command=f"extension-{command}")
    finally:
        if producer_lock is not None:
            _release_file_lock(producer_lock)


def attest_source_extension_set_candidate(
    *,
    package: str,
    package_version: str,
    module_set: str,
    python_version: str,
    source: str,
    build_root: str,
    output: str,
    target: str,
    abi_tier: str = "cpython-abi",
    json_output: bool = False,
    prepared: bool = False,
) -> int:
    """Build and validate a detached candidate without publication custody."""

    return _build_source_extension_set(
        package=package,
        package_version=package_version,
        module_set=module_set,
        python_version=python_version,
        source=source,
        build_root=build_root,
        target=target,
        abi_tier=abi_tier,
        candidate_output=output,
        json_output=json_output,
        prepared=prepared,
    )


def _complete_producer_publication(
    transaction_root: Path,
    *,
    custody: SourceExtensionPublicationCustody,
    command: str,
    data: Mapping[str, Any],
    messages: tuple[str, ...],
    json_output: bool,
) -> int:
    """One public producer result boundary: publication AND cleanup outcome."""
    outcome = dict(data) | {"publication_committed": True}
    try:
        complete_source_extension_publication_transaction(
            transaction_root, custody=custody
        )
    except (OSError, ValueError) as exc:
        outcome["cleanup_complete"] = False
        outcome["transaction_root"] = str(transaction_root)
        if isinstance(exc, RetirementError):
            outcome["namespace_retirement_committed"] = (
                exc.source_path == transaction_root
            )
            outcome["retired_path"] = str(exc.retired_path)
            outcome["retirement_phase"] = exc.phase
        return _fail(
            f"publication committed at {custody.destination}; "
            f"producer transaction cleanup failed: {exc}",
            json_output,
            command=f"extension-{command}",
            data=outcome,
        )
    outcome["cleanup_complete"] = True
    if json_output:
        _emit_json(
            _json_payload(f"extension-{command}", "ok", data=outcome),
            json_output=True,
        )
    else:
        for message in messages:
            print(message)
    return 0


def produce_source_extension_set(
    *,
    package: str,
    package_version: str,
    module_set: str,
    python_version: str,
    source: str,
    build_root: str,
    target: str = "wasm",
    abi_tier: str = "cpython-abi",
    expected_identity_sha256: str | None = None,
    expected_candidate_identity_sha256: str | None = None,
    json_output: bool = False,
    prepared: bool = False,
) -> int:
    """Reproduce and publish a variant whose exact identity is registered."""

    return _build_source_extension_set(
        package=package,
        package_version=package_version,
        module_set=module_set,
        python_version=python_version,
        source=source,
        build_root=build_root,
        target=target,
        abi_tier=abi_tier,
        expected_identity_sha256=expected_identity_sha256,
        expected_candidate_identity_sha256=expected_candidate_identity_sha256,
        json_output=json_output,
        prepared=prepared,
    )
