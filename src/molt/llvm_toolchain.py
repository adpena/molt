from __future__ import annotations

from molt.typed_cache import typed_cache

from collections.abc import Callable

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
import platform
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tempfile
import tomllib
from dataclasses import asdict, dataclass, field
from collections.abc import Mapping, MutableMapping
from typing import TYPE_CHECKING, Any, Literal

from molt.llvm_link_plan import (
    LLVM_NATIVE_LINK_PLAN_ENV,
    LlvmNativeLinkPlan,
    select_native_llvm_link_plan,
)
from molt.default_paths import (
    SDK_DIRNAME,
    expand_user_path,
    explicit_wasi_sdk_prefix,
    llvm_prefix_environment_name,
    resolve_environment_path,
)
from molt.process_environment import ProcessEnvironment, ProcessEnvironmentBuilder
from molt.flag_strings import FlagStringRule

from molt.source_root import compiler_source_root, source_file_revision
from molt.file_hashing import content_change_time_ns
from molt.file_publication import staged_file_path
from molt.exact_json import canonical_json_sha256, capture_exact
from molt.llvm_linker_roles import (
    executable_entrypoint_name,
    executable_selects_linker_role,
    host_llvm_linker_role,
    is_llvm_linker_role,
    lexical_executable_path,
)
from molt.release_matrix import REQUIRED_WASI_SDK_HOST_IDS, wasi_sdk_host_id
from molt.wasi_sdk_identity import (
    INSTALL_RECEIPT_FILENAME,
    SDK_CARGO_TARGETS,
    SDK_CARGO_TOOLS,
    WASI_C_ABI_PLAN_ENV,
    WasiCAbiProjection,
    WasiSdkIdentityError,
    executable_filename,
    is_wasi_sdk_llvm_version,
    is_wasi_sdk_version,
    load_wasi_sdk_install_receipt,
    validate_wasi_sdk_selection,
    wasi_sdk_receipt_facts,
    wasi_sdk_tree_identity,
)
from molt.toolchain_identity import (
    StableRegularFileIdentity,
    find_executable,
    stable_regular_file_identity,
    verify_stable_regular_file_identity,
)
from molt.toolchain_facts import ProbeTool, capture_probe_tool

if TYPE_CHECKING:
    from molt.cargo_resource_selection import CargoResourceRoot


class LlvmToolchainConfigError(RuntimeError):
    """Raised when Cargo's LLVM feature pin cannot be resolved uniquely."""


@dataclass(frozen=True)
class LlvmBackendPin:
    major: int
    minor: int
    inkwell_feature: str
    inkwell_manifest: str
    llvm_sys_version: str | None
    # The release the pinning checkout's own manifest selects for this pin,
    # resolved from that checkout, never from the running code's tree.
    default_release: str

    @property
    def env_var(self) -> str:
        return llvm_sys_prefix_env_var(self.major, self.minor)


class LlvmManagedToolchainMissingError(LlvmToolchainConfigError):
    """The selected managed LLVM release has not been provisioned."""

    def __init__(self, prefix: Path, pin: LlvmBackendPin) -> None:
        self.prefix = prefix
        super().__init__(
            f"managed LLVM {pin.default_release} is not provisioned at {prefix}; "
            f"run {llvm_bootstrap_command(pin)}"
        )


@dataclass(frozen=True)
class LlvmHostArchitecture:
    id: str
    aliases: tuple[str, ...]
    llvm_target: str
    rust_cfg: str
    inkwell_feature: str
    cranelift_feature: str | None = None
    cranelift_architecture: str | None = None
    windows_component: str | None = None
    windows_target_arch: str | None = None
    windows_host_arch: str | None = None


@dataclass(frozen=True)
class LlvmArchitectureContract:
    schema_version: int
    required_projects: tuple[str, ...]
    required_targets: tuple[str, ...]
    architectures: tuple[LlvmHostArchitecture, ...]
    digest: str


@dataclass(frozen=True)
class LlvmManagedPaths:
    root: Path
    prefix: Path
    archive: Path
    source_root: Path
    build_dir: Path


@dataclass(frozen=True)
class LlvmToolchainDiscovery:
    """The executable and prefix identity reported by one LLVM installation.

    Package managers are allowed to install a versioned ``llvm-config`` outside
    the SDK prefix (Debian/Ubuntu use ``/usr/bin/llvm-config-<major>`` for an
    SDK rooted at ``/usr/lib/llvm-<major>``).  Keeping both paths is therefore
    part of the toolchain identity; deriving one from the other is incorrect.
    """

    prefix: Path
    llvm_config: Path
    version: str
    source: str


@dataclass(frozen=True)
class LlvmRelease:
    version: str
    url: str
    size: int
    source_sha256: str
    provenance_url: str
    minimum_cmake: str
    record_sha256: str


@dataclass(frozen=True)
class LlvmDebianInstaller:
    url: str
    sha256: str
    provenance_url: str


@dataclass(frozen=True)
class WasiSdkHostAsset:
    id: str
    sdk_version: str
    llvm_version: str
    url: str
    size: int
    sha256: str
    archive_root: str
    provenance_url: str
    record_sha256: str


@dataclass(frozen=True)
class WasiSdkRelease:
    archive_version: str
    sdk_version: str
    llvm_version: str
    provenance_url: str
    targets: tuple[WasiSdkHostAsset, ...]
    record_sha256: str


@dataclass(frozen=True)
class LlvmReleaseManifest:
    schema_version: int
    default_release: str
    canonical_build_type: str
    debian_installer: LlvmDebianInstaller
    wasi_sdk: WasiSdkRelease
    releases: tuple[LlvmRelease, ...]
    digest: str


@dataclass(frozen=True, slots=True)
class LlvmSdkLinkProbe:
    """The exact SDK command and caller environment, required before a source build."""

    prefix: Path
    driver: ProbeTool
    linker: ProbeTool
    closure: tuple[str, ...]
    environment: ProcessEnvironment = field(repr=False)

    def run(self) -> None:
        with (
            self.driver.fenced(label="LLVM SDK probe driver") as driver,
            self.linker.fenced(label="LLVM SDK probe linker") as linker,
        ):
            _compile_link_probe(
                self.prefix, driver, linker, self.closure, environ=self.environment
            )


@dataclass(frozen=True)
class LlvmPrefixVerification:
    prefix: Path
    llvm_config: Path
    version: str
    host_target: str
    targets: tuple[str, ...]
    assets: tuple[str, ...]
    tool_versions: tuple["LlvmToolVersionFact", ...]
    library_facts: tuple["LlvmLibraryFact", ...]
    content_facts: tuple["LlvmContentFact", ...]
    content_digest: str | None
    link_closure: tuple[str, ...]
    link_probe: tuple[str, ...]
    release: LlvmRelease | None
    deferred_link_probe: LlvmSdkLinkProbe | None = None


@dataclass(frozen=True)
class WasiSdkInstallation:
    """One provisioned SDK whose receipt names this host's exact asset."""

    prefix: Path
    sdk: Path
    asset: WasiSdkHostAsset
    tree_sha256: str
    sysroot: Path
    wasm_ld: Path
    llvm_nm: Path
    facts: Mapping[str, Any]

    def tool_fact(self, role: str) -> Mapping[str, Any]:
        return self.facts["tools"][role]

    def tool_content_identity(self, role: str) -> dict[str, object]:
        fact = self.tool_fact(role)
        return {"size": fact["size"], "sha256": fact["sha256"]}


@dataclass(frozen=True)
class WasmCiToolchainVerification:
    installation: WasiSdkInstallation
    wasm_ld_fact: "LlvmToolVersionFact"
    llvm_nm_fact: "LlvmToolVersionFact"
    sdk_version: str
    llvm_version: str
    sysroot_assets: tuple[str, ...]


@dataclass(frozen=True)
class WasmLlvmNmVerification[Identity: StableRegularFileIdentity | WasiSdkInstallation]:
    path: Path
    fact: "LlvmToolVersionFact"
    executable_identity: Identity


@dataclass(frozen=True)
class LlvmToolVersionFact:
    role: str
    path: str
    version: str
    size: int
    sha256: str


@dataclass(frozen=True)
class LlvmLibraryFact:
    path: str
    size: int
    mtime_ns: int


@dataclass(frozen=True)
class LlvmContentFact:
    path: str
    size: int
    mtime_ns: int
    change_ns: int | None
    sha256: str


LLVM_ATTESTATION_SCHEMA = "molt.llvm-toolchain.v7"
LLVM_ATTESTATION_FILENAME = ".molt-llvm-toolchain.json"


def llvm_architecture_contract_path(root: Path) -> Path:
    return root.resolve() / "config" / "llvm_toolchain_arches.toml"


def llvm_release_manifest_path(root: Path | None = None) -> Path:
    resolved_root = root.resolve() if root is not None else compiler_source_root()
    return resolved_root / "config" / "llvm_toolchain_releases.toml"


@typed_cache(maxsize=8)
def _load_llvm_releases_cached(
    path_text: str, _revision: tuple[int, int, int]
) -> LlvmReleaseManifest:
    path = Path(path_text)
    try:
        raw = path.read_bytes()
        payload = tomllib.loads(raw.decode("utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as exc:
        raise LlvmToolchainConfigError(
            f"invalid LLVM release manifest {path}: {exc}"
        ) from exc
    if payload.get("schema_version") != 4:
        raise LlvmToolchainConfigError(
            f"unsupported LLVM release manifest schema at {path}"
        )
    default = payload.get("default_release")
    canonical_build_type = payload.get("canonical_build_type")
    debian_installer = payload.get("debian_installer")
    wasi_sdk = payload.get("wasi_sdk")
    rows = payload.get("releases")
    if (
        not isinstance(default, str)
        or canonical_build_type not in {"Release", "RelWithDebInfo", "Debug"}
        or not isinstance(debian_installer, dict)
        or not isinstance(wasi_sdk, dict)
        or not isinstance(rows, dict)
    ):
        raise LlvmToolchainConfigError(f"incomplete LLVM release manifest: {path}")
    installer_url = debian_installer.get("url")
    installer_sha256 = debian_installer.get("sha256")
    installer_provenance_url = debian_installer.get("provenance_url")
    installer_source = (
        re.fullmatch(
            r"https://raw\.githubusercontent\.com/"
            r"opencollab/llvm-jenkins\.debian\.net/"
            r"(?P<commit>[0-9a-f]{40})/llvm\.sh",
            installer_url,
        )
        if isinstance(installer_url, str)
        else None
    )
    if (
        installer_source is None
        or not isinstance(installer_sha256, str)
        or re.fullmatch(r"[0-9a-f]{64}", installer_sha256) is None
        or not isinstance(installer_provenance_url, str)
        or installer_provenance_url
        != (
            "https://github.com/opencollab/llvm-jenkins.debian.net/commit/"
            f"{installer_source.group('commit')}"
        )
    ):
        raise LlvmToolchainConfigError(
            f"invalid Debian LLVM installer identity in {path}: the installer "
            "must be pinned at a commit-addressed raw GitHub URL, never a "
            "mutable download path"
        )
    wasi_sdk_release = _load_wasi_sdk_release(wasi_sdk, path)
    releases: list[LlvmRelease] = []
    for version, row in rows.items():
        if not isinstance(version, str) or not isinstance(row, dict):
            raise LlvmToolchainConfigError(f"invalid LLVM release row in {path}")
        required = (
            "url",
            "size",
            "source_sha256",
            "provenance_url",
            "minimum_cmake",
        )
        if any(name not in row for name in required):
            raise LlvmToolchainConfigError(
                f"LLVM release {version} is incomplete in {path}"
            )
        url = row["url"]
        size = row["size"]
        source_sha256 = row["source_sha256"]
        provenance_url = row["provenance_url"]
        minimum_cmake = row["minimum_cmake"]
        if (
            re.fullmatch(r"\d+\.\d+\.\d+", version) is None
            or not isinstance(url, str)
            or not url.startswith("https://")
            or not isinstance(size, int)
            or size <= 0
            or not isinstance(source_sha256, str)
            or not re.fullmatch(r"[0-9a-f]{64}", source_sha256)
            or not isinstance(provenance_url, str)
            or not provenance_url.startswith("https://")
            or not isinstance(minimum_cmake, str)
            or re.fullmatch(r"\d+\.\d+\.\d+", minimum_cmake) is None
        ):
            raise LlvmToolchainConfigError(
                f"LLVM release {version} has invalid identity fields in {path}"
            )
        record = {
            "version": version,
            "url": url,
            "size": size,
            "source_sha256": source_sha256,
            "provenance_url": provenance_url,
            "minimum_cmake": minimum_cmake,
        }
        record_sha256 = hashlib.sha256(
            json.dumps(record, sort_keys=True, separators=(",", ":")).encode("utf-8")
        ).hexdigest()
        releases.append(
            LlvmRelease(
                version=version,
                url=url,
                size=size,
                source_sha256=source_sha256,
                provenance_url=provenance_url,
                minimum_cmake=minimum_cmake,
                record_sha256=record_sha256,
            )
        )
    if default not in {release.version for release in releases}:
        raise LlvmToolchainConfigError(
            f"default LLVM release {default!r} is not declared in {path}"
        )
    return LlvmReleaseManifest(
        schema_version=4,
        default_release=default,
        canonical_build_type=str(canonical_build_type),
        debian_installer=LlvmDebianInstaller(
            url=installer_url,
            sha256=installer_sha256,
            provenance_url=installer_provenance_url,
        ),
        wasi_sdk=wasi_sdk_release,
        releases=tuple(sorted(releases, key=lambda release: release.version)),
        digest=hashlib.sha256(raw).hexdigest(),
    )


def _load_wasi_sdk_release(table: dict[str, Any], path: Path) -> WasiSdkRelease:
    """Admit one wasi-sdk release whose host assets cover every shipped host.

    Every asset must be a download of the release named by ``provenance_url``,
    so the digest pins and their provenance stay one legible fact.
    """

    if set(table) != {
        "archive_version",
        "sdk_version",
        "llvm_version",
        "provenance_url",
        "targets",
    }:
        raise LlvmToolchainConfigError(f"WASI SDK release keys are not exact in {path}")
    archive_version = table["archive_version"]
    sdk_version = table["sdk_version"]
    llvm_version = table["llvm_version"]
    provenance_url = table["provenance_url"]
    targets = table["targets"]
    provenance = (
        re.fullmatch(
            r"https://api\.github\.com/repos/WebAssembly/wasi-sdk/releases/tags/"
            r"(?P<tag>wasi-sdk-(?P<major>\d+))",
            provenance_url,
        )
        if isinstance(provenance_url, str)
        else None
    )
    if (
        not isinstance(archive_version, str)
        or re.fullmatch(r"\d+\.\d+", archive_version) is None
        or not is_wasi_sdk_version(sdk_version)
        or not (
            sdk_version == archive_version
            or sdk_version.startswith(f"{archive_version}+")
        )
        or not is_wasi_sdk_llvm_version(llvm_version)
        or provenance is None
        or archive_version.split(".", 1)[0] != provenance.group("major")
        or not isinstance(targets, dict)
    ):
        raise LlvmToolchainConfigError(f"invalid WASI SDK release identity in {path}")
    if set(targets) != REQUIRED_WASI_SDK_HOST_IDS:
        raise LlvmToolchainConfigError(
            "WASI SDK targets differ from the complete shipped release matrix in "
            f"{path}: expected {sorted(REQUIRED_WASI_SDK_HOST_IDS)}, "
            f"found {sorted(targets)}"
        )
    download_base = (
        "https://github.com/WebAssembly/wasi-sdk/releases/download/"
        f"{provenance.group('tag')}/"
    )
    assets: list[WasiSdkHostAsset] = []
    asset_records: list[dict[str, object]] = []
    for target_id, target in sorted(targets.items()):
        if not isinstance(target, dict) or set(target) != {
            "url",
            "size",
            "sha256",
            "archive_root",
        }:
            raise LlvmToolchainConfigError(
                f"WASI SDK target {target_id} keys are not exact in {path}"
            )
        url = target["url"]
        size = target["size"]
        sha256 = target["sha256"]
        archive_root = target["archive_root"]
        host_os, host_arch = target_id.split("-", 1)
        archive_arch = "arm64" if host_arch == "aarch64" else host_arch
        if (
            not isinstance(archive_root, str)
            or archive_root != f"wasi-sdk-{archive_version}-{archive_arch}-{host_os}"
            or url != f"{download_base}{archive_root}.tar.gz"
            or type(size) is not int
            or size <= 0
            or not isinstance(sha256, str)
            or re.fullmatch(r"[0-9a-f]{64}", sha256) is None
        ):
            raise LlvmToolchainConfigError(
                f"WASI SDK target {target_id} identity is invalid in {path}"
            )
        record: dict[str, object] = {
            "id": target_id,
            "sdk_version": sdk_version,
            "llvm_version": llvm_version,
            "url": url,
            "size": size,
            "sha256": sha256,
            "archive_root": archive_root,
            "provenance_url": provenance_url,
        }
        asset_records.append(record)
        assets.append(
            WasiSdkHostAsset(
                id=target_id,
                sdk_version=sdk_version,
                llvm_version=llvm_version,
                url=url,
                size=size,
                sha256=sha256,
                archive_root=archive_root,
                provenance_url=provenance_url,
                record_sha256=canonical_json_sha256(record),
            )
        )
    return WasiSdkRelease(
        archive_version=archive_version,
        sdk_version=sdk_version,
        llvm_version=llvm_version,
        provenance_url=provenance_url,
        targets=tuple(assets),
        record_sha256=canonical_json_sha256(
            {
                "archive_version": archive_version,
                "sdk_version": sdk_version,
                "llvm_version": llvm_version,
                "provenance_url": provenance_url,
                "targets": asset_records,
            }
        ),
    )


def load_llvm_releases(root: Path | None = None) -> LlvmReleaseManifest:
    path = llvm_release_manifest_path(root)
    return _load_llvm_releases_cached(str(path), source_file_revision(path))


def llvm_release(version: str, root: Path | None = None) -> LlvmRelease | None:
    manifest = load_llvm_releases(root)
    return next(
        (release for release in manifest.releases if release.version == version), None
    )


def canonical_llvm_build_type(root: Path | None = None) -> str:
    return load_llvm_releases(root).canonical_build_type


@typed_cache(maxsize=8)
def _load_llvm_architecture_contract_cached(
    path_text: str, _revision: tuple[int, int, int]
) -> LlvmArchitectureContract:
    path = Path(path_text)
    raw = path.read_bytes()
    try:
        payload = tomllib.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, tomllib.TOMLDecodeError) as exc:
        raise LlvmToolchainConfigError(
            f"invalid LLVM architecture contract {path}: {exc}"
        ) from exc
    schema_version = payload.get("schema_version")
    projects = payload.get("required_projects")
    targets = payload.get("required_targets")
    rows = payload.get("architectures")
    if schema_version != 1:
        raise LlvmToolchainConfigError(
            f"unsupported LLVM architecture contract schema {schema_version!r}: {path}"
        )
    if not isinstance(projects, list) or not all(
        isinstance(item, str) for item in projects
    ):
        raise LlvmToolchainConfigError(
            f"required_projects must be a string list: {path}"
        )
    if not isinstance(targets, list) or not all(
        isinstance(item, str) for item in targets
    ):
        raise LlvmToolchainConfigError(
            f"required_targets must be a string list: {path}"
        )
    if not isinstance(rows, list):
        raise LlvmToolchainConfigError(
            f"architectures must be an array of tables: {path}"
        )
    architectures: list[LlvmHostArchitecture] = []
    seen_aliases: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise LlvmToolchainConfigError(f"architecture row must be a table: {path}")
        required = ("id", "aliases", "llvm_target", "rust_cfg", "inkwell_feature")
        if any(name not in row for name in required):
            raise LlvmToolchainConfigError(f"architecture row is incomplete: {row!r}")
        aliases = row["aliases"]
        if (
            not isinstance(aliases, list)
            or not aliases
            or not all(isinstance(alias, str) for alias in aliases)
        ):
            raise LlvmToolchainConfigError(f"architecture aliases are invalid: {row!r}")
        normalized_aliases = tuple(alias.lower().replace("_", "-") for alias in aliases)
        duplicates = seen_aliases.intersection(normalized_aliases)
        if duplicates:
            raise LlvmToolchainConfigError(
                f"duplicate LLVM architecture aliases {sorted(duplicates)}: {path}"
            )
        seen_aliases.update(normalized_aliases)
        cranelift_feature = row.get("cranelift_feature")
        cranelift_architecture = row.get("cranelift_architecture")
        if bool(cranelift_feature) != bool(cranelift_architecture):
            raise LlvmToolchainConfigError(
                "Cranelift feature and Architecture arm must be declared together: "
                f"{row!r}"
            )
        architectures.append(
            LlvmHostArchitecture(
                id=str(row["id"]),
                aliases=normalized_aliases,
                llvm_target=str(row["llvm_target"]),
                rust_cfg=str(row["rust_cfg"]),
                inkwell_feature=str(row["inkwell_feature"]),
                cranelift_feature=(
                    str(cranelift_feature) if cranelift_feature else None
                ),
                cranelift_architecture=(
                    str(cranelift_architecture) if cranelift_architecture else None
                ),
                windows_component=(
                    str(row["windows_component"])
                    if row.get("windows_component")
                    else None
                ),
                windows_target_arch=(
                    str(row["windows_target_arch"])
                    if row.get("windows_target_arch")
                    else None
                ),
                windows_host_arch=(
                    str(row["windows_host_arch"])
                    if row.get("windows_host_arch")
                    else None
                ),
            )
        )
    return LlvmArchitectureContract(
        schema_version=1,
        required_projects=tuple(projects),
        required_targets=tuple(targets),
        architectures=tuple(architectures),
        digest=hashlib.sha256(raw).hexdigest(),
    )


def load_llvm_architecture_contract(root: Path) -> LlvmArchitectureContract:
    path = llvm_architecture_contract_path(root)
    return _load_llvm_architecture_contract_cached(
        str(path), source_file_revision(path)
    )


def llvm_host_architecture(
    root: Path,
    machine: str,
) -> LlvmHostArchitecture | None:
    normalized = machine.lower().replace("_", "-")
    contract = load_llvm_architecture_contract(root)
    return next(
        (row for row in contract.architectures if normalized in row.aliases),
        None,
    )


def required_llvm_targets_for_host(
    root: Path, machine: str | None = None
) -> tuple[str, ...]:
    raw_machine = machine or platform.machine()
    host = llvm_host_architecture(root, raw_machine)
    if host is None:
        raise LlvmToolchainConfigError(
            f"unsupported LLVM host architecture {raw_machine!r}; add it to "
            f"{llvm_architecture_contract_path(root)} with its Cargo mapping"
        )
    contract = load_llvm_architecture_contract(root)
    return tuple(dict.fromkeys((host.llvm_target, *contract.required_targets)))


def wasi_sdk_host_asset(
    root: Path,
    *,
    system: str | None = None,
    machine: str | None = None,
) -> WasiSdkHostAsset:
    """Select the one manifest wasi-sdk asset that runs on this host."""

    system_name = system or platform.system()
    raw_machine = machine or platform.machine()
    platform_id = {
        "Linux": "linux",
        "Darwin": "macos",
        "Windows": "windows",
    }.get(system_name)
    architecture = llvm_host_architecture(root, raw_machine)
    if platform_id is None or architecture is None:
        raise LlvmToolchainConfigError(
            "unsupported WASI SDK host coordinate: "
            f"system={system_name!r} machine={raw_machine!r}"
        )
    host_id = wasi_sdk_host_id(platform_id, architecture.id)
    release = load_llvm_releases(root).wasi_sdk
    asset = next((item for item in release.targets if item.id == host_id), None)
    if asset is None:
        raise LlvmToolchainConfigError(
            f"WASI SDK manifest has no host asset for {host_id}; shipped hosts are "
            f"{sorted(item.id for item in release.targets)}"
        )
    return asset


def wasi_sdk_install_prefix(toolchain_root: Path, asset: WasiSdkHostAsset) -> Path:
    """Return the identity-addressed prefix; a new pin never reuses a tree."""

    from molt.dx import TOOLCHAINS_DIRNAME

    return (
        Path(toolchain_root)
        / TOOLCHAINS_DIRNAME
        / f"{asset.archive_root}-{asset.record_sha256[:16]}"
    )


def provisioned_wasi_sdk_prefix(
    root: Path,
    *,
    environ: Mapping[str, str] | None = None,
    cwd: Path | None = None,
) -> Path:
    """Locate this host's SDK in selected tool state without provisioning it."""

    from molt.dx import DxConfigError, canonical_toolchain_root

    environment = ProcessEnvironment(os.environ if environ is None else environ)
    try:
        toolchain_root = canonical_toolchain_root(
            root, environment, require_exists=False, cwd=cwd
        )
    except (DxConfigError, OSError, ValueError) as exc:
        raise LlvmToolchainConfigError(
            f"WASI SDK toolchain custody is unresolved: {exc}"
        ) from exc
    return wasi_sdk_install_prefix(toolchain_root, wasi_sdk_host_asset(root))


def load_wasi_sdk_installation(
    root: Path,
    prefix: Path,
    *,
    verify_tree: bool,
) -> WasiSdkInstallation:
    """Admit one provisioned SDK for this host's exact manifest asset.

    Ordinary readers trust the provisioner's append-only generation receipt.
    Explicit verification captures the tree once and checks every finite fact.
    """

    from molt.checkout_state import toolchain_state_use

    lexical = prefix.expanduser().absolute()
    with toolchain_state_use((lexical,)):
        expected = wasi_sdk_host_asset(root)
        if lexical.name != wasi_sdk_install_prefix(lexical, expected).name:
            raise LlvmToolchainConfigError(
                f"WASI SDK installation {lexical} is not the identity-addressed prefix "
                f"for host asset {expected.id}"
            )
        if not lexical.is_dir() or lexical.is_symlink() or lexical.is_junction():
            raise LlvmToolchainConfigError(
                f"WASI SDK installation is not a real directory: {lexical}; provision "
                f"it with {sys.executable} tools/provision_wasi_sdk.py"
            )
        installed = lexical.resolve(strict=True)
        sdk = installed / SDK_DIRNAME
        if not sdk.is_dir() or sdk.is_symlink() or sdk.is_junction():
            raise LlvmToolchainConfigError(
                f"WASI SDK root is not a real directory: {sdk}"
            )
        try:
            receipt = load_wasi_sdk_install_receipt(installed)
            tree = wasi_sdk_tree_identity(sdk) if verify_tree else None
        except WasiSdkIdentityError as exc:
            raise LlvmToolchainConfigError(str(exc)) from exc
        if receipt["asset"] != asdict(expected):
            raise LlvmToolchainConfigError(
                f"WASI SDK provision receipt differs from the exact host asset: {installed}"
            )
        if tree is not None and (
            receipt["tree"] != tree.as_record()
            or receipt["facts"] != wasi_sdk_receipt_facts(asdict(expected), tree)
        ):
            raise LlvmToolchainConfigError(
                f"WASI SDK filesystem tree differs from its provisioned identity: {sdk}"
            )
        wasm_ld_name = executable_filename("wasm-ld", expected.id)
        wasm_ld = sdk / "bin" / wasm_ld_name
        llvm_nm = sdk / "bin" / executable_filename("llvm-nm", expected.id)
        sysroot_root = sdk / "share" / "wasi-sysroot"
        sysroot = sysroot_root
        from molt.checkout_state import record_toolchain_use

        record_toolchain_use(installed)
        return WasiSdkInstallation(
            prefix=installed,
            sdk=sdk,
            asset=expected,
            tree_sha256=str(receipt["tree"]["sha256"]),
            sysroot=sysroot,
            wasm_ld=wasm_ld,
            llvm_nm=llvm_nm,
            facts=receipt["facts"],
        )


def selected_wasi_sdk_prefix(
    root: Path,
    *,
    environ: Mapping[str, str] | None = None,
    cwd: Path | None = None,
) -> Path:
    """Return the SDK prefix an environment selects; never install one.

    `WASI_SDK_PATH` or `WASI_SDK_PREFIX` selects an SDK explicitly (either the
    install prefix or its `sdk` directory); otherwise this host's provisioned
    prefix under checkout custody is selected. Admission is separate.
    """

    environment = ProcessEnvironment(os.environ if environ is None else environ)
    explicit = explicit_wasi_sdk_prefix(environment, cwd=cwd)
    if explicit is not None:
        return explicit
    return provisioned_wasi_sdk_prefix(root, environ=environment, cwd=cwd)


def selected_wasi_sdk_installation(
    root: Path,
    *,
    environ: Mapping[str, str] | None = None,
    cwd: Path | None = None,
) -> WasiSdkInstallation | None:
    """Admit the selected SDK, or return None when none exists; never install."""

    prefix = selected_wasi_sdk_prefix(root, environ=environ, cwd=cwd)
    if not prefix.exists():
        return None
    return load_wasi_sdk_installation(root, prefix, verify_tree=False)


def capture_wasi_sdk_selection(
    *, root: Path, env: Mapping[str, str], cwd: Path | None = None
) -> dict[str, object]:
    """Capture the selected finite generation for developer proof identities."""
    installation = selected_wasi_sdk_installation(root, environ=env, cwd=cwd)
    if installation is None:
        raise ValueError("selected WASI SDK is unavailable")
    receipt, generation = capture_exact(
        installation.prefix / INSTALL_RECEIPT_FILENAME,
        max_bytes=64 * 1024,
        label="WASI SDK provision receipt",
    )
    result = {
        "sdk": str(installation.sdk),
        "receipt": {
            "path": str(receipt.path),
            "size_bytes": receipt.size,
            "sha256": receipt.sha256,
        },
        "generation": generation,
    }
    validate_wasi_sdk_selection(result)
    if (
        generation["asset"] != asdict(installation.asset)
        or generation["tree"]["sha256"] != installation.tree_sha256
        or generation["facts"] != installation.facts
    ):
        raise ValueError("WASI SDK receipt changed during selection")
    return result


_WASI_SYSROOT_SELECTORS = ("MOLT_WASI_SYSROOT", "WASI_SYSROOT")


def wasi_c_abi_plan(installation: WasiSdkInstallation) -> WasiCAbiProjection:
    """Project finite provisioned member facts without reading SDK content."""
    return WasiCAbiProjection.from_facts(
        installation.sdk,
        sdk_version=installation.asset.sdk_version,
        llvm_version=installation.asset.llvm_version,
        tree_sha256=installation.tree_sha256,
        facts=installation.facts,
    )


def selected_wasi_c_abi_plan(
    root: Path, *, environ: Mapping[str, str]
) -> WasiCAbiProjection:
    """Project the manifest-selected managed generation.

    Environment text is a projection, never the provisioned generation authority.
    """
    environ = ProcessEnvironment(environ)
    installation = selected_wasi_sdk_installation(root, environ=environ)
    if installation is None:
        raise LlvmToolchainConfigError(
            "the pinned WASI SDK is missing; run tools/provision_wasi_sdk.py "
            "and project its WASM toolchain environment before building"
        )
    actual = wasi_c_abi_plan(installation)
    if WASI_C_ABI_PLAN_ENV in environ:
        supplied = WasiCAbiProjection.decode(environ[WASI_C_ABI_PLAN_ENV])
        if supplied != actual:
            raise LlvmToolchainConfigError(
                "WASI C-runtime projection differs from the selected SDK"
            )
    for key in _WASI_SYSROOT_SELECTORS:
        if key in environ and environ[key] != str(actual.sysroot):
            raise LlvmToolchainConfigError(f"{key} differs from the selected WASI SDK")
    return actual


def apply_provisioned_wasm_toolchain(
    root: Path,
    env: MutableMapping[str, str],
    *,
    installation: WasiSdkInstallation | None = None,
    rust_target: str | None = None,
) -> tuple[str, ...]:
    """Project one selected SDK; refuse conflicting C-runtime/tool selectors.

    Missing installation is a readiness result. Rust C-ABI consumers select
    their target explicitly; generic setup does not select a Rust link mode.
    """
    selected = ProcessEnvironment(env)
    installation = installation or selected_wasi_sdk_installation(
        root, environ=selected
    )
    if installation is None:
        return ()
    projected = project_wasm_toolchain_environment(
        installation,
        environ=ProcessEnvironment({}, rule=selected.rule),
        rust_target=rust_target,
    )
    updates: dict[str, str] = {}
    c_flag_rule = FlagStringRule.cc(selected)
    for key, value in projected.items():
        if key.startswith(("CFLAGS_", "CXXFLAGS_")):
            prior = selected.get(key, "")
            tokens = c_flag_rule.decode(prior)
            updates[key] = (
                prior
                if "--no-default-config" in tokens
                else c_flag_rule.encode((*tokens, "--no-default-config"), variable=key)
            )
        elif (
            key
            in {
                "CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS",
                "CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS",
            }
            and key in selected
        ):
            # Effective Cargo lanes are validated by runtime_cargo_plan. Keep
            # unrelated user codegen settings for that single flag authority.
            rule = FlagStringRule.CARGO_LIST
            updates[key] = rule.encode(
                wasi_c_abi_plan(installation).rustflags(rule.decode(selected[key])),
                variable=key,
            )
        else:
            if key in selected and selected[key] != value:
                raise LlvmToolchainConfigError(
                    f"{key} differs from the selected WASI SDK"
                )
            updates[key] = value
    env.update(updates)
    return tuple(projected)


def _read_toml(path: Path) -> dict[str, Any] | None:
    try:
        with path.open("rb") as fh:
            data = tomllib.load(fh)
    except FileNotFoundError:
        return None
    except tomllib.TOMLDecodeError as exc:
        raise LlvmToolchainConfigError(f"invalid TOML in {path}: {exc}") from exc
    if not isinstance(data, dict):
        raise LlvmToolchainConfigError(f"{path} did not parse to a TOML table")
    return data


def _dependency_table(manifest: dict[str, Any], name: str) -> dict[str, Any] | None:
    deps = manifest.get("dependencies")
    if not isinstance(deps, dict):
        return None
    dep = deps.get(name)
    if dep is None:
        return None
    if isinstance(dep, str):
        return {"version": dep}
    if isinstance(dep, dict):
        return dep
    raise LlvmToolchainConfigError(f"dependency {name!r} has unsupported shape")


def _feature_values(manifest: dict[str, Any], feature: str) -> list[str]:
    features = manifest.get("features")
    if not isinstance(features, dict):
        return []
    values = features.get(feature)
    if values is None:
        return []
    if not isinstance(values, list) or not all(isinstance(v, str) for v in values):
        raise LlvmToolchainConfigError(f"feature {feature!r} has unsupported shape")
    return values


def _require_facade_routes_llvm(root: Path) -> bool:
    facade = root / "runtime" / "molt-backend" / "Cargo.toml"
    manifest = _read_toml(facade)
    if manifest is None:
        return False
    llvm_feature = _feature_values(manifest, "llvm")
    if not llvm_feature:
        return False
    if "molt-backend-native/llvm" not in llvm_feature:
        raise LlvmToolchainConfigError(
            "runtime/molt-backend llvm feature does not enable molt-backend-native/llvm"
        )
    return True


def required_llvm_backend_pin(root: Path) -> LlvmBackendPin | None:
    root = root.resolve()
    if not _require_facade_routes_llvm(root):
        return None

    inkwell_manifest_path = root / "runtime" / "molt-backend-native" / "Cargo.toml"
    manifest = _read_toml(inkwell_manifest_path)
    if manifest is None:
        return None
    inkwell = _dependency_table(manifest, "inkwell")
    if inkwell is None:
        return None

    features = inkwell.get("features")
    if not isinstance(features, list) or not all(
        isinstance(feature, str) for feature in features
    ):
        raise LlvmToolchainConfigError(
            f"inkwell dependency in {inkwell_manifest_path} must declare features"
        )

    pins: set[tuple[int, int, str]] = set()
    for feature in features:
        match = re.fullmatch(r"llvm(\d+)-(\d+)", feature)
        if match is None:
            continue
        pins.add((int(match.group(1)), int(match.group(2)), feature))
    if not pins:
        raise LlvmToolchainConfigError(
            f"inkwell dependency in {inkwell_manifest_path} has no llvm<M>-<m> feature"
        )
    if len({(major, minor) for major, minor, _feature in pins}) != 1:
        choices = ", ".join(sorted(feature for _major, _minor, feature in pins))
        raise LlvmToolchainConfigError(
            f"inkwell dependency in {inkwell_manifest_path} has conflicting LLVM pins: "
            f"{choices}"
        )

    major, minor, feature = next(iter(pins))
    llvm_sys_version = _llvm_sys_version(manifest)
    if llvm_sys_version is not None:
        expected_prefix = str(major * 10 + minor)
        if not (
            llvm_sys_version == expected_prefix
            or llvm_sys_version.startswith(expected_prefix + ".")
        ):
            raise LlvmToolchainConfigError(
                "llvm-sys version "
                f"{llvm_sys_version!r} in {inkwell_manifest_path} does not match "
                f"inkwell feature {feature!r}"
            )
    return LlvmBackendPin(
        major=major,
        minor=minor,
        inkwell_feature=feature,
        inkwell_manifest=str(inkwell_manifest_path),
        llvm_sys_version=llvm_sys_version,
        default_release=default_llvm_release(major, minor, root=root),
    )


def _llvm_sys_version(manifest: dict[str, Any]) -> str | None:
    llvm_sys = _dependency_table(manifest, "llvm-sys")
    if llvm_sys is None:
        return None
    version = llvm_sys.get("version")
    if version is None:
        return None
    if not isinstance(version, str):
        raise LlvmToolchainConfigError("llvm-sys version must be a string")
    return version


def required_llvm_backend_major(root: Path) -> int | None:
    pin = required_llvm_backend_pin(root)
    return None if pin is None else pin.major


def llvm_sys_prefix_env_var(major: int, minor: int = 1) -> str:
    return f"LLVM_SYS_{major * 10 + minor}_PREFIX"


def llvm_sys_prefix_env_var_for_version(version: str) -> str:
    parts = version.split(".")
    if len(parts) < 2:
        raise LlvmToolchainConfigError(
            f"LLVM version must include major.minor: {version}"
        )
    try:
        major = int(parts[0])
        minor = int(parts[1])
    except ValueError as exc:
        raise LlvmToolchainConfigError(
            f"LLVM version must start with numeric major.minor: {version}"
        ) from exc
    return llvm_sys_prefix_env_var(major, minor)


def default_llvm_release(
    major: int, minor: int = 1, *, root: Path | None = None
) -> str:
    manifest = load_llvm_releases(root)
    selected = next(
        (
            release.version
            for release in manifest.releases
            if release.version.split(".")[:2] == [str(major), str(minor)]
            and release.version == manifest.default_release
        ),
        None,
    )
    if selected is None:
        raise LlvmToolchainConfigError(
            f"no canonical LLVM release is declared for {major}.{minor}"
        )
    return selected


def mlir_sys_prefix_env_var(major: int) -> str:
    """Return the environment authority consumed by ``mlir-sys``."""

    return f"MLIR_SYS_{major * 10}_PREFIX"


def tablegen_prefix_env_var(major: int) -> str:
    """Return the environment authority consumed by ``tblgen``."""

    return f"TABLEGEN_{major * 10}_PREFIX"


def llvm_toolchain_environment_name(name: str) -> bool:
    """Recognize SDK selectors, including the binding crates' versioned names.

    LLVM encodes major/minor in its binding prefix; MLIR and TableGen encode
    the major followed by zero. Keep that closed grammar alongside the naming
    constructors so development capture and reuse preserve future SDK pins.
    Names are case-sensitive; callers with case-insensitive environments must
    normalize them before using this predicate.
    """
    return llvm_prefix_environment_name(name) or name in {
        "LLVM_CONFIG_PATH",
        LLVM_NATIVE_LINK_PLAN_ENV,
    }


def managed_llvm_prefix(
    root: Path,
    pin: LlvmBackendPin | None = None,
    *,
    environ: Mapping[str, str] | None = None,
    cwd: Path | None = None,
) -> Path:
    """Return Molt's content-versioned managed LLVM/MLIR installation root."""

    return managed_llvm_paths(root, pin, environ=environ, cwd=cwd).prefix


# The bytes that decide a source-built SDK: the release manifest (source and
# checksum), the architecture contract (targets and projects) and the
# provisioner (its CMake contract and build steps).
LLVM_SDK_IDENTITY_INPUTS = (
    "config/llvm_toolchain_releases.toml",
    "config/llvm_toolchain_arches.toml",
    "tools/bootstrap_llvm.py",
)


def llvm_sdk_cache_key(root: Path, pin: LlvmBackendPin) -> str:
    """The CI cache key of this host's source-built SDK: its release, host
    platform and architecture, and the digest of every input that decides its
    bytes. A changed input is a new key; nothing is rebuilt per run."""
    digest = hashlib.sha256()
    for relative in LLVM_SDK_IDENTITY_INPUTS:
        digest.update(relative.encode() + b"\0" + (root / relative).read_bytes())
    host = f"{platform.system().lower()}-{platform.machine().lower()}"
    return f"llvm-sdk-{pin.default_release}-{host}-{digest.hexdigest()[:24]}"


def managed_llvm_paths(
    root: Path,
    pin: LlvmBackendPin | None = None,
    *,
    version: str | None = None,
    environ: Mapping[str, str] | None = None,
    cwd: Path | None = None,
) -> LlvmManagedPaths:
    """Return the one durable source/build/download/install custody family."""

    resolved_pin = pin if pin is not None else required_llvm_backend_pin(root)
    if resolved_pin is None:
        raise LlvmToolchainConfigError(
            f"could not resolve LLVM backend feature pin under {root}"
        )
    release = version or resolved_pin.default_release
    from molt.dx import DxConfigError, canonical_toolchain_root

    try:
        custody = (
            canonical_toolchain_root(root, environ, require_exists=False, cwd=cwd)
            / "toolchains"
        )
    except DxConfigError as exc:
        raise LlvmToolchainConfigError(
            f"LLVM toolchain custody is unresolved: {exc}"
        ) from exc
    return LlvmManagedPaths(
        root=custody,
        prefix=custody / f"llvm-{release}",
        archive=custody / "downloads" / f"llvm-project-{release}.tar.xz",
        source_root=custody / "sources" / f"llvm-project-{release}",
        build_dir=custody / "build" / f"llvm-{release}",
    )


def llvm_bootstrap_command(pin: LlvmBackendPin, *, python: str = "python") -> str:
    """Render the single user-facing bootstrap command authority."""

    return f"{python} -m tools.bootstrap_llvm --version {pin.default_release}"


def llvm_debian_dev_packages(root: Path, major: int) -> tuple[str, ...]:
    """Project the manifest-owned SDK components into apt.llvm.org package names."""

    projects = set(load_llvm_architecture_contract(root).required_projects)
    packages = {f"llvm-{major}-dev"}
    if "clang" in projects:
        packages.update((f"clang-{major}", f"libclang-{major}-dev"))
    if "lld" in projects:
        packages.update((f"lld-{major}", f"liblld-{major}-dev"))
    if "mlir" in projects:
        packages.update((f"libmlir-{major}-dev", f"mlir-{major}-tools"))
    if "polly" in projects:
        packages.add(f"libpolly-{major}-dev")
    return tuple(sorted(packages))


def llvm_config_executable(prefix: Path) -> Path:
    """Return the conventional in-prefix ``llvm-config`` location.

    Discovery of system/package-manager layouts belongs to
    :func:`discover_llvm_toolchain`; this helper intentionally remains useful
    for managed prefixes whose tools are always self-contained.
    """

    bin_dir = prefix / "bin"
    windows = bin_dir / "llvm-config.exe"
    return windows if windows.is_file() else bin_dir / "llvm-config"


def llvm_config_names(pin: LlvmBackendPin) -> tuple[str, ...]:
    """Return the complete cross-platform executable-name family in priority order."""

    stems = (f"llvm-config-{pin.major}", f"llvm-config{pin.major}", "llvm-config")
    if os.name != "nt":
        return stems
    return tuple(f"{stem}.exe" for stem in stems) + stems


def _llvm_config_prefix(
    executable: Path, *, probe_timeout: Callable[[float], float] | None = None
) -> Path:
    rendered = _run_llvm_config(executable, "--prefix", probe_timeout=probe_timeout)
    if not rendered:
        raise LlvmToolchainConfigError(
            f"llvm-config returned an empty SDK prefix: {executable}"
        )
    return Path(rendered).expanduser().resolve(strict=False)


def _path_identity(path: Path) -> str:
    return os.path.normcase(os.path.normpath(str(path.resolve(strict=False))))


def _dedupe_paths(paths: list[tuple[Path, str]]) -> tuple[tuple[Path, str], ...]:
    seen: set[str] = set()
    result: list[tuple[Path, str]] = []
    for path, source in paths:
        identity = _path_identity(path)
        if identity not in seen:
            seen.add(identity)
            result.append((path, source))
    return tuple(result)


def _llvm_config_candidates(
    root: Path,
    pin: LlvmBackendPin,
    env: Mapping[str, str],
    explicit_prefix: Path | None,
    llvm_sys_search_prefix: Path | None,
    *,
    cwd: Path | None = None,
) -> tuple[tuple[Path, str], ...]:
    candidates: list[tuple[Path, str]] = []
    if configured := env.get("LLVM_CONFIG_PATH", "").strip():
        candidates.append(
            (
                resolve_environment_path(configured, environ=env, cwd=cwd),
                "LLVM_CONFIG_PATH",
            )
        )

    if not configured and explicit_prefix is None and llvm_sys_search_prefix is None:
        prefix = managed_llvm_prefix(root, pin, environ=env, cwd=cwd)
        if not prefix.is_dir():
            raise LlvmManagedToolchainMissingError(prefix, pin)
        return _dedupe_paths(
            [
                (prefix / "bin" / name, f"prefix:{prefix}")
                for name in llvm_config_names(pin)
            ]
        )

    prefixes = [explicit_prefix] if explicit_prefix is not None else []
    if llvm_sys_search_prefix is not None:
        prefixes.append(llvm_sys_search_prefix)
    for prefix in prefixes:
        assert prefix is not None
        for name in llvm_config_names(pin):
            candidates.append((prefix / "bin" / name, f"prefix:{prefix}"))

    for name in llvm_config_names(pin):
        if discovered := find_executable(name, environment=env, cwd=cwd):
            candidates.append((discovered, "PATH"))

    return _dedupe_paths(candidates)


def discover_llvm_toolchain(
    root: Path,
    *,
    environ: Mapping[str, str] | None = None,
    cwd: Path | None = None,
    probe_timeout: Callable[[float], float] | None = None,
) -> LlvmToolchainDiscovery | None:
    """Discover one version-correct LLVM executable/prefix identity.

    Molt/MLIR/TableGen prefixes identify the SDK. ``LLVM_SYS_*_PREFIX`` is the
    llvm-sys executable-search root (the directory containing ``bin``), which
    may differ for a package-manager split layout. Candidate executables are
    accepted only when their exact version and reported ``--prefix`` bind both
    path shapes to one SDK identity. Without an explicit selection, only the
    managed pinned SDK is eligible; ambient PATH and package-manager installs
    cannot replace a missing managed release.
    """

    pin = required_llvm_backend_pin(root)
    if pin is None:
        return None
    env = ProcessEnvironment(os.environ if environ is None else environ)
    sdk_authority_names = (
        "MOLT_LLVM_PREFIX",
        mlir_sys_prefix_env_var(pin.major),
        tablegen_prefix_env_var(pin.major),
    )
    explicit = {
        resolve_environment_path(value, environ=env, cwd=cwd)
        for name in sdk_authority_names
        if (value := env.get(name, "").strip())
    }
    if len(explicit) > 1:
        rendered = ", ".join(str(path) for path in sorted(explicit, key=str))
        raise LlvmToolchainConfigError(
            "LLVM/MLIR prefix authorities disagree; configure one toolchain family: "
            f"{rendered}"
        )
    explicit_prefix = next(iter(explicit), None)
    llvm_sys_search_prefix = (
        resolve_environment_path(value, environ=env, cwd=cwd)
        if (value := env.get(pin.env_var, "").strip())
        else None
    )
    rejected: list[str] = []
    for candidate, source in _llvm_config_candidates(
        root, pin, env, explicit_prefix, llvm_sys_search_prefix, cwd=cwd
    ):
        if not candidate.is_file():
            continue
        try:
            resolved_candidate = candidate.resolve()
            _major, _minor, version = _llvm_config_version(
                str(resolved_candidate), probe_timeout=probe_timeout
            )
            reported_prefix = _llvm_config_prefix(
                resolved_candidate, probe_timeout=probe_timeout
            )
        except LlvmToolchainConfigError as exc:
            rejected.append(str(exc))
            continue
        if version != pin.default_release:
            rejected.append(
                f"{resolved_candidate} reports LLVM {version}; expected exactly {pin.default_release}"
            )
            continue
        if explicit_prefix is not None and _path_identity(
            reported_prefix
        ) != _path_identity(explicit_prefix):
            rejected.append(
                f"{resolved_candidate} reports prefix {reported_prefix}, not configured prefix {explicit_prefix}"
            )
            continue
        if llvm_sys_search_prefix is not None and _path_identity(
            llvm_sys_search_prefix
        ) not in {
            _path_identity(reported_prefix),
            _path_identity(resolved_candidate.parent.parent),
        }:
            rejected.append(
                f"{pin.env_var}={llvm_sys_search_prefix} is neither the SDK prefix "
                f"{reported_prefix} nor the llvm-config search prefix "
                f"{resolved_candidate.parent.parent}"
            )
            continue
        return LlvmToolchainDiscovery(
            prefix=reported_prefix,
            llvm_config=resolved_candidate,
            version=version,
            source=source,
        )

    if (
        explicit_prefix is not None
        or llvm_sys_search_prefix is not None
        or env.get("LLVM_CONFIG_PATH", "").strip()
        or rejected
    ):
        detail = "; ".join(rejected[-4:]) or "no candidate executable exists"
        raise LlvmToolchainConfigError(
            "LLVM/MLIR authority has no matching llvm-config: " + detail
        )
    return None


def _run_llvm_config(
    executable: Path, *args: str, probe_timeout: Callable[[float], float] | None = None
) -> str:
    timeout = 30 if probe_timeout is None else probe_timeout(30)
    try:
        result = subprocess.run(
            [str(executable), *args],
            check=True,
            capture_output=True,
            text=True,
            timeout=timeout,
            encoding="utf-8",
        )
    except (OSError, subprocess.SubprocessError) as exc:
        raise LlvmToolchainConfigError(
            f"could not query LLVM toolchain from {executable}: {exc}"
        ) from exc
    return result.stdout.strip()


@dataclass(frozen=True, slots=True)
class _LlvmConfigLayout:
    version: str
    host_target: str
    targets: tuple[str, ...]
    libdir: str
    includedir: str

    @classmethod
    def read(
        cls,
        executable: Path,
        *,
        probe_timeout: Callable[[float], float] | None,
    ) -> _LlvmConfigLayout:
        # These scalar options print one line each, in argument order.
        facts = _run_llvm_config(
            executable,
            "--version",
            "--host-target",
            "--targets-built",
            "--libdir",
            "--includedir",
            probe_timeout=probe_timeout,
        ).splitlines()
        if len(facts) != 5 or not all(facts):
            raise LlvmToolchainConfigError(
                f"llvm-config returned an incomplete layout: {executable}"
            )
        version, host_target, targets, libdir, includedir = facts
        return cls(
            version, host_target, tuple(sorted(targets.split())), libdir, includedir
        )


def _required_tool(prefix: Path, *names: str) -> Path:
    for name in names:
        candidate = prefix / "bin" / name
        if candidate.is_file():
            return candidate
    rendered = ", ".join(str(prefix / "bin" / name) for name in names)
    raise LlvmToolchainConfigError(
        f"LLVM/MLIR prefix is missing required tool: {rendered}"
    )


def _required_directory(prefix: Path, relative: str) -> Path:
    candidate = prefix / relative
    if not candidate.is_dir():
        raise LlvmToolchainConfigError(
            f"LLVM/MLIR prefix is missing required directory: {candidate}"
        )
    return candidate


def _required_file(prefix: Path, relative: str) -> Path:
    candidate = prefix / relative
    if not candidate.is_file():
        raise LlvmToolchainConfigError(
            f"LLVM/MLIR prefix is missing required SDK file: {candidate}"
        )
    return candidate


def _clang_resource_header(prefix: Path, major: int) -> Path:
    candidates = tuple(sorted((prefix / "lib" / "clang").glob("*/include/stddef.h")))
    matching = tuple(
        path for path in candidates if path.parents[1].name.split(".")[0] == str(major)
    )
    if len(matching) != 1:
        raise LlvmToolchainConfigError(
            "LLVM/MLIR prefix must contain exactly one matching Clang resource "
            f"header for LLVM {major}: {list(matching)}"
        )
    return matching[0]


def _llvm_config_tokens(output: str) -> tuple[str, ...]:
    tokens = shlex.split(output, posix=os.name != "nt")
    if os.name != "nt":
        return tuple(tokens)
    return tuple(
        token[1:-1]
        if len(token) >= 2 and token[0] == token[-1] and token[0] in {'"', "'"}
        else token
        for token in tokens
    )


def _llvm_link_closure(
    prefix: Path,
    llvm_config: Path,
    probe_timeout: Callable[[float], float] | None = None,
    *,
    layout: _LlvmConfigLayout,
) -> tuple[tuple[str, ...], tuple[Path, ...]]:
    local_output = _run_llvm_config(
        llvm_config, "--libnames", "--link-static", probe_timeout=probe_timeout
    )
    system_output = _run_llvm_config(
        llvm_config, "--system-libs", "--link-static", probe_timeout=probe_timeout
    )
    lib_dir = prefix / "lib"
    # llvm-sys consumes these exact roots. A coincidental same-name archive or
    # header in prefix/lib or prefix/include is not proof of that selection.
    for option, expected, selected in (
        ("--libdir", lib_dir, layout.libdir),
        ("--includedir", prefix / "include", layout.includedir),
    ):
        if (
            not selected
            or "\n" in selected
            or "\r" in selected
            or not Path(selected).is_absolute()
            or Path(selected).resolve() != expected.resolve()
        ):
            raise LlvmToolchainConfigError(
                f"llvm-config {option} escapes the admitted SDK layout: {selected!r}"
            )
    resolved_local: list[Path] = []
    rendered: list[str] = []
    for token in _llvm_config_tokens(local_output):
        # The SDK usability probe requires its declared static LLVM archives.
        # Compiler system linkage is selected separately by llvm_link_plan.
        candidate = Path(token)
        if token.startswith("-") or candidate.suffix.lower() not in {".a", ".lib"}:
            raise LlvmToolchainConfigError(
                f"llvm-config static closure names a non-archive input: {token}"
            )
        path = candidate if candidate.is_absolute() else lib_dir / candidate
        if not path.is_file():
            raise LlvmToolchainConfigError(
                f"llvm-config link closure names missing library: {path}"
            )
        resolved = path.resolve()
        try:
            relative = resolved.relative_to(prefix)
        except ValueError as exc:
            raise LlvmToolchainConfigError(
                f"llvm-config link closure escapes the verified prefix: {resolved}"
            ) from exc
        resolved_local.append(resolved)
        rendered.append(str(relative).replace("\\", "/"))
    rendered.extend(f"system:{token}" for token in _llvm_config_tokens(system_output))
    if not resolved_local:
        raise LlvmToolchainConfigError(
            "llvm-config returned an empty static link closure"
        )
    return tuple(rendered), tuple(resolved_local)


def llvm_sdk_probe_command(
    prefix: Path,
    clangxx: Path,
    host_linker: Path,
    link_closure: tuple[str, ...],
    source: Path,
    output: Path,
) -> list[str]:
    """One driver command for SDK verification and executable-phase capture."""
    local_libraries = [
        str(prefix / token) for token in link_closure if not token.startswith("system:")
    ]
    system_libraries = [
        (
            f"-l{token.removeprefix('system:')[:-4]}"
            if os.name == "nt"
            and token.removeprefix("system:").lower().endswith(".lib")
            and not Path(token.removeprefix("system:")).is_absolute()
            else token.removeprefix("system:")
        )
        for token in link_closure
        if token.startswith("system:")
    ]
    return [
        str(clangxx),
        "-std=c++17",
        f"--ld-path={host_linker}",
        *(["-fms-runtime-lib=dll"] if os.name == "nt" else []),
        f"-I{prefix / 'include'}",
        str(source),
        *local_libraries,
        *system_libraries,
        "-o",
        str(output),
    ]


def llvm_sdk_probe_environment(environ: Mapping[str, str]) -> ProcessEnvironment:
    """Pin the same SDK loader/target context for capture and verification."""
    probe_env = ProcessEnvironmentBuilder(environ)
    if sys.platform == "darwin":
        from molt.platform_toolchain import select_darwin_toolchain

        probe_env.update(select_darwin_toolchain(probe_env).environment())
    return ProcessEnvironment(probe_env)


def _compile_link_probe(
    prefix: Path,
    clangxx: Path,
    host_linker: Path,
    link_closure: tuple[str, ...],
    *,
    environ: Mapping[str, str] | None = None,
    probe_timeout: Callable[[float], float] | None = None,
) -> tuple[str, ...]:
    """Compile and link the SDK headers and authoritative llvm-config closure."""

    if probe_timeout is not None:
        probe_timeout(120.0)
    with tempfile.TemporaryDirectory(prefix="molt-llvm-sdk-probe-") as temp:
        temp_root = Path(temp)
        source = temp_root / "sdk_probe.cpp"
        output = temp_root / ("sdk_probe.exe" if os.name == "nt" else "sdk_probe")
        source.write_text(
            "#include <llvm/IR/LLVMContext.h>\n"
            "#include <llvm-c/Core.h>\n"
            "#include <clang/Basic/Version.h>\n"
            "#include <lld/Common/Driver.h>\n"
            "#include <mlir/IR/MLIRContext.h>\n"
            "#include <mlir-c/IR.h>\n"
            "#include <stddef.h>\n"
            "int main() { llvm::LLVMContext context; return 0; }\n",
            encoding="utf-8",
        )
        command = llvm_sdk_probe_command(
            prefix, clangxx, host_linker, link_closure, source, output
        )
        timeout = 120 if probe_timeout is None else probe_timeout(120)
        try:
            probe_env = llvm_sdk_probe_environment(
                os.environ if environ is None else environ
            )
            result = subprocess.run(
                command,
                check=False,
                capture_output=True,
                text=True,
                timeout=timeout,
                encoding="utf-8",
                env=probe_env.child_block(),
            )
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            raise LlvmToolchainConfigError(
                f"LLVM/MLIR SDK compile-link probe could not run: {exc}"
            ) from exc
        if result.returncode != 0:
            diagnostic = "\n".join(
                part.strip() for part in (result.stdout, result.stderr) if part.strip()
            )
            raise LlvmToolchainConfigError(
                "LLVM/MLIR SDK headers and llvm-config link closure do not "
                f"compile and link together: {diagnostic}"
            )
    return _link_probe_identity(prefix, host_linker, link_closure)


def _link_probe_identity(
    prefix: Path,
    host_linker: Path,
    link_closure: tuple[str, ...],
) -> tuple[str, ...]:
    entrypoint = executable_entrypoint_name(host_linker)
    if not is_llvm_linker_role(entrypoint) or entrypoint == "wasm-ld":
        raise LlvmToolchainConfigError(
            "verified host linker must select ld.lld, ld64.lld, or lld-link; "
            f"generic lld is not a host linker role: {host_linker}"
        )
    resolved_prefix = prefix.resolve()
    try:
        host_linker.resolve().relative_to(resolved_prefix)
        linker_identity = str(
            lexical_executable_path(host_linker).relative_to(
                lexical_executable_path(prefix)
            )
        ).replace("\\", "/")
    except ValueError as exc:
        raise LlvmToolchainConfigError(
            f"verified host linker escapes the LLVM prefix: {host_linker}"
        ) from exc
    return ("language:c++17", f"linker:{linker_identity}", *link_closure)


_LLVM_TOOL_VERSION_RE = re.compile(
    r"\b(?:clang\s+version|LLD|LLVM\s+version)\s+"
    r"(?P<major>\d+)\.(?P<minor>\d+)(?:\.(?P<patch>\d+))?\b",
    re.IGNORECASE,
)
_PLAIN_LLVM_VERSION_RE = re.compile(
    r"^\s*(?P<major>\d+)\.(?P<minor>\d+)(?:\.(?P<patch>\d+))?\b"
)


def _sha256_file(path: Path) -> str:
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def sdk_cargo_resource_roots(
    prefix: Path, required_libraries: tuple[Path, ...]
) -> tuple[CargoResourceRoot, ...]:
    """Select SDK headers and libraries used by validation and Cargo."""
    from molt.cargo_resource_selection import CargoResourceIdentity, CargoResourceRoot

    header_directories = (prefix / "include",) + tuple(
        path
        for path in sorted((prefix / "lib" / "clang").glob("*/include"))
        if path.is_dir()
    )
    return (
        *(
            CargoResourceRoot(
                "compiler/llvm-sdk/" + path.relative_to(prefix).as_posix(),
                path,
                required=False,
                identity=CargoResourceIdentity.REGULAR_TREE,
            )
            for path in header_directories
        ),
        *(
            CargoResourceRoot(
                "compiler/llvm-sdk/" + path.relative_to(prefix).as_posix(), path
            )
            for path in required_libraries
        ),
    )


def _content_paths(
    prefix: Path, required_libraries: tuple[Path, ...]
) -> tuple[Path, ...]:
    from molt.cargo_resource_selection import observe_cargo_resource_roots

    return tuple(
        sorted(
            entry.entrypoint
            for walk in observe_cargo_resource_roots(
                sdk_cargo_resource_roots(prefix, required_libraries)
            )
            for entry in walk.entries
        )
    )


def _content_manifest(
    prefix: Path,
    paths: tuple[Path, ...],
    *,
    hash_contents: bool,
) -> tuple[tuple[LlvmContentFact, ...], str | None]:
    metadata: list[tuple[Path, os.stat_result, str, int | None]] = []
    base = prefix.parts
    nbase = len(base)
    for path in paths:
        stat = path.stat()
        parts = path.parts
        # The inventory is already rooted at this exact lexical prefix.
        # Format the suffix directly, preserving pathlib's nonmatching
        # prefix handling for callers with an independently supplied path.
        relative = (
            "/".join(parts[nbase:]) or "."
            if parts[:nbase] == base
            else str(path.relative_to(prefix))
        ).replace("\\", "/")
        change_ns = content_change_time_ns(path, stat)
        metadata.append((path, stat, relative, change_ns))

    digests: dict[Path, str] = {}
    if hash_contents:
        hash_paths = tuple(path for path, _stat, _relative, _change_ns in metadata)
        workers = min(8, max(1, len(hash_paths)))
        with ThreadPoolExecutor(max_workers=workers) as executor:
            hashes = executor.map(_sha256_file, hash_paths)
            digests = {
                path: digest for path, digest in zip(hash_paths, hashes, strict=True)
            }

    facts: list[LlvmContentFact] = []
    aggregate = hashlib.sha256() if hash_contents else None
    for path, stat, relative, change_ns in metadata:
        sha256 = digests.get(path, "")
        if hash_contents:
            current = path.stat()
            current_change_ns = content_change_time_ns(path, current)
            if (
                current.st_size != stat.st_size
                or current.st_mtime_ns != stat.st_mtime_ns
                or current_change_ns != change_ns
            ):
                raise LlvmToolchainConfigError(
                    f"LLVM/MLIR content changed while it was being attested: {path}"
                )
        fact = LlvmContentFact(
            path=relative,
            size=stat.st_size,
            mtime_ns=stat.st_mtime_ns,
            change_ns=change_ns,
            sha256=sha256,
        )
        facts.append(fact)
        if aggregate is not None:
            aggregate.update(relative.encode("utf-8"))
            aggregate.update(b"\0")
            aggregate.update(str(stat.st_size).encode("ascii"))
            aggregate.update(b"\0")
            aggregate.update(sha256.encode("ascii"))
            aggregate.update(b"\n")
    return tuple(facts), aggregate.hexdigest() if aggregate is not None else None


def _tool_version_fact_and_identity(
    prefix: Path,
    role: str,
    path: Path,
    *,
    expected_version: str,
    exact_version: bool,
    probe_timeout: Callable[[float], float] | None = None,
) -> tuple[LlvmToolVersionFact, StableRegularFileIdentity]:
    if is_llvm_linker_role(role) and not executable_selects_linker_role(path, role):
        raise LlvmToolchainConfigError(
            f"required LLVM linker role {role} cannot use entrypoint {path}"
        )
    # The external limiter's exception belongs to its caller, not tool discovery.
    timeout = 30 if probe_timeout is None else probe_timeout(30)
    try:
        label = f"LLVM tool {role}"
        tool = capture_probe_tool(path, label=label)
        executable_identity = tool.identity
        with tool.fenced(label=label) as entrypoint:
            result = subprocess.run(
                [str(entrypoint), "--version"],
                check=False,
                capture_output=True,
                text=True,
                timeout=timeout if probe_timeout is None else probe_timeout(30),
                encoding="utf-8",
            )
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        raise LlvmToolchainConfigError(
            f"could not query required LLVM tool {role} at {path}: {exc}"
        ) from exc
    output = "\n".join(part for part in (result.stdout, result.stderr) if part).strip()
    match = (
        _PLAIN_LLVM_VERSION_RE.search(output)
        if role == "llvm-config"
        else _LLVM_TOOL_VERSION_RE.search(output)
    )
    if result.returncode != 0 or match is None:
        raise LlvmToolchainConfigError(
            f"required LLVM tool {role} did not report an LLVM version: {path}: {output!r}"
        )
    version = ".".join(
        (match.group("major"), match.group("minor"), match.group("patch") or "0")
    )
    version_matches = (
        version == expected_version
        if exact_version
        else version == expected_version or version.startswith(expected_version + ".")
    )
    if not version_matches:
        raise LlvmToolchainConfigError(
            f"required LLVM tool {role} reports {version}; expected "
            f"{'exactly ' + expected_version if exact_version else expected_version + '.x'}: "
            f"{path}"
        )
    return (
        _llvm_version_fact(prefix, role, path, version, executable_identity),
        executable_identity,
    )


def _llvm_version_fact(
    prefix: Path,
    role: str,
    path: Path,
    version: str,
    executable: StableRegularFileIdentity,
) -> LlvmToolVersionFact:
    try:
        identity = str(path.relative_to(prefix)).replace("\\", "/")
    except ValueError:
        identity = f"external:{path}"
    return LlvmToolVersionFact(
        role, identity, version, executable.size, executable.sha256
    )


def _tool_version_fact(
    prefix: Path,
    role: str,
    path: Path,
    *,
    expected_version: str,
    exact_version: bool,
    probe_timeout: Callable[[float], float] | None = None,
) -> LlvmToolVersionFact:
    fact, _identity = _tool_version_fact_and_identity(
        prefix,
        role,
        path,
        expected_version=expected_version,
        exact_version=exact_version,
        probe_timeout=probe_timeout,
    )
    return fact


def llvm_attestation_path(prefix: Path) -> Path:
    return prefix / LLVM_ATTESTATION_FILENAME


def _llvm_attestation_custody(
    root: Path,
    prefix: Path,
    release: LlvmRelease | None,
    *,
    environ: Mapping[str, str] | None = None,
    cwd: Path | None = None,
) -> str:
    if release is None:
        return "development-noncanonical"
    from molt.dx import selected_toolchain_contains

    if not selected_toolchain_contains(root, prefix, environ, cwd=cwd):
        return "manifest-release-noncanonical-prefix"
    managed = managed_llvm_paths(
        root, version=release.version, environ=environ, cwd=cwd
    ).prefix.resolve()
    return (
        "canonical-managed-release"
        if prefix.expanduser().resolve() == managed
        else "manifest-release-noncanonical-prefix"
    )


def _attestation_value_summary(value: Any) -> str:
    if isinstance(value, (list, dict)):
        encoded = json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
        return f"{type(value).__name__}(items={len(value)}, sha256={hashlib.sha256(encoded).hexdigest()})"
    return repr(value)


def llvm_verification_tool_paths(
    prefix: Path, llvm_config: Path
) -> tuple[tuple[str, Path], ...]:
    """Exact platform-specific executable roles used by SDK verification."""
    suffix = ".exe" if os.name == "nt" else ""
    host_linker_role = host_llvm_linker_role(platform.system())
    host_linker = (f"{host_linker_role}{suffix}",)
    return (
        ("llvm-config", llvm_config),
        ("clang", _required_tool(prefix, f"clang{suffix}")),
        ("clang++", _required_tool(prefix, f"clang++{suffix}")),
        (
            host_linker_role,
            _required_tool(prefix, *host_linker),
        ),
        ("wasm-ld", _required_tool(prefix, f"wasm-ld{suffix}")),
        ("mlir-opt", _required_tool(prefix, f"mlir-opt{suffix}")),
        ("mlir-tblgen", _required_tool(prefix, f"mlir-tblgen{suffix}")),
        ("llvm-tblgen", _required_tool(prefix, f"llvm-tblgen{suffix}")),
    )


def llvm_verification_selection(
    *, root: Path, cwd: Path, env: Mapping[str, str]
) -> dict[str, object]:
    discovery = discover_llvm_toolchain(root, environ=env, cwd=cwd)
    if discovery is None:
        raise ValueError("LLVM SDK verification requires a selected prefix")
    selectors = {}
    overlay = {}
    if sys.platform == "darwin":
        from molt.platform_toolchain import (
            darwin_toolchain_selector_paths,
            select_darwin_toolchain,
        )

        selectors = {
            role: str(path)
            for role, path in darwin_toolchain_selector_paths(env).items()
        }
        overlay = select_darwin_toolchain(env).environment()
    return {
        "prefix": str(discovery.prefix),
        "selectors": selectors,
        "probe_environment": overlay,
        "tools": {
            role: str(path)
            for role, path in llvm_verification_tool_paths(
                discovery.prefix, discovery.llvm_config
            )
        },
    }


def verify_llvm_toolchain_prefix(
    root: Path,
    prefix: Path,
    *,
    version: str | None = None,
    expected_targets: tuple[str, ...] | None = None,
    require_attestation: bool = False,
    llvm_config_override: Path | None = None,
    content_policy: Literal["cached", "full"] = "cached",
    defer_link_probe: bool = False,
    environ: Mapping[str, str] | None = None,
    cwd: Path | None = None,
    probe_timeout: Callable[[float], float] | None = None,
) -> LlvmPrefixVerification:
    """Verify the complete compiler/linker/MLIR prefix consumed by Molt."""

    from molt.checkout_state import toolchain_state_use

    resolved = resolve_environment_path(prefix, environ=environ, cwd=cwd)
    with toolchain_state_use((resolved,)):
        pin = required_llvm_backend_pin(root)
        if pin is None:
            raise LlvmToolchainConfigError(
                f"could not resolve LLVM backend feature pin under {root}"
            )
        contract = load_llvm_architecture_contract(root)
        llvm_config = (
            resolve_environment_path(llvm_config_override, environ=environ, cwd=cwd)
            if llvm_config_override is not None
            else llvm_config_executable(resolved)
        )
        if not llvm_config.is_file():
            raise LlvmToolchainConfigError(
                f"LLVM/MLIR prefix does not contain llvm-config: {llvm_config}"
            )
        config_identity = stable_regular_file_identity(
            llvm_config, label="LLVM configuration authority"
        )
        expected_version = version or pin.default_release
        release = llvm_release(expected_version, root)
        canonical_contract = (
            require_attestation
            or _llvm_attestation_custody(
                root, resolved, release, environ=environ, cwd=cwd
            )
            == "canonical-managed-release"
        )
        layout = _LlvmConfigLayout.read(llvm_config, probe_timeout=probe_timeout)
        actual_version = layout.version
        if canonical_contract and release is None:
            raise LlvmToolchainConfigError(
                f"canonical LLVM/MLIR prefix requires a pinned release: {expected_version}"
            )
        if actual_version != expected_version:
            raise LlvmToolchainConfigError(
                "LLVM/MLIR toolchain version does not match the manifest authority: "
                f"expected exactly {expected_version}, found {actual_version} at {llvm_config}"
            )
        host_target = layout.host_target
        if (
            re.fullmatch(r"[A-Za-z0-9_+.-]+", host_target) is None
            or "-" not in host_target
        ):
            raise LlvmToolchainConfigError(
                f"invalid LLVM SDK host target: {host_target!r}"
            )
        built_targets = layout.targets
        required_targets = set(expected_targets or contract.required_targets)
        missing_targets = sorted(required_targets.difference(built_targets))
        if missing_targets:
            raise LlvmToolchainConfigError(
                f"LLVM/MLIR prefix is missing required targets {missing_targets}; "
                f"built targets are {list(built_targets)}"
            )
        tools = llvm_verification_tool_paths(resolved, llvm_config)
        directories = (
            _required_directory(resolved, "include/llvm"),
            _required_directory(resolved, "include/mlir"),
            _required_directory(resolved, "include/mlir-c"),
            _required_directory(resolved, "lib"),
        )
        sdk_sentinels = (
            _required_file(resolved, "include/llvm/IR/LLVMContext.h"),
            _required_file(resolved, "include/llvm-c/Core.h"),
            _required_file(resolved, "include/clang/Basic/Version.h"),
            _required_file(resolved, "include/lld/Common/Driver.h"),
            _required_file(resolved, "include/mlir/IR/MLIRContext.h"),
            _required_file(resolved, "include/mlir-c/IR.h"),
            _clang_resource_header(resolved, int(expected_version.split(".")[0])),
        )
        link_closure, link_libraries = _llvm_link_closure(
            resolved, llvm_config, probe_timeout=probe_timeout, layout=layout
        )
        host_linker_path = tools[3][1]
        link_probe = _link_probe_identity(resolved, host_linker_path, link_closure)
        needs_link_probe = not (require_attestation and content_policy == "cached")
        probe_on_source_build = (
            needs_link_probe
            and defer_link_probe
            and content_policy == "cached"
            and probe_timeout is None
        )
        if needs_link_probe and not probe_on_source_build:
            link_probe = _compile_link_probe(
                resolved,
                tools[2][1],
                host_linker_path,
                link_closure,
                environ=environ,
                probe_timeout=probe_timeout,
            )
        lib_dir = resolved / "lib"
        library_files = tuple(path for path in lib_dir.iterdir() if path.is_file())

        def library_family(name: str) -> tuple[Path, ...]:
            family = tuple(
                sorted(path for path in library_files if name in path.name.lower())
            )
            if not family:
                raise LlvmToolchainConfigError(
                    f"{name.upper()} libraries are missing from {lib_dir}"
                )
            return family

        library_families = tuple(
            library_family(name) for name in ("llvm", "mlir", "polly", "lld")
        )
        required_libraries = tuple(
            sorted(
                {
                    *link_libraries,
                    *(path for family in library_families for path in family),
                }
            )
        )
        content_paths = _content_paths(resolved, required_libraries)
        content_facts, content_digest = _content_manifest(
            resolved,
            content_paths,
            hash_contents=content_policy == "full",
        )
        library_names = {
            path.relative_to(resolved).as_posix() for path in required_libraries
        }
        library_facts = tuple(
            LlvmLibraryFact(path=fact.path, size=fact.size, mtime_ns=fact.mtime_ns)
            for fact in content_facts
            if fact.path in library_names
        )

        def inspect_tool(
            item: tuple[str, Path],
        ) -> tuple[LlvmToolVersionFact, StableRegularFileIdentity]:
            role, path = item
            if role == "llvm-config":
                return (
                    _llvm_version_fact(
                        resolved, role, path, actual_version, config_identity
                    ),
                    config_identity,
                )
            return _tool_version_fact_and_identity(
                resolved,
                role,
                path,
                expected_version=expected_version,
                exact_version=True,
                probe_timeout=probe_timeout,
            )

        with ThreadPoolExecutor(max_workers=len(tools)) as executor:
            observed_tools = tuple(executor.map(inspect_tool, tools))
        tool_versions = tuple(fact for fact, _identity in observed_tools)
        deferred_link_probe = None
        if probe_on_source_build:
            deferred_link_probe = LlvmSdkLinkProbe(
                resolved,
                ProbeTool.from_identity(tools[2][1], observed_tools[2][1]),
                ProbeTool.from_identity(host_linker_path, observed_tools[3][1]),
                link_closure,
                ProcessEnvironment(os.environ if environ is None else environ),
            )

        def asset_identity(path: Path) -> str:
            try:
                return str(path.relative_to(resolved)).replace("\\", "/")
            except ValueError:
                return f"external:{path}"

        assets = tuple(
            sorted(
                asset_identity(path)
                for path in (
                    *(path for _role, path in tools),
                    *directories,
                    *sdk_sentinels,
                    *required_libraries,
                    *link_libraries,
                )
            )
        )
        if require_attestation:
            path = llvm_attestation_path(resolved)
            try:
                payload = json.loads(path.read_text(encoding="utf-8"))
            except (OSError, json.JSONDecodeError) as exc:
                raise LlvmToolchainConfigError(
                    f"managed LLVM/MLIR prefix lacks a valid attestation: {path}: {exc}"
                ) from exc
            # The checkout's architecture contract is satisfied, not matched:
            # one shared toolchain serves every checkout whose required targets
            # (`expected_targets`, checked against llvm-config above) and
            # projects it carries, so publishing a superset SDK never breaks a
            # lane on an older or newer contract (HF-989). The attested
            # contract digest stays provenance only.
            attested_config = payload.get("build_config")
            attested_projects = (
                set(attested_config.get("projects") or ())
                if isinstance(attested_config, Mapping)
                else set()
            )
            missing_projects = sorted(
                set(contract.required_projects) - attested_projects
            )
            if missing_projects:
                raise LlvmToolchainConfigError(
                    f"managed LLVM/MLIR toolchain at {resolved} does not satisfy this "
                    f"checkout's architecture contract: missing projects "
                    f"{missing_projects}; rebuild it with `python tools/bootstrap_llvm.py`."
                )
            expected = {
                "schema": LLVM_ATTESTATION_SCHEMA,
                "version": actual_version,
                "prefix": str(resolved),
                "llvm_config": str(llvm_config),
                "targets": list(built_targets),
                "assets": list(assets),
                "tool_versions": [asdict(fact) for fact in tool_versions],
                "library_facts": [asdict(fact) for fact in library_facts],
                "link_closure": list(link_closure),
                "link_probe": list(link_probe),
                "release": asdict(release) if release is not None else None,
                "custody": _llvm_attestation_custody(
                    root, resolved, release, environ=environ, cwd=cwd
                ),
                "build_config": {
                    "projects": sorted(attested_projects),
                    "targets": list(built_targets),
                    "build_type": canonical_llvm_build_type(root),
                },
            }
            mismatches = {
                key: (payload.get(key), value)
                for key, value in expected.items()
                if payload.get(key) != value
            }
            if mismatches:
                details = "; ".join(
                    f"{key}: attested={_attestation_value_summary(attested)} "
                    f"live={_attestation_value_summary(live)}"
                    for key, (attested, live) in mismatches.items()
                )
                # Custody depends on the toolchain selection, so a prefix attested
                # under another selection drifts without any byte changing.
                raise LlvmToolchainConfigError(
                    f"managed LLVM/MLIR attestation drift at {path}: {details}. "
                    "Re-attest an unchanged prefix under the selection that uses it "
                    "with `python tools/bootstrap_llvm.py --reattest`; it refuses "
                    "changed content, which needs a rebuild."
                )
            attested_content = payload.get("content_facts")
            attested_digest = payload.get("content_digest")
            if not isinstance(attested_content, list) or not isinstance(
                attested_digest, str
            ):
                raise LlvmToolchainConfigError(
                    f"managed LLVM/MLIR attestation lacks content proof: {path}"
                )
            live_metadata = [
                {
                    "path": fact.path,
                    "size": fact.size,
                    "mtime_ns": fact.mtime_ns,
                    "change_ns": fact.change_ns,
                }
                for fact in content_facts
            ]
            attested_metadata = [
                {
                    key: fact.get(key)
                    for key in ("path", "size", "mtime_ns", "change_ns")
                }
                for fact in attested_content
                if isinstance(fact, dict)
            ]
            metadata_is_trusted = os.name != "nt" or all(
                fact.change_ns is not None for fact in content_facts
            )
            content_metadata_matches = (
                metadata_is_trusted and live_metadata == attested_metadata
            )
            if content_policy == "full" or not content_metadata_matches:
                if content_digest is None:
                    content_facts, content_digest = _content_manifest(
                        resolved,
                        content_paths,
                        hash_contents=True,
                    )
                if content_digest != attested_digest:
                    raise LlvmToolchainConfigError(
                        f"managed LLVM/MLIR content digest drift at {path}: "
                        f"live={content_digest} attested={attested_digest}"
                    )
                if [asdict(fact) for fact in content_facts] != attested_content:
                    raise LlvmToolchainConfigError(
                        f"managed LLVM/MLIR content metadata drift at {path}"
                    )
            attested_projects = set(payload.get("projects", ()))
            required_projects = set(contract.required_projects)
            if not required_projects.issubset(attested_projects):
                raise LlvmToolchainConfigError(
                    "managed LLVM/MLIR attestation omits projects "
                    f"{sorted(required_projects - attested_projects)}"
                )
        verify_stable_regular_file_identity(
            config_identity, label="LLVM configuration authority"
        )
        if require_attestation:
            from molt.checkout_state import record_toolchain_use

            record_toolchain_use(resolved)
        return LlvmPrefixVerification(
            prefix=resolved,
            llvm_config=llvm_config,
            version=actual_version,
            host_target=host_target,
            targets=built_targets,
            assets=assets,
            tool_versions=tool_versions,
            library_facts=library_facts,
            content_facts=content_facts,
            content_digest=content_digest,
            link_closure=link_closure,
            link_probe=link_probe,
            release=release,
            deferred_link_probe=deferred_link_probe,
        )


def write_llvm_toolchain_attestation(
    root: Path,
    verification: LlvmPrefixVerification,
    *,
    projects: tuple[str, ...],
    build_type: str | None = None,
    published_prefix: Path | None = None,
) -> Path:
    """Atomically publish proof for a completely verified managed prefix."""

    if verification.deferred_link_probe is not None:
        raise LlvmToolchainConfigError("cannot attest an unprobed LLVM/MLIR prefix")
    from molt.checkout_state import toolchain_state_use

    with toolchain_state_use((verification.prefix,)):
        contract = load_llvm_architecture_contract(root)
        missing_projects = set(contract.required_projects).difference(projects)
        if missing_projects:
            raise LlvmToolchainConfigError(
                f"cannot attest incomplete LLVM/MLIR prefix; missing projects {sorted(missing_projects)}"
            )
        release = verification.release
        if release is not None:
            mismatched_versions = {
                fact.role: fact.version
                for fact in verification.tool_versions
                if fact.version != release.version
            }
            if verification.version != release.version or mismatched_versions:
                raise LlvmToolchainConfigError(
                    "cannot bind a canonical LLVM release record to mixed patch versions: "
                    f"release={release.version} llvm-config={verification.version} "
                    f"tools={mismatched_versions}"
                )
        content_facts = verification.content_facts
        content_digest = verification.content_digest
        content_paths = _content_paths(
            verification.prefix,
            tuple(
                verification.prefix / fact.path for fact in verification.library_facts
            ),
        )
        rehashed_for_publication = False
        if content_digest is None or any(not fact.sha256 for fact in content_facts):
            content_facts, content_digest = _content_manifest(
                verification.prefix,
                content_paths,
                hash_contents=True,
            )
            rehashed_for_publication = True
        if content_digest is None:
            raise LlvmToolchainConfigError(
                "cannot attest LLVM/MLIR prefix without a complete content digest"
            )
        if not rehashed_for_publication:
            current_metadata, _unused = _content_manifest(
                verification.prefix,
                content_paths,
                hash_contents=False,
            )

            def metadata(facts: tuple[LlvmContentFact, ...]) -> list[dict[str, object]]:
                return [
                    {
                        "path": fact.path,
                        "size": fact.size,
                        "mtime_ns": fact.mtime_ns,
                        "change_ns": fact.change_ns,
                    }
                    for fact in facts
                ]

            metadata_is_trusted = os.name != "nt" or all(
                fact.change_ns is not None for fact in current_metadata
            )
            if not metadata_is_trusted or metadata(current_metadata) != metadata(
                content_facts
            ):
                current_facts, current_digest = _content_manifest(
                    verification.prefix,
                    content_paths,
                    hash_contents=True,
                )
                if current_digest != content_digest or [
                    asdict(fact) for fact in current_facts
                ] != [asdict(fact) for fact in content_facts]:
                    raise LlvmToolchainConfigError(
                        "LLVM/MLIR content changed before attestation publication"
                    )
        for fact in verification.tool_versions:
            tool = verification.prefix / fact.path
            stat = tool.stat()
            digest = _sha256_file(tool)
            if stat.st_size != fact.size or digest != fact.sha256:
                raise LlvmToolchainConfigError(
                    f"required LLVM tool changed before attestation publication: {tool}"
                )
        content_by_path = {fact.path: fact for fact in content_facts}
        for fact in verification.library_facts:
            content = content_by_path.get(fact.path)
            if (
                content is None
                or content.size != fact.size
                or content.mtime_ns != fact.mtime_ns
            ):
                raise LlvmToolchainConfigError(
                    "required LLVM/MLIR library changed before attestation publication: "
                    f"{verification.prefix / fact.path}"
                )
        attested_prefix = (
            published_prefix.expanduser().resolve()
            if published_prefix is not None
            else verification.prefix
        )
        resolved_build_type = build_type or canonical_llvm_build_type(root)
        custody = _llvm_attestation_custody(root, attested_prefix, release)
        if custody == "canonical-managed-release":
            expected_projects = set(contract.required_projects)
            expected_targets = set(required_llvm_targets_for_host(root))
            if set(projects) != expected_projects:
                raise LlvmToolchainConfigError(
                    "canonical LLVM project set must match exactly: "
                    f"expected={sorted(expected_projects)} found={sorted(projects)}"
                )
            missing_targets = sorted(expected_targets.difference(verification.targets))
            if missing_targets:
                raise LlvmToolchainConfigError(
                    "canonical LLVM target set is missing required targets: "
                    f"missing={missing_targets} found={list(verification.targets)}"
                )
            expected_build_type = canonical_llvm_build_type(root)
            if resolved_build_type != expected_build_type:
                raise LlvmToolchainConfigError(
                    "canonical LLVM build type must match the release manifest: "
                    f"expected={expected_build_type} found={resolved_build_type}"
                )
        llvm_config_relative = verification.llvm_config.relative_to(verification.prefix)
        payload = {
            "schema": LLVM_ATTESTATION_SCHEMA,
            "architecture_contract_sha256": contract.digest,
            "version": verification.version,
            "prefix": str(attested_prefix),
            "projects": sorted(projects),
            "targets": list(verification.targets),
            "assets": list(verification.assets),
            "tool_versions": [asdict(fact) for fact in verification.tool_versions],
            "library_facts": [asdict(fact) for fact in verification.library_facts],
            "content_facts": [asdict(fact) for fact in content_facts],
            "content_digest": content_digest,
            "link_closure": list(verification.link_closure),
            "link_probe": list(verification.link_probe),
            "release": (asdict(release) if release is not None else None),
            "custody": custody,
            "build_config": {
                "projects": sorted(projects),
                "targets": list(verification.targets),
                "build_type": resolved_build_type,
            },
            "llvm_config": str(attested_prefix / llvm_config_relative),
        }
        path = llvm_attestation_path(verification.prefix)
        tmp = staged_file_path(path, purpose="llvm-attestation")
        path.parent.mkdir(parents=True, exist_ok=True)
        try:
            with tmp.open("w", encoding="utf-8") as handle:
                json.dump(payload, handle, indent=2, sort_keys=True)
                handle.write("\n")
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(tmp, path)
        finally:
            if tmp.exists():
                tmp.unlink()
        return path


def _llvm_config_version(
    executable: str, *, probe_timeout: Callable[[float], float] | None = None
) -> tuple[int, int, str]:
    timeout = 15 if probe_timeout is None else probe_timeout(15)
    try:
        result = subprocess.run(
            [executable, "--version"],
            check=True,
            capture_output=True,
            text=True,
            timeout=timeout,
            encoding="utf-8",
        )
    except (OSError, subprocess.SubprocessError) as exc:
        raise LlvmToolchainConfigError(
            f"could not query LLVM/MLIR toolchain version from {executable}: {exc}"
        ) from exc
    rendered = result.stdout.strip()
    match = re.match(r"^(\d+)\.(\d+)(?:\.|$)", rendered)
    if match is None:
        raise LlvmToolchainConfigError(
            f"llvm-config returned an invalid version {rendered!r}: {executable}"
        )
    return int(match.group(1)), int(match.group(2)), rendered


def resolve_llvm_toolchain_prefix(
    root: Path,
    *,
    environ: Mapping[str, str] | None = None,
) -> Path | None:
    """Resolve the prefix reported by the canonical discovery authority."""

    discovery = discover_llvm_toolchain(root, environ=environ)
    return None if discovery is None else discovery.prefix


def verify_available_llvm_toolchain(
    root: Path,
    *,
    environ: Mapping[str, str] | None = None,
    cwd: Path | None = None,
    content_policy: Literal["cached", "full"] = "cached",
    defer_link_probe: bool = False,
    probe_timeout: Callable[[float], float] | None = None,
) -> LlvmPrefixVerification | None:
    """Discover and verify the complete host LLVM/MLIR/LLD/Polly SDK."""

    discovery = discover_llvm_toolchain(
        root, environ=environ, cwd=cwd, probe_timeout=probe_timeout
    )
    if discovery is None:
        return None
    pin = required_llvm_backend_pin(root)
    assert pin is not None
    release = llvm_release(pin.default_release, root)
    managed = (
        _llvm_attestation_custody(
            root, discovery.prefix, release, environ=environ, cwd=cwd
        )
        == "canonical-managed-release"
    )
    return verify_llvm_toolchain_prefix(
        root,
        discovery.prefix,
        version=pin.default_release,
        expected_targets=required_llvm_targets_for_host(root),
        require_attestation=managed,
        llvm_config_override=discovery.llvm_config,
        content_policy=content_policy,
        defer_link_probe=defer_link_probe,
        environ=environ,
        cwd=cwd,
        probe_timeout=probe_timeout,
    )


def _explicit_wasm_tool(
    raw: str,
    *,
    selector: str,
    environment: Mapping[str, str],
    cwd: Path | None = None,
) -> Path:
    """Resolve one role-selected executable without consulting ambient state."""

    direct = expand_user_path(raw, environment=environment)
    if not direct.is_absolute():
        direct = (Path.cwd() if cwd is None else cwd) / direct
    if direct.is_file():
        candidate = direct.absolute()
    else:
        try:
            argv = _llvm_config_tokens(raw)
        except ValueError as exc:
            raise LlvmToolchainConfigError(
                f"{selector} is not a valid executable selection: {exc}"
            ) from exc
        if len(argv) != 1:
            raise LlvmToolchainConfigError(
                f"{selector} must select one executable without arguments"
            )
        selected = argv[0]
        selected_path = expand_user_path(selected, environment=environment)
        if selected_path.is_absolute() or "/" in selected or "\\" in selected:
            if not selected_path.is_absolute():
                selected_path = (Path.cwd() if cwd is None else cwd) / selected_path
            candidate = selected_path.absolute()
        else:
            resolved = find_executable(selected, environment=environment, cwd=cwd)
            if resolved is None:
                raise LlvmToolchainConfigError(
                    f"{selector} executable is unavailable: {selected}"
                )
            candidate = resolved.absolute()
    if not candidate.is_file():
        raise LlvmToolchainConfigError(
            f"{selector} executable is unavailable: {candidate}"
        )
    return candidate


def resolve_wasi_sdk_tool(
    root: Path,
    role: Literal["wasm-ld", "llvm-nm", "clang", "clang++"],
    *,
    environ: Mapping[str, str] | None = None,
    cwd: Path | None = None,
) -> Path:
    """Select an explicit role tool or a provisioned SDK; never install one.

    Selection preserves the lexical driver name. Managed generation facts come
    from the provision receipt; external tools retain live execution custody.
    """
    if role in {"clang", "clang++"}:
        installation = selected_wasi_sdk_installation(root, environ=environ, cwd=cwd)
        if installation is None:
            raise LlvmToolchainConfigError(
                "the pinned WASI SDK is missing; run tools/provision_wasi_sdk.py"
            )
        selected = (
            installation.sdk / "bin" / executable_filename(role, installation.asset.id)
        )
        if not selected.is_file() or not selected.resolve(strict=True).is_relative_to(
            installation.sdk
        ):
            raise LlvmToolchainConfigError(
                f"selected SDK compiler entrypoint is unavailable: {selected}"
            )
        return selected
    selectors = {"wasm-ld": "MOLT_WASM_LD", "llvm-nm": "MOLT_LLVM_NM"}
    if role not in selectors:
        raise LlvmToolchainConfigError(f"unsupported WASI SDK role: {role}")
    environment = ProcessEnvironment(os.environ if environ is None else environ)
    selector = selectors[role]
    configured = environment.get(selector, "").strip()
    if configured:
        selected = _explicit_wasm_tool(
            configured, selector=selector, environment=environment, cwd=cwd
        )
    else:
        prefix = selected_wasi_sdk_prefix(root, environ=environment, cwd=cwd)
        if not prefix.exists():
            raise LlvmToolchainConfigError(
                f"WebAssembly {role} is unavailable: no wasi-sdk is provisioned at "
                f"{prefix}; run {sys.executable} tools/provision_wasi_sdk.py or set "
                f"{selector} to the SDK's {role}"
            )
        installation = load_wasi_sdk_installation(root, prefix, verify_tree=False)
        selected = installation.wasm_ld if role == "wasm-ld" else installation.llvm_nm
    try:
        selected.resolve(strict=True)
    except (OSError, RuntimeError) as exc:
        raise LlvmToolchainConfigError(
            f"selected {role} entrypoint cannot be resolved: {selected}: {exc}"
        ) from exc
    if role == "wasm-ld" and not executable_selects_linker_role(selected, "wasm-ld"):
        raise LlvmToolchainConfigError(
            f"{selector} does not select a wasm-ld entrypoint: {selected}"
        )
    if role == "llvm-nm" and not re.fullmatch(
        r"llvm-nm(?:-?\d+)?", selected.name.lower().removesuffix(".exe")
    ):
        raise LlvmToolchainConfigError(
            "MOLT_LLVM_NM must select an llvm-nm entrypoint, not a generic native "
            f"symbol reader: {selected}"
        )
    return selected


def managed_wasm_llvm_nm(
    root: Path,
    path: Path,
    *,
    environ: Mapping[str, str] | None = None,
) -> WasmLlvmNmVerification[WasiSdkInstallation] | None:
    """Project an already selected reader; external readers keep live custody."""
    environment = ProcessEnvironment(os.environ if environ is None else environ)
    if not (environment.get("WASI_SDK_PATH") or environment.get("WASI_SDK_PREFIX")):
        from molt.dx import selected_toolchain_contains

        if not selected_toolchain_contains(root, path, environment):
            return None
    prefix = selected_wasi_sdk_prefix(root, environ=environment)
    asset = wasi_sdk_host_asset(root)
    canonical_entrypoint = path.parent.resolve(strict=True) / path.name
    canonical_prefix = prefix.resolve(strict=False)
    if (
        canonical_entrypoint
        != canonical_prefix
        / SDK_DIRNAME
        / "bin"
        / executable_filename("llvm-nm", asset.id)
    ):
        return None
    installation = load_wasi_sdk_installation(root, prefix, verify_tree=False)
    fact = installation.tool_fact("llvm-nm")
    return WasmLlvmNmVerification(
        path=path,
        fact=LlvmToolVersionFact(
            "llvm-nm",
            fact["path"],
            installation.asset.llvm_version,
            fact["size"],
            fact["sha256"],
        ),
        executable_identity=installation,
    )


def verify_wasm_llvm_nm(
    root: Path,
    *,
    environ: Mapping[str, str] | None = None,
) -> WasmLlvmNmVerification[StableRegularFileIdentity | WasiSdkInstallation]:
    """Verify the sole LLVM symbol reader admitted for WebAssembly artifacts.

    The manifest-owned wasi-sdk owns every WebAssembly tool, so the reader must
    identify exactly the SDK's LLVM producer release. Managed readers use the
    selected receipt; external readers prove their actual version and bytes.
    ``MOLT_LLVM_NM`` selects it
    explicitly; otherwise the SDK provisioned under checkout custody supplies it.
    Lookup never provisions.
    """

    environment = ProcessEnvironment(os.environ if environ is None else environ)
    llvm_nm = resolve_wasi_sdk_tool(root, "llvm-nm", environ=environment)
    if managed := managed_wasm_llvm_nm(root, llvm_nm, environ=environment):
        return managed
    asset = wasi_sdk_host_asset(root)
    return verify_selected_wasm_llvm_nm(llvm_nm, expected_version=asset.llvm_version)


def verify_selected_wasm_llvm_nm(
    llvm_nm: Path,
    *,
    expected_version: str,
) -> WasmLlvmNmVerification[StableRegularFileIdentity]:
    """Version and capture the exact llvm-nm selected by the role authority."""
    fact, executable_identity = _tool_version_fact_and_identity(
        llvm_nm.absolute().parent.parent,
        "llvm-nm",
        llvm_nm,
        expected_version=expected_version,
        exact_version=True,
    )
    return WasmLlvmNmVerification(
        path=llvm_nm,
        fact=fact,
        executable_identity=executable_identity,
    )


def verify_wasm_ci_toolchain(
    root: Path,
    wasi_sdk: Path,
) -> WasmCiToolchainVerification:
    """Verify one provisioned wasi-sdk as the complete WebAssembly tool family.

    The complete LLVM/MLIR SDK verifier remains the authority for native and
    MLIR jobs at its own release. WebAssembly linking and symbol inspection use
    the SDK's linker, llvm-nm, and sysroot, all at the SDK's LLVM producer
    release, after the whole tree matches its provision receipt.
    """

    installation = load_wasi_sdk_installation(root, wasi_sdk, verify_tree=True)
    asset = installation.asset
    wasm_ld_fact = _tool_version_fact(
        installation.sdk,
        "wasm-ld",
        installation.wasm_ld,
        expected_version=asset.llvm_version,
        exact_version=True,
    )
    llvm_nm_verification = verify_selected_wasm_llvm_nm(
        installation.llvm_nm,
        expected_version=asset.llvm_version,
    )
    return WasmCiToolchainVerification(
        installation=installation,
        wasm_ld_fact=wasm_ld_fact,
        llvm_nm_fact=llvm_nm_verification.fact,
        sdk_version=asset.sdk_version,
        llvm_version=asset.llvm_version,
        sysroot_assets=(
            "include/wasm32-wasip1/errno.h",
            "lib/wasm32-wasip1/libc.a",
            "lib/wasm32-wasip1/libc-printscan-long-double.a",
            "lib/wasm32-wasip1/crt1-command.o",
            "lib/wasm32-wasip1/crt1-reactor.o",
        ),
    )


def wasm_toolchain_environment_keys() -> tuple[str, ...]:
    """Every variable ``project_wasm_toolchain_environment`` can set.

    A test that selects its own SDK clears exactly these, so a shell that
    carries the real SDK's projection (a DX shell, ``tools/toolchain_env.py``)
    cannot leak a selector such as ``MOLT_LLVM_NM`` into it.
    """

    keys = [
        "MOLT_WASI_SYSROOT",
        "WASI_SYSROOT",
        "WASI_SDK_PATH",
        "MOLT_WASM_LD",
        "MOLT_LLVM_NM",
        WASI_C_ABI_PLAN_ENV,
    ]
    for target in SDK_CARGO_TARGETS:
        cargo_target = target.upper().replace("-", "_")
        keys += [f"CARGO_TARGET_{cargo_target}_LINKER"]
        keys += [f"CARGO_TARGET_{cargo_target}_RUSTFLAGS"]
        for spelling in (target, target.replace("-", "_")):
            keys += [f"{role}_{spelling}" for role, _name in SDK_CARGO_TOOLS]
            keys += [f"{role}_{spelling}" for role in ("CFLAGS", "CXXFLAGS")]
    return tuple(dict.fromkeys(keys))


def project_wasm_toolchain_environment(
    installation: WasiSdkInstallation,
    *,
    environ: Mapping[str, str] | None = None,
    rust_target: str | None = None,
) -> ProcessEnvironment:
    """Project one admitted SDK to every shared WASM resolver.

    Local builds, CI, and the proof queue all select WebAssembly tools through
    this projection. Tools execute in place with their adjacent resources and
    libraries intact. Rust linker and C-runtime flags require an explicit target;
    tool availability alone must not change an unrelated Rust command's ABI.
    Native PATH and compiler policy remain intact.
    """

    if rust_target is not None and rust_target not in SDK_CARGO_TARGETS:
        raise LlvmToolchainConfigError(
            "WASI C-runtime projection requires a supported explicit Rust target"
        )
    result = ProcessEnvironmentBuilder(os.environ if environ is None else environ)
    sysroot = str(installation.sysroot)
    result["MOLT_WASI_SYSROOT"] = sysroot
    result["WASI_SYSROOT"] = sysroot
    result["WASI_SDK_PATH"] = str(installation.sdk)
    result["MOLT_WASM_LD"] = str(installation.wasm_ld)
    result["MOLT_LLVM_NM"] = str(installation.llvm_nm)
    plan = wasi_c_abi_plan(installation)
    result[WASI_C_ABI_PLAN_ENV] = plan.encode()
    if rust_target is not None:
        # An explicit C-ABI consumer replaces Rust's bundled libc/CRT with
        # the selected SDK; pure Rust commands retain their own startup.
        cargo_target = rust_target.upper().replace("-", "_")
        result[f"CARGO_TARGET_{cargo_target}_LINKER"] = str(installation.wasm_ld)
        key = f"CARGO_TARGET_{cargo_target}_RUSTFLAGS"
        rule = FlagStringRule.CARGO_LIST
        result[key] = rule.encode(
            plan.rustflags(rule.decode(result.get(key, ""))), variable=key
        )
    for target in SDK_CARGO_TARGETS:
        for spelling in (target, target.replace("-", "_")):
            for role, name in SDK_CARGO_TOOLS:
                result[f"{role}_{spelling}"] = str(
                    installation.sdk
                    / "bin"
                    / executable_filename(name, installation.asset.id)
                )
            # cc-rs executable selectors are paths, not compound commands.
            # The admitted target/sysroot must not be overridden by clang.cfg.
            for role in ("CFLAGS", "CXXFLAGS"):
                key = f"{role}_{spelling}"
                flags = result.get(key, "").strip()
                if not (
                    flags == "--no-default-config"
                    or flags.endswith(" --no-default-config")
                ):
                    flags = f"{flags} --no-default-config".lstrip()
                result[key] = flags
    return ProcessEnvironment(result)


def mlir_toolchain_environment(
    root: Path,
    *,
    environ: Mapping[str, str] | None = None,
    require: bool = True,
) -> ProcessEnvironment:
    """Verify one SDK identity and project each binding's required path shape."""

    pin = required_llvm_backend_pin(root)
    if pin is None:
        if not require:
            return ProcessEnvironment(os.environ if environ is None else environ)
        raise LlvmToolchainConfigError(
            f"could not resolve LLVM backend feature pin under {root}"
        )
    result = ProcessEnvironment(os.environ if environ is None else environ)
    verification = verify_available_llvm_toolchain(root, environ=result)
    if verification is None:
        if require:
            raise LlvmToolchainConfigError(
                "LLVM/MLIR toolchain is unavailable; run "
                f"{sys.executable} -m tools.bootstrap_llvm"
            )
        return result
    return project_llvm_toolchain_environment(root, verification, environ=result)


# The selected Xcode SDK that upstream clang and libclang need on macOS.
DARWIN_SDK_ENV_KEYS = ("DEVELOPER_DIR", "SDKROOT")


def project_llvm_toolchain_environment(
    root: Path,
    verification: LlvmPrefixVerification,
    *,
    environ: Mapping[str, str] | None = None,
    native_link_plan: LlvmNativeLinkPlan | None = None,
) -> ProcessEnvironment:
    """Project an already verified result without rescanning the SDK.

    llvm-sys names its executable-search root ``PREFIX`` and searches only its
    ``bin`` child. Split package layouts therefore receive
    ``llvm_config.parent.parent`` there, while MLIR/TableGen receive the actual
    SDK prefix reported by ``llvm-config --prefix``.
    """

    pin = required_llvm_backend_pin(root)
    if pin is None:
        raise LlvmToolchainConfigError(
            f"could not resolve LLVM backend feature pin under {root}"
        )
    if verification.version != pin.default_release:
        raise LlvmToolchainConfigError(
            "cannot project an LLVM verification from the wrong release family: "
            f"expected exactly {pin.default_release}, found {verification.version}"
        )
    result = ProcessEnvironmentBuilder(os.environ if environ is None else environ)
    prefix = verification.prefix
    llvm_config = verification.llvm_config

    prefix_text = str(prefix)
    llvm_sys_search_prefix = llvm_config.parent.parent
    result["MOLT_LLVM_PREFIX"] = prefix_text
    result[pin.env_var] = str(llvm_sys_search_prefix)
    result[mlir_sys_prefix_env_var(pin.major)] = prefix_text
    result[tablegen_prefix_env_var(pin.major)] = prefix_text
    result["LLVM_CONFIG_PATH"] = str(llvm_config)
    try:
        selected_plan = (
            select_native_llvm_link_plan(root, verification, environ=result)
            if native_link_plan is None
            else native_link_plan
        )
    except (OSError, ValueError) as exc:
        raise LlvmToolchainConfigError(
            f"native LLVM dependency selection: {exc}"
        ) from exc
    if (
        selected_plan.llvm_config != llvm_config
        or selected_plan.llvm_version != verification.version
    ):
        raise LlvmToolchainConfigError(
            "native LLVM link plan differs from selected SDK"
        )
    result[LLVM_NATIVE_LINK_PLAN_ENV] = selected_plan.environment_value()

    # The managed bin goes first even when PATH already lists it later: a
    # Homebrew LLD or clang ahead of it would otherwise win (HF-231).
    bin_text = str(prefix / "bin")
    normalized_bin = os.path.normcase(os.path.normpath(bin_text))
    path_parts = [
        part
        for part in result.get("PATH", "").split(os.pathsep)
        if part and os.path.normcase(os.path.normpath(part)) != normalized_bin
    ]
    result["PATH"] = os.pathsep.join([bin_text, *path_parts])
    if sys.platform == "darwin":
        # Upstream clang and libclang (bindgen in llvm-sys and mlir-sys) find
        # the macOS SDK only through SDKROOT, so project the selected Xcode SDK.
        # The deployment target stays a per-build policy and is not projected.
        # (platform_toolchain imports this module, so import here.)
        from molt.platform_toolchain import select_darwin_toolchain

        selected = select_darwin_toolchain(result).environment()
        for key in DARWIN_SDK_ENV_KEYS:
            result[key] = selected[key]
    return ProcessEnvironment(result)


def llvm_toolchain_environment_delta(
    root: Path,
    verification: LlvmPrefixVerification,
    *,
    environ: Mapping[str, str],
) -> dict[str, str]:
    """The variables the LLVM projection sets, at their projected values.

    CI's ``--github-env`` and ``tools/toolchain_env.py`` both export exactly
    this set, so a local shell and a hosted job see the same toolchain.
    """

    pin = required_llvm_backend_pin(root)
    if pin is None:
        raise LlvmToolchainConfigError(
            f"could not resolve LLVM backend feature pin under {root}"
        )
    projected = project_llvm_toolchain_environment(root, verification, environ=environ)
    keys = (
        "MOLT_LLVM_PREFIX",
        pin.env_var,
        mlir_sys_prefix_env_var(pin.major),
        tablegen_prefix_env_var(pin.major),
        "LLVM_CONFIG_PATH",
        LLVM_NATIVE_LINK_PLAN_ENV,
        "PATH",
        *(DARWIN_SDK_ENV_KEYS if sys.platform == "darwin" else ()),
    )
    return {key: projected[key] for key in keys}


def wasm_toolchain_environment_delta(
    installation: WasiSdkInstallation,
    *,
    environ: Mapping[str, str],
    rust_target: str | None = None,
) -> dict[str, str]:
    """The variables the WASM projection sets, at their projected values."""

    projected = project_wasm_toolchain_environment(
        installation, environ=environ, rust_target=rust_target
    )
    keys = project_wasm_toolchain_environment(
        installation, environ={}, rust_target=rust_target
    )
    return {key: projected[key] for key in keys}


def _repo_root() -> Path:
    return compiler_source_root()


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Resolve Molt's manifest-owned LLVM backend toolchain pin."
    )
    parser.add_argument("--root", type=Path, default=_repo_root())
    parser.add_argument(
        "--format",
        choices=("major", "env", "json"),
        default="major",
        help="stdout format; CI uses the default major-only output.",
    )
    parser.add_argument(
        "--github-output",
        type=Path,
        default=None,
        help="Append major/minor/env_var metadata to a GitHub Actions output file.",
    )
    parser.add_argument(
        "--github-env",
        type=Path,
        default=None,
        help="Verify the installed SDK and append its canonical environment to GITHUB_ENV.",
    )
    parser.add_argument(
        "--verify",
        action="store_true",
        help="Discover and verify the complete LLVM/MLIR/LLD/Polly developer SDK.",
    )
    parser.add_argument(
        "--verify-wasm",
        action="store_true",
        help="Verify a provisioned manifest-owned wasi-sdk (linker, llvm-nm, sysroot).",
    )
    parser.add_argument(
        "--wasi-sdk",
        type=Path,
        default=None,
        help=(
            "Identity-addressed install prefix written by "
            "tools/provision_wasi_sdk.py, verified by --verify-wasm."
        ),
    )
    parser.add_argument(
        "--wasi-rust-target",
        choices=SDK_CARGO_TARGETS,
        default=None,
        help="Explicitly select the Rust target receiving the SDK C-runtime linker and flags; default exports tools and ABI receipt only.",
    )
    args = parser.parse_args(argv)

    pin = required_llvm_backend_pin(args.root)
    if pin is None:
        print(
            f"could not resolve LLVM backend feature pin under {args.root}",
            file=sys.stderr,
        )
        return 1

    if args.github_output is not None:
        release_manifest = load_llvm_releases(args.root)
        with args.github_output.open("a", encoding="utf-8") as fh:
            fh.write(f"major={pin.major}\n")
            fh.write(f"minor={pin.minor}\n")
            fh.write(f"env_var={pin.env_var}\n")
            fh.write(f"feature={pin.inkwell_feature}\n")
            fh.write(f"release={pin.default_release}\n")
            fh.write(
                f"apt_packages={' '.join(llvm_debian_dev_packages(args.root, pin.major))}\n"
            )
            fh.write(f"apt_installer_url={release_manifest.debian_installer.url}\n")
            fh.write(
                f"apt_installer_sha256={release_manifest.debian_installer.sha256}\n"
            )
            fh.write(
                "apt_installer_provenance_url="
                f"{release_manifest.debian_installer.provenance_url}\n"
            )
            try:
                wasi = wasi_sdk_host_asset(args.root)
            except LlvmToolchainConfigError as exc:
                print(f"WASI SDK host asset is unavailable: {exc}", file=sys.stderr)
                return 2
            fh.write(f"wasi_sdk_asset={wasi.id}\n")
            fh.write(f"wasi_sdk_version={wasi.sdk_version}\n")
            fh.write(f"wasi_sdk_llvm_version={wasi.llvm_version}\n")
            fh.write(f"wasi_sdk_cache_key=wasi-sdk-{wasi.id}-{wasi.sha256}\n")
            managed = managed_llvm_paths(args.root, pin)
            fh.write(f"sdk_prefix={managed.prefix}\n")
            fh.write(f"sdk_cache_key={llvm_sdk_cache_key(args.root, pin)}\n")

    wasm_verification: WasmCiToolchainVerification | None = None
    if args.verify_wasm:
        if args.wasi_sdk is None:
            parser.error("--verify-wasm requires --wasi-sdk")
        try:
            wasm_verification = verify_wasm_ci_toolchain(args.root, args.wasi_sdk)
        except LlvmToolchainConfigError as exc:
            print(f"WASM toolchain verification failed: {exc}", file=sys.stderr)
            return 2
        if args.github_env is not None:
            delta = wasm_toolchain_environment_delta(
                wasm_verification.installation,
                environ=os.environ,
                rust_target=args.wasi_rust_target,
            )
            with args.github_env.open("a", encoding="utf-8") as fh:
                for key, value in delta.items():
                    fh.write(f"{key}={value}\n")

    verification: LlvmPrefixVerification | None = None
    if args.verify or (args.github_env is not None and not args.verify_wasm):
        try:
            verification = verify_available_llvm_toolchain(args.root)
        except LlvmToolchainConfigError as exc:
            print(f"LLVM/MLIR toolchain verification failed: {exc}", file=sys.stderr)
            return 2
        if verification is None:
            print(
                "LLVM/MLIR toolchain is unavailable; run "
                f"{llvm_bootstrap_command(pin, python=sys.executable)}",
                file=sys.stderr,
            )
            return 2
        if args.github_env is not None:
            delta = llvm_toolchain_environment_delta(
                args.root, verification, environ=os.environ
            )
            with args.github_env.open("a", encoding="utf-8") as fh:
                for key, value in delta.items():
                    fh.write(f"{key}={value}\n")

    if wasm_verification is not None and args.format == "json":
        installation = wasm_verification.installation
        print(
            json.dumps(
                {
                    "wasi_sdk_install": str(installation.prefix),
                    "wasi_sdk": str(installation.sdk),
                    "wasi_sdk_asset": asdict(installation.asset),
                    "wasi_sdk_tree_sha256": installation.tree_sha256,
                    "wasi_sdk_version": wasm_verification.sdk_version,
                    "wasi_sdk_llvm_version": wasm_verification.llvm_version,
                    "wasm_ld": str(installation.wasm_ld),
                    "wasm_ld_fact": asdict(wasm_verification.wasm_ld_fact),
                    "llvm_nm": str(installation.llvm_nm),
                    "llvm_nm_fact": asdict(wasm_verification.llvm_nm_fact),
                    "wasi_sysroot": str(installation.sysroot),
                    "wasi_sysroot_assets": list(wasm_verification.sysroot_assets),
                },
                sort_keys=True,
            )
        )
    elif verification is not None and args.format == "json":
        print(
            json.dumps(
                {
                    "prefix": str(verification.prefix),
                    "llvm_config": str(verification.llvm_config),
                    "version": verification.version,
                    "targets": list(verification.targets),
                    "tools": [asdict(fact) for fact in verification.tool_versions],
                    "library_count": len(verification.library_facts),
                    "content_digest": verification.content_digest,
                },
                sort_keys=True,
            )
        )
    elif args.format == "major":
        print(pin.major)
    elif args.format == "env":
        print(pin.env_var)
    else:
        print(json.dumps(asdict(pin) | {"env_var": pin.env_var}, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
