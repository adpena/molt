from __future__ import annotations
from tests.process_guard_common import install_module_view, run_guarded_test_process

from dataclasses import asdict, replace
from pathlib import Path

from tests.llvm_sdk_test_support import native_link_selection_fixture
import json
import hashlib
import os
import re
import sys
from types import SimpleNamespace

import pytest

from molt import llvm_toolchain
from molt.flag_strings import FlagStringRule
from molt.process_environment import (
    NameRule,
    ProcessEnvironment,
    ProcessEnvironmentBuilder,
)
from molt.llvm_toolchain import (
    LlvmToolchainConfigError,
    llvm_sys_prefix_env_var,
    mlir_sys_prefix_env_var,
    mlir_toolchain_environment,
    required_llvm_backend_pin,
    resolve_llvm_toolchain_prefix,
    tablegen_prefix_env_var,
    verify_llvm_toolchain_prefix,
    write_llvm_toolchain_attestation,
)
from molt.release_matrix import RELEASE_TARGETS, wasi_sdk_host_id
from molt.source_root import source_file_revision
from molt.toolchain_identity import stable_regular_file_identity
from molt.default_paths import SDK_DIRNAME
from molt.wasi_sdk_identity import (
    INSTALL_RECEIPT_FILENAME,
    executable_filename,
    render_wasi_sdk_install_receipt,
    wasi_sdk_tree_identity,
)
import subprocess


ROOT = Path(__file__).resolve().parents[1]
# The pinned WASI SDK, read from its one authority.
_WASI = llvm_toolchain.load_llvm_releases(ROOT).wasi_sdk
WASI_ARCHIVE = _WASI.archive_version
WASI_TAG = int(WASI_ARCHIVE.split(".", 1)[0])
WASI_SDK_VERSION = _WASI.sdk_version
WASI_LLVM = _WASI.llvm_version


def test_toolchain_bootstrap_import_does_not_load_cli_dependency_graph() -> None:
    env = {**os.environ, "PYTHONPATH": str(ROOT / "src")}
    completed = run_guarded_test_process(
        [
            sys.executable,
            "-S",
            "-c",
            "import sys; import molt.llvm_toolchain; "
            "assert not any(name == 'molt.cli' or name.startswith('molt.cli.') "
            "for name in sys.modules)",
        ],
        cwd=ROOT,
        env=env,
        check=False,
        capture_output=True,
        text=True,
    )
    assert completed.returncode == 0, completed.stderr


def test_link_probe_preserves_role_alias_and_rejects_generic_lld(
    tmp_path: Path,
) -> None:
    prefix = tmp_path / "llvm"
    bindir = prefix / "bin"
    bindir.mkdir(parents=True)
    driver = bindir / "lld"
    driver.write_bytes(b"driver")
    alias = bindir / "ld.lld"
    try:
        alias.symlink_to(driver.name)
    except OSError:
        os.link(driver, alias)

    assert llvm_toolchain._link_probe_identity(prefix, alias, ()) == (
        "language:c++17",
        "linker:bin/ld.lld",
    )
    with pytest.raises(LlvmToolchainConfigError, match="generic lld"):
        llvm_toolchain._link_probe_identity(prefix, driver, ())


def _projection_plan(verification):
    """Typed transport fixture; SDK file selection has independent controls below."""
    from molt.llvm_link_plan import LlvmLinkLibrary, LlvmNativeLinkPlan

    archive = verification.prefix / "lib" / "libLLVMProjection.a"
    return LlvmNativeLinkPlan(
        "linux",
        ("x86_64",),
        "x86_64-unknown-linux-gnu",
        {
            "architecture": "x86_64",
            "pointer_bits": 64,
            "header_bits": 64,
            "byte_order": "little",
        },
        verification.llvm_config,
        verification.version,
        verification.prefix / "bin" / "clang++",
        (LlvmLinkLibrary("static", "LLVMProjection", archive, "sdk", None),),
        None,
    )


def _write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def _write_wasi_sdk_installation(
    toolchain_root: Path,
    *,
    version_text: str = (
        f"{WASI_SDK_VERSION}\nwasi-libc: test\nllvm-version: {WASI_LLVM}\n"
    ),
    include_llvm_nm: bool = True,
) -> Path:
    """Lay out one provisioned install exactly as tools/provision_wasi_sdk.py does."""

    asset = llvm_toolchain.wasi_sdk_host_asset(ROOT)
    prefix = llvm_toolchain.wasi_sdk_install_prefix(toolchain_root, asset)
    sdk = prefix / SDK_DIRNAME
    wasm_ld_name = executable_filename("wasm-ld", asset.id)
    _write(sdk / "bin" / wasm_ld_name, "linker")
    if include_llvm_nm:
        _write(sdk / "bin" / executable_filename("llvm-nm", asset.id), "reader")
    for name in ("clang", "clang++", "llvm-ar", "llvm-ranlib"):
        _write(sdk / "bin" / executable_filename(name, asset.id), name)
    _write(sdk / "VERSION", version_text)
    sysroot = sdk / "share" / "wasi-sysroot"
    _write(sysroot / "include/wasm32-wasip1/errno.h", "#define EINVAL 28\n")
    _write(sysroot / "lib/wasm32-wasip1/libc.a", "archive")
    for name in ("libc-printscan-long-double.a", "crt1-command.o", "crt1-reactor.o"):
        _write(sysroot / "lib/wasm32-wasip1" / name, "member:" + name)
    _write(
        sdk
        / "lib/clang"
        / asset.llvm_version.split(".")[0]
        / "lib/wasm32-unknown-wasip1/libclang_rt.builtins.a",
        "compiler-rt",
    )
    (prefix / INSTALL_RECEIPT_FILENAME).write_bytes(
        render_wasi_sdk_install_receipt(
            asdict(asset), wasi_sdk_tree_identity(sdk)
        ).encode("utf-8")
    )
    return prefix


def _recording_tool_versions(seen: list[tuple[str, Path, str, bool]]):
    def verify(
        _prefix, role, path, *, expected_version, exact_version, probe_timeout=None
    ):
        seen.append((role, path, expected_version, exact_version))
        return (
            llvm_toolchain.LlvmToolVersionFact(
                role, f"bin/{path.name}", expected_version, 6, "0" * 64
            ),
            stable_regular_file_identity(path, label="test LLVM tool"),
        )

    return verify


def _write_facade(root: Path, feature_values: str) -> None:
    _write(
        root / "runtime/molt-backend/Cargo.toml",
        f"""
[package]
name = "molt-backend"
version = "0.1.0"
edition = "2024"

[features]
llvm = [{feature_values}]
""".lstrip(),
    )


def _write_native(root: Path, inkwell_features: str, llvm_sys_version: str) -> None:
    _write(
        root / "runtime/molt-backend-native/Cargo.toml",
        f"""
[package]
name = "molt-backend-native"
version = "0.1.0"
edition = "2024"

[dependencies]
llvm-sys = {{ version = "{llvm_sys_version}", optional = true }}
inkwell = {{ version = "0.9", features = [{inkwell_features}], optional = true }}
""".lstrip(),
    )
    # A checkout that pins LLVM also declares the release it selects.
    _write(
        root / "config/llvm_toolchain_releases.toml",
        (ROOT / "config/llvm_toolchain_releases.toml").read_text(encoding="utf-8"),
    )


def test_required_llvm_backend_pin_matches_current_manifest() -> None:
    pin = required_llvm_backend_pin(ROOT)

    assert pin is not None
    assert pin.major == 22
    assert pin.minor == 1
    assert pin.inkwell_feature == "llvm22-1"
    assert pin.env_var == "LLVM_SYS_221_PREFIX"
    assert pin.default_release == "22.1.8"


def test_llvm_sys_prefix_env_var_uses_major_and_minor() -> None:
    assert llvm_sys_prefix_env_var(22, 1) == "LLVM_SYS_221_PREFIX"
    assert llvm_sys_prefix_env_var(19, 0) == "LLVM_SYS_190_PREFIX"
    assert mlir_sys_prefix_env_var(22) == "MLIR_SYS_220_PREFIX"
    assert tablegen_prefix_env_var(22) == "TABLEGEN_220_PREFIX"


def test_mlir_environment_projects_one_prefix_to_every_binding(
    tmp_path: Path,
    monkeypatch,
) -> None:
    # Prefix mapping only; the darwin SDK projection has its own test.
    install_module_view(monkeypatch, "sys", sys, llvm_toolchain, platform="linux")
    monkeypatch.setattr(
        llvm_toolchain,
        "select_native_llvm_link_plan",
        lambda _root, verification, **_kwargs: _projection_plan(verification),
    )
    _write_facade(tmp_path, '"molt-backend-native/llvm"')
    _write_native(tmp_path, '"llvm22-1"', "221.0.1")
    _write(
        tmp_path / "config/llvm_toolchain_releases.toml",
        (ROOT / "config/llvm_toolchain_releases.toml").read_text(encoding="utf-8"),
    )
    prefix = tmp_path / "llvm 22"
    llvm_config = prefix / "bin" / "llvm-config.exe"
    _write(llvm_config, "")
    monkeypatch.setattr(
        "molt.llvm_toolchain.discover_llvm_toolchain",
        lambda *_args, **_kwargs: SimpleNamespace(
            llvm_config=llvm_config.resolve(),
            prefix=prefix.resolve(),
            version="22.1.8",
        ),
    )
    monkeypatch.setattr(
        "molt.llvm_toolchain.verify_llvm_toolchain_prefix",
        lambda *_args, **_kwargs: SimpleNamespace(
            llvm_config=llvm_config,
            prefix=prefix.resolve(),
            version="22.1.8",
        ),
    )
    monkeypatch.setattr(
        "molt.llvm_toolchain.required_llvm_targets_for_host",
        lambda _root: ("X86", "WebAssembly"),
    )

    env = mlir_toolchain_environment(
        tmp_path,
        environ={"MOLT_LLVM_PREFIX": str(prefix), "PATH": "system-bin"},
    )

    assert env["MOLT_LLVM_PREFIX"] == str(prefix.resolve())
    assert env["LLVM_SYS_221_PREFIX"] == str(prefix.resolve())
    assert env["MLIR_SYS_220_PREFIX"] == str(prefix.resolve())
    assert env["TABLEGEN_220_PREFIX"] == str(prefix.resolve())
    assert env["LLVM_CONFIG_PATH"] == str(llvm_config.resolve())
    assert env["PATH"].split(os.pathsep)[0] == str((prefix / "bin").resolve())


def test_mlir_environment_rejects_wrong_llvm_version(
    tmp_path: Path,
    monkeypatch,
) -> None:
    _write_facade(tmp_path, '"molt-backend-native/llvm"')
    _write_native(tmp_path, '"llvm22-1"', "221.0.1")
    _write(
        tmp_path / "config/llvm_toolchain_releases.toml",
        (ROOT / "config/llvm_toolchain_releases.toml").read_text(encoding="utf-8"),
    )
    prefix = tmp_path / "llvm 21"
    llvm_config = prefix / "bin" / "llvm-config.exe"
    _write(llvm_config, "")
    monkeypatch.setattr(
        "molt.llvm_toolchain.discover_llvm_toolchain",
        lambda *_args, **_kwargs: SimpleNamespace(
            llvm_config=llvm_config.resolve(),
            prefix=prefix.resolve(),
            version="21.1.8",
        ),
    )

    def reject_version(*_args, **_kwargs):
        raise LlvmToolchainConfigError("does not match")

    monkeypatch.setattr(
        "molt.llvm_toolchain.verify_llvm_toolchain_prefix",
        reject_version,
    )
    monkeypatch.setattr(
        "molt.llvm_toolchain.required_llvm_targets_for_host",
        lambda _root: ("X86", "WebAssembly"),
    )

    with pytest.raises(LlvmToolchainConfigError, match="does not match"):
        mlir_toolchain_environment(
            tmp_path,
            environ={"MOLT_LLVM_PREFIX": str(prefix)},
        )


def test_llvm_prefix_resolution_rejects_split_binding_families(
    tmp_path: Path,
) -> None:
    _write_facade(tmp_path, '"molt-backend-native/llvm"')
    _write_native(tmp_path, '"llvm22-1"', "221.0.1")

    with pytest.raises(LlvmToolchainConfigError, match="prefix authorities disagree"):
        resolve_llvm_toolchain_prefix(
            tmp_path,
            environ={
                "MOLT_LLVM_PREFIX": str(tmp_path / "llvm-a"),
                "MLIR_SYS_220_PREFIX": str(tmp_path / "llvm-b"),
            },
        )


@pytest.mark.parametrize("name_rule", [NameRule.EXACT, NameRule.WINDOWS])
def test_discovery_accepts_versioned_llvm_config_outside_matching_prefix(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, name_rule
) -> None:
    _write_facade(tmp_path, '"molt-backend-native/llvm"')
    _write_native(tmp_path, '"llvm22-1"', "221.0.1")
    prefix = tmp_path / "usr" / "lib" / "llvm-22"
    external_config = (
        tmp_path
        / "usr"
        / "bin"
        / ("llvm-config-22.exe" if os.name == "nt" else "llvm-config-22")
    )
    _write(external_config, "")
    external_config.chmod(0o755)
    monkeypatch.setattr(
        llvm_toolchain,
        "_llvm_config_version",
        lambda _path, *, probe_timeout=None: (22, 1, "22.1.8"),
    )
    monkeypatch.setattr(
        llvm_toolchain,
        "_llvm_config_prefix",
        lambda _path, *, probe_timeout=None: prefix.resolve(),
    )

    discovery = llvm_toolchain.discover_llvm_toolchain(
        tmp_path,
        environ=ProcessEnvironment(
            {
                "LLVM_SYS_221_PREFIX": str(prefix),
                "PATH" if name_rule is NameRule.EXACT else "Path": str(
                    external_config.parent
                ),
                "PATHEXT": ".EXE",
            },
            rule=name_rule,
        ),
    )

    assert discovery is not None
    assert discovery.prefix == prefix.resolve()
    assert discovery.llvm_config == external_config.resolve()
    assert discovery.source == "PATH"


@pytest.mark.parametrize(
    "selection", ["LLVM_CONFIG_PATH", "MOLT_LLVM_PREFIX", "LLVM_SYS_221_PREFIX"]
)
def test_missing_managed_pin_refuses_matching_homebrew_without_explicit_selection(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, selection: str
) -> None:
    _write_facade(tmp_path, '"molt-backend-native/llvm"')
    _write_native(tmp_path, '"llvm22-1"', "221.0.1")
    pin = required_llvm_backend_pin(tmp_path)
    assert pin is not None
    managed = tmp_path / "managed" / "toolchains" / "llvm-22.1.8"
    homebrew = tmp_path / "homebrew" / "opt" / "llvm@22"
    config = homebrew / "bin" / llvm_toolchain.llvm_config_names(pin)[0]
    _write(config, "version-matching external llvm-config")
    config.chmod(0o755)
    monkeypatch.setattr(
        llvm_toolchain, "managed_llvm_prefix", lambda *_args, **_kwargs: managed
    )
    probes = []

    def version(path, *, probe_timeout=None):
        assert Path(path) == config.resolve()
        probes.append(path)
        return 22, 1, "22.1.8"

    monkeypatch.setattr(llvm_toolchain, "_llvm_config_version", version)
    monkeypatch.setattr(
        llvm_toolchain,
        "_llvm_config_prefix",
        lambda _path, *, probe_timeout=None: homebrew.resolve(),
    )
    env = {"PATH": str(config.parent), "PATHEXT": ".EXE"}
    explicit = llvm_toolchain.discover_llvm_toolchain(
        tmp_path,
        environ={
            **env,
            selection: str(config if selection == "LLVM_CONFIG_PATH" else homebrew),
        },
    )
    assert explicit is not None and explicit.prefix == homebrew.resolve()
    assert probes and not managed.exists()
    probes.clear()

    with pytest.raises(llvm_toolchain.LlvmManagedToolchainMissingError) as caught:
        llvm_toolchain.verify_available_llvm_toolchain(tmp_path, environ=env)

    assert caught.value.prefix == managed
    assert str(managed) in str(caught.value)
    assert llvm_toolchain.llvm_bootstrap_command(pin) in str(caught.value)
    assert "ld64.lld" not in str(caught.value)
    assert not probes  # Refuse the absent authority before probing ambient LLVM.


def test_optional_llvm_test_tools_preserve_missing_managed_diagnostic(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tests import llvm_sdk_test_support

    pin = required_llvm_backend_pin(ROOT)
    assert pin is not None
    missing = llvm_toolchain.LlvmManagedToolchainMissingError(tmp_path / "missing", pin)

    def unavailable(_root):
        raise missing

    monkeypatch.setattr(llvm_toolchain, "verify_available_llvm_toolchain", unavailable)
    # Exercise this resolution directly without changing another test's cache.
    assert llvm_sdk_test_support._verified_llvm_tools.__wrapped__() == str(missing)


@pytest.mark.parametrize(
    "failure",
    [LlvmToolchainConfigError("explicit SDK content drift"), OSError("unreadable SDK")],
)
def test_optional_llvm_test_tools_propagate_invalid_or_unreadable_sdk(
    monkeypatch: pytest.MonkeyPatch, failure: Exception
) -> None:
    from tests import llvm_sdk_test_support

    def invalid(_root):
        raise failure

    monkeypatch.setattr(llvm_toolchain, "verify_available_llvm_toolchain", invalid)
    with pytest.raises(type(failure)) as caught:
        llvm_sdk_test_support._verified_llvm_tools.__wrapped__()
    assert caught.value is failure


def test_discovery_rejects_unrelated_llvm_sys_search_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _write_facade(tmp_path, '"molt-backend-native/llvm"')
    _write_native(tmp_path, '"llvm22-1"', "221.0.1")
    configured = tmp_path / "configured"
    other = tmp_path / "other"
    external_config = (
        tmp_path
        / "bin"
        / ("llvm-config-22.exe" if os.name == "nt" else "llvm-config-22")
    )
    _write(external_config, "")
    external_config.chmod(0o755)
    monkeypatch.setattr(
        llvm_toolchain,
        "_llvm_config_version",
        lambda _path, *, probe_timeout=None: (22, 1, "22.1.8"),
    )
    monkeypatch.setattr(
        llvm_toolchain,
        "_llvm_config_prefix",
        lambda _path, *, probe_timeout=None: other.resolve(),
    )

    with pytest.raises(LlvmToolchainConfigError, match="is neither the SDK prefix"):
        llvm_toolchain.discover_llvm_toolchain(
            tmp_path,
            environ={
                "LLVM_SYS_221_PREFIX": str(configured),
                "PATH": str(external_config.parent),
                "PATHEXT": ".EXE",
            },
        )


def test_required_llvm_backend_pin_follows_facade_to_native(tmp_path: Path) -> None:
    _write_facade(tmp_path, '"molt-backend-native/llvm"')
    _write_native(tmp_path, '"llvm22-1"', "221.0.1")

    pin = required_llvm_backend_pin(tmp_path)

    assert pin is not None
    assert pin.major == 22
    assert pin.minor == 1
    assert pin.env_var == "LLVM_SYS_221_PREFIX"


def test_required_llvm_backend_pin_rejects_facade_without_native_route(
    tmp_path: Path,
) -> None:
    _write_facade(tmp_path, '"dep:molt-backend-native"')
    _write_native(tmp_path, '"llvm22-1"', "221.0.1")

    with pytest.raises(LlvmToolchainConfigError, match="molt-backend-native/llvm"):
        required_llvm_backend_pin(tmp_path)


def test_required_llvm_backend_pin_rejects_conflicting_inkwell_features(
    tmp_path: Path,
) -> None:
    _write_facade(tmp_path, '"molt-backend-native/llvm"')
    _write_native(tmp_path, '"llvm21-1", "llvm22-1"', "221.0.1")

    with pytest.raises(LlvmToolchainConfigError, match="conflicting LLVM pins"):
        required_llvm_backend_pin(tmp_path)


def test_required_llvm_backend_pin_rejects_llvm_sys_mismatch(
    tmp_path: Path,
) -> None:
    _write_facade(tmp_path, '"molt-backend-native/llvm"')
    _write_native(tmp_path, '"llvm22-1"', "211.0.0")

    with pytest.raises(LlvmToolchainConfigError, match="does not match"):
        required_llvm_backend_pin(tmp_path)


def _write_complete_llvm_prefix(prefix: Path) -> None:
    suffix = ".exe" if os.name == "nt" else ""
    for name in (
        "llvm-config",
        "clang",
        "clang++",
        "ld.lld",
        "ld64.lld",
        "lld-link",
        "wasm-ld",
        "mlir-opt",
        "mlir-tblgen",
        "llvm-tblgen",
    ):
        _write(prefix / "bin" / f"{name}{suffix}", "")
    for directory in ("include/llvm", "include/mlir", "include/mlir-c"):
        (prefix / directory).mkdir(parents=True, exist_ok=True)
    _write(prefix / "include" / "llvm" / "Test.h", "header-a")
    _write(
        prefix / "include" / "llvm" / "IR" / "LLVMContext.h",
        "namespace llvm { class LLVMContext {}; }",
    )
    _write(prefix / "include" / "llvm-c" / "Core.h", "llvm-c-header-a")
    _write(prefix / "include" / "clang" / "Test.h", "clang-header-a")
    _write(prefix / "include" / "clang" / "Basic" / "Version.h", "clang-version-a")
    _write(prefix / "include" / "lld" / "Common" / "Driver.h", "lld-driver-a")
    _write(prefix / "include" / "mlir" / "IR" / "MLIRContext.h", "mlir-context-a")
    _write(prefix / "include" / "mlir-c" / "IR.h", "mlir-c-ir-a")
    _write(
        prefix / "lib" / "clang" / "22" / "include" / "stddef.h", "resource-header-a"
    )
    _write(prefix / "lib" / "LLVMCore.lib", "library-a")
    _write(prefix / "lib" / "MLIR-C.lib", "mlir-lib-a")
    _write(prefix / "lib" / "Polly.lib", "polly-lib-a")
    _write(prefix / "lib" / "lldCommon.lib", "lld-lib-a")


def _mock_tool_process_versions(monkeypatch: pytest.MonkeyPatch) -> None:
    def run(command, **_kwargs):
        name = Path(command[0]).name.lower()
        if name.startswith("llvm-config"):
            output = "22.1.8\n"
        elif name.startswith("clang"):
            output = "clang version 22.1.8\n"
        elif "lld" in name:
            output = "LLD 22.1.8\n"
        else:
            output = "LLVM (test):\n  LLVM version 22.1.8\n"
        return SimpleNamespace(returncode=0, stdout=output, stderr="")

    install_module_view(monkeypatch, "subprocess", subprocess, llvm_toolchain, run=run)


def _mock_llvm_config(
    prefix: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    version: str = "22.1.8",
    targets: str = "X86 WebAssembly",
) -> None:
    def run(_executable: Path, *arguments: str, probe_timeout=None) -> str:
        layout_options = (
            "--version",
            "--host-target",
            "--targets-built",
            "--libdir",
            "--includedir",
        )
        if arguments == layout_options:
            return "\n".join(run(_executable, option) for option in layout_options)
        if arguments == ("--version",):
            return version
        if arguments == ("--host-target",):
            return "x86_64-unknown-linux-gnu"
        if arguments == ("--targets-built",):
            return targets
        if arguments == ("--libdir",):
            return str(prefix / "lib")
        if arguments == ("--includedir",):
            return str(prefix / "include")
        if arguments == ("--libnames", "--link-static"):
            return "LLVMCore.lib"
        if arguments == ("--system-libs", "--link-static"):
            return "kernel32.lib"
        raise AssertionError(arguments)

    monkeypatch.setattr("molt.llvm_toolchain._run_llvm_config", run)


def test_sdk_content_inventory_preserves_lexical_file_links(tmp_path: Path) -> None:
    prefix = tmp_path / "sdk"
    header = prefix / "include" / "llvm" / "State.h"
    resource = prefix / "lib" / "clang" / "22" / "include" / "stddef.h"
    library = prefix / "lib" / "libLLVMCore.a"
    unrelated = prefix / "lib" / "clang" / "22" / "share" / "ignored.h"
    for path in (header, resource, library, unrelated):
        _write(path, "fixture input")

    file_link = prefix / "include" / "Alias.h"
    dead_link = prefix / "include" / "Missing.h"
    directory_link = prefix / "include" / "Directory"
    alternate = prefix / "lib" / "clang" / "alternate" / "include"
    alternate.parent.mkdir()
    try:
        file_link.symlink_to(header)
        dead_link.symlink_to(prefix / "absent.h")
        directory_link.symlink_to(header.parent, target_is_directory=True)
        alternate.symlink_to(resource.parent, target_is_directory=True)
    except OSError:
        if os.name != "nt":
            raise
        pytest.skip("this Windows host cannot create SDK symlink fixtures")

    assert llvm_toolchain._content_paths(prefix, (library,)) == tuple(
        sorted(
            (
                header,
                resource,
                library,
                file_link,
                alternate / resource.name,
                directory_link / header.name,
            )
        )
    )


@pytest.mark.parametrize("prefix_name", ["llvm", "llvm sdk with spaces"])
def test_complete_prefix_verifier_and_attestation_share_one_contract(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, prefix_name: str
) -> None:
    prefix = tmp_path / prefix_name
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)

    _mock_llvm_config(prefix, monkeypatch)
    verification = verify_llvm_toolchain_prefix(
        ROOT,
        prefix,
        expected_targets=("X86", "WebAssembly"),
    )
    assert verification.link_closure == ("lib/LLVMCore.lib", "system:kernel32.lib")
    attestation = write_llvm_toolchain_attestation(
        ROOT,
        verification,
        projects=("clang", "lld", "mlir", "polly"),
    )

    assert attestation.is_file()
    payload = json.loads(attestation.read_text(encoding="utf-8"))
    assert payload["custody"] == "manifest-release-noncanonical-prefix"
    assert payload["build_config"] == {
        "projects": ["clang", "lld", "mlir", "polly"],
        "targets": ["WebAssembly", "X86"],
        "build_type": "Release",
    }
    # The attestation binds its own release record, not unrelated manifest
    # sections such as the WASI SDK pin.
    assert "release_manifest_sha256" not in payload
    assert payload["release"] == {
        "version": "22.1.8",
        "url": (
            "https://github.com/llvm/llvm-project/releases/download/"
            "llvmorg-22.1.8/llvm-project-22.1.8.src.tar.xz"
        ),
        "size": 167061596,
        "source_sha256": (
            "922f1817a0df7b1489272d18134ee0087a8b068828f87ac63b9861b1a9965888"
        ),
        "provenance_url": (
            "https://api.github.com/repos/llvm/llvm-project/releases/tags/llvmorg-22.1.8"
        ),
        "minimum_cmake": "3.20.0",
        "record_sha256": payload["release"]["record_sha256"],
    }
    assert payload["link_probe"][:2] == [
        "language:c++17",
        f"linker:bin/{'lld-link.exe' if os.name == 'nt' else 'ld64.lld' if sys.platform == 'darwin' else 'ld.lld'}",
    ]
    assert (
        verify_llvm_toolchain_prefix(
            ROOT,
            prefix,
            expected_targets=("X86", "WebAssembly"),
            require_attestation=True,
        )
        == verification
    )
    full_verification = verify_llvm_toolchain_prefix(
        ROOT,
        prefix,
        expected_targets=("X86", "WebAssembly"),
        require_attestation=True,
        content_policy="full",
    )
    assert full_verification.content_digest
    assert all(fact.sha256 for fact in full_verification.content_facts)


def test_available_verifier_uses_request_cwd_for_managed_attestation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    request_cwd = tmp_path / "request"
    controller_cwd = tmp_path / "controller"
    controller_cwd.mkdir()
    prefix = request_cwd / "tools" / "toolchains" / "llvm-22.1.8"
    prefix.mkdir(parents=True)
    config = request_cwd / "external" / "llvm-config-22"
    _write(config, "external config")
    environment = {"MOLT_TARGET_ROOT": "tools", "LLVM_CONFIG_PATH": str(config)}
    monkeypatch.chdir(controller_cwd)
    verification = object()

    def discover(root, *, environ, cwd, probe_timeout):
        assert root == ROOT
        assert environ == environment
        assert cwd == request_cwd
        assert probe_timeout is None
        return SimpleNamespace(prefix=prefix, llvm_config=config)

    def verify(root, selected_prefix, **kwargs):
        assert root == ROOT
        assert selected_prefix == prefix
        assert kwargs["require_attestation"] is True
        assert kwargs["llvm_config_override"] == config
        assert kwargs["environ"] == environment
        assert kwargs["cwd"] == request_cwd
        return verification

    monkeypatch.setattr(llvm_toolchain, "discover_llvm_toolchain", discover)
    monkeypatch.setattr(llvm_toolchain, "verify_llvm_toolchain_prefix", verify)

    assert (
        llvm_toolchain.verify_available_llvm_toolchain(
            ROOT, environ=environment, cwd=request_cwd
        )
        is verification
    )
    assert not (controller_cwd / "tools").exists()


def test_prefix_verifier_preserves_external_llvm_config_identity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Prefix identity only; the darwin SDK projection has its own test.
    install_module_view(monkeypatch, "sys", sys, llvm_toolchain, platform="linux")
    prefix = tmp_path / "usr" / "lib" / "llvm-22"
    llvm_config = tmp_path / "usr" / "bin" / "llvm-config-22"
    _write_complete_llvm_prefix(prefix)
    _write(llvm_config, "external-config")
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch)

    verification = verify_llvm_toolchain_prefix(
        ROOT,
        prefix,
        expected_targets=("X86", "WebAssembly"),
        llvm_config_override=llvm_config,
    )

    fact = next(
        item for item in verification.tool_versions if item.role == "llvm-config"
    )
    assert verification.llvm_config == llvm_config.resolve()
    assert fact.path == f"external:{llvm_config.resolve()}"
    assert f"external:{llvm_config.resolve()}" in verification.assets
    projected = llvm_toolchain.project_llvm_toolchain_environment(
        ROOT,
        verification,
        environ={"PATH": str(llvm_config.parent)},
        native_link_plan=_projection_plan(verification),
    )
    assert projected["LLVM_SYS_221_PREFIX"] == str(llvm_config.parent.parent)
    assert projected["MLIR_SYS_220_PREFIX"] == str(prefix)
    # A decoy earlier on PATH (Homebrew's LLD) must not keep precedence over
    # the verified prefix's bin, even when PATH already lists that bin.
    decoy = str(tmp_path / "homebrew" / "bin")
    managed_bin = str(prefix / "bin")
    reordered = llvm_toolchain.project_llvm_toolchain_environment(
        ROOT,
        verification,
        environ={"PATH": os.pathsep.join([decoy, managed_bin, "/usr/bin"])},
        native_link_plan=_projection_plan(verification),
    )
    assert reordered["PATH"].split(os.pathsep) == [managed_bin, decoy, "/usr/bin"]


def test_debian_packages_cover_manifest_owned_sdk_components() -> None:
    assert llvm_toolchain.llvm_debian_dev_packages(ROOT, 22) == (
        "clang-22",
        "libclang-22-dev",
        "liblld-22-dev",
        "libmlir-22-dev",
        "libpolly-22-dev",
        "lld-22",
        "llvm-22-dev",
        "mlir-22-tools",
    )


def test_debian_installer_identity_is_manifest_owned(tmp_path: Path) -> None:
    manifest = llvm_toolchain.load_llvm_releases(ROOT)
    installer = manifest.debian_installer

    commit = "c5ecff7c7208c8b5225e1f6e6ae6f2539e1d31ea"
    assert installer.url == (
        "https://raw.githubusercontent.com/opencollab/"
        f"llvm-jenkins.debian.net/{commit}/llvm.sh"
    )
    assert installer.sha256 == (
        "03878e08f47b66cc95bc4b544b0db3c6d9ce8d60e6cf2492ae357984330a9eae"
    )
    assert installer.provenance_url == (
        "https://github.com/opencollab/llvm-jenkins.debian.net/commit/" + commit
    )
    github_output = tmp_path / "github-output"
    assert (
        llvm_toolchain.main(
            ["--root", str(ROOT), "--github-output", str(github_output)]
        )
        == 0
    )
    projected = github_output.read_text(encoding="utf-8")
    assert f"apt_installer_url={installer.url}\n" in projected
    assert f"apt_installer_sha256={installer.sha256}\n" in projected
    assert f"apt_installer_provenance_url={installer.provenance_url}\n" in projected
    # The SDK's LLVM producer line is pinned independently of the backend SDK.
    assert manifest.default_release in {
        release.version for release in manifest.releases
    }
    asset = llvm_toolchain.wasi_sdk_host_asset(ROOT)
    assert f"wasi_sdk_asset={asset.id}\n" in projected
    assert f"wasi_sdk_version={WASI_SDK_VERSION}\n" in projected
    assert f"wasi_sdk_llvm_version={WASI_LLVM}\n" in projected
    assert f"wasi_sdk_cache_key=wasi-sdk-{asset.id}-{asset.sha256}\n" in projected
    # The action never downloads or unpacks an SDK archive in shell.
    assert "wasi_sdk_url" not in projected
    assert "wasi_sysroot" not in projected
    # The source-built SDK is cached by its pinned identity (HF-987).
    pin = llvm_toolchain.required_llvm_backend_pin(ROOT)
    assert pin is not None
    managed = llvm_toolchain.managed_llvm_paths(ROOT, pin)
    assert f"sdk_prefix={managed.prefix}\n" in projected
    key = llvm_toolchain.llvm_sdk_cache_key(ROOT, pin)
    assert f"sdk_cache_key={key}\n" in projected
    assert key.startswith(f"llvm-sdk-{pin.default_release}-")


def test_the_sdk_cache_key_moves_with_every_identity_input(tmp_path: Path) -> None:
    """A changed release manifest, architecture contract or provisioner is a
    new SDK; an unchanged one reuses the cached prefix."""
    pin = llvm_toolchain.required_llvm_backend_pin(ROOT)
    assert pin is not None
    root = tmp_path / "root"
    for relative in llvm_toolchain.LLVM_SDK_IDENTITY_INPUTS:
        (root / relative).parent.mkdir(parents=True, exist_ok=True)
        (root / relative).write_bytes((ROOT / relative).read_bytes())
    base = llvm_toolchain.llvm_sdk_cache_key(root, pin)
    assert base == llvm_toolchain.llvm_sdk_cache_key(ROOT, pin)
    for relative in llvm_toolchain.LLVM_SDK_IDENTITY_INPUTS:
        original = (root / relative).read_bytes()
        (root / relative).write_bytes(original + b"\n# changed\n")
        assert llvm_toolchain.llvm_sdk_cache_key(root, pin) != base, relative
        (root / relative).write_bytes(original)
    assert llvm_toolchain.llvm_sdk_cache_key(root, pin) == base


@pytest.mark.parametrize(
    ("system", "machine", "asset_id", "archive_root"),
    (
        ("Linux", "x86_64", "linux-x86_64", f"wasi-sdk-{WASI_ARCHIVE}-x86_64-linux"),
        ("Linux", "aarch64", "linux-aarch64", f"wasi-sdk-{WASI_ARCHIVE}-arm64-linux"),
        ("Darwin", "x86_64", "macos-x86_64", f"wasi-sdk-{WASI_ARCHIVE}-x86_64-macos"),
        ("Darwin", "arm64", "macos-aarch64", f"wasi-sdk-{WASI_ARCHIVE}-arm64-macos"),
        (
            "Windows",
            "AMD64",
            "windows-x86_64",
            f"wasi-sdk-{WASI_ARCHIVE}-x86_64-windows",
        ),
        (
            "Windows",
            "ARM64",
            "windows-aarch64",
            f"wasi-sdk-{WASI_ARCHIVE}-arm64-windows",
        ),
    ),
)
def test_wasi_sdk_host_asset_covers_every_release_coordinate(
    system: str,
    machine: str,
    asset_id: str,
    archive_root: str,
) -> None:
    asset = llvm_toolchain.wasi_sdk_host_asset(ROOT, system=system, machine=machine)

    assert asset.id == asset_id
    assert asset.archive_root == archive_root
    assert asset.url == (
        "https://github.com/WebAssembly/wasi-sdk/releases/download/"
        f"wasi-sdk-{WASI_TAG}/{archive_root}.tar.gz"
    )
    assert (asset.sdk_version, asset.llvm_version) == (WASI_SDK_VERSION, WASI_LLVM)


def test_wasi_sdk_assets_match_the_shipped_release_matrix() -> None:
    shipped = {
        wasi_sdk_host_id(target["platform"], target["arch"])
        for target in RELEASE_TARGETS
    }
    manifest = llvm_toolchain.load_llvm_releases(ROOT).wasi_sdk

    assert {asset.id for asset in manifest.targets} == shipped
    assert len({asset.sha256 for asset in manifest.targets}) == len(shipped)
    assert len({asset.record_sha256 for asset in manifest.targets}) == len(shipped)


def test_wasi_sdk_host_asset_rejects_uncovered_host() -> None:
    with pytest.raises(LlvmToolchainConfigError, match="unsupported WASI SDK host"):
        llvm_toolchain.wasi_sdk_host_asset(ROOT, system="FreeBSD", machine="x86_64")


@pytest.mark.parametrize(
    ("old", "new", "message"),
    (
        (
            f'sdk_version = "{WASI_SDK_VERSION}"',
            f'sdk_version = "{WASI_TAG + 1}.0"',
            "release identity",
        ),
        (
            f"releases/tags/wasi-sdk-{WASI_TAG}",
            f"releases/tags/wasi-sdk-{WASI_TAG + 1}",
            "release identity",
        ),
        (
            f"download/wasi-sdk-{WASI_TAG}/wasi-sdk-{WASI_ARCHIVE}-x86_64-linux.tar.gz",
            f"download/wasi-sdk-{WASI_TAG - 1}/wasi-sdk-{WASI_ARCHIVE}-x86_64-linux.tar.gz",
            "linux-x86_64 identity is invalid",
        ),
    ),
)
def test_wasi_sdk_manifest_binds_versions_and_assets_to_provenance(
    tmp_path: Path, old: str, new: str, message: str
) -> None:
    source = (ROOT / "config/llvm_toolchain_releases.toml").read_text(encoding="utf-8")
    assert source.count(old) == 1
    manifest = tmp_path / "llvm_toolchain_releases.toml"
    manifest.write_text(source.replace(old, new), encoding="utf-8")

    with pytest.raises(LlvmToolchainConfigError, match=message):
        llvm_toolchain._load_llvm_releases_cached(
            str(manifest), source_file_revision(manifest)
        )


def test_wasi_sdk_manifest_requires_the_complete_release_matrix(tmp_path: Path) -> None:
    source = (ROOT / "config/llvm_toolchain_releases.toml").read_text(encoding="utf-8")
    incomplete, replacements = re.subn(
        r"\n\[wasi_sdk\.targets\.windows-aarch64\]\n.*?(?=\n\[)",
        "\n",
        source,
        count=1,
        flags=re.DOTALL,
    )
    assert replacements == 1
    manifest = tmp_path / "llvm_toolchain_releases.toml"
    manifest.write_text(incomplete, encoding="utf-8")

    with pytest.raises(
        LlvmToolchainConfigError, match="complete shipped release matrix"
    ):
        llvm_toolchain._load_llvm_releases_cached(
            str(manifest), source_file_revision(manifest)
        )


@pytest.mark.parametrize(
    ("url", "provenance_url"),
    [
        (
            "https://apt.llvm.org/llvm.sh",
            "https://github.com/opencollab/llvm-jenkins.debian.net/commit/"
            "c5ecff7c7208c8b5225e1f6e6ae6f2539e1d31ea",
        ),
        (
            "https://raw.githubusercontent.com/opencollab/"
            "llvm-jenkins.debian.net/"
            "c5ecff7c7208c8b5225e1f6e6ae6f2539e1d31ea/llvm.sh",
            "https://github.com/opencollab/llvm-jenkins.debian.net/commit/"
            "cf853fefa308484749df8a87004c580a6c0fe830",
        ),
    ],
)
def test_debian_installer_identity_rejects_mutable_or_mismatched_source(
    tmp_path: Path, url: str, provenance_url: str
) -> None:
    manifest_text = (ROOT / "config/llvm_toolchain_releases.toml").read_text(
        encoding="utf-8"
    )
    manifest_text = re.sub(
        r"(?ms)^\[debian_installer\]\n.*?\n\n",
        "[debian_installer]\n"
        f'url = "{url}"\n'
        'sha256 = "03878e08f47b66cc95bc4b544b0db3c6d9ce8d60e6cf2492ae357984330a9eae"\n'
        f'provenance_url = "{provenance_url}"\n\n',
        manifest_text,
    )
    _write(tmp_path / "config/llvm_toolchain_releases.toml", manifest_text)

    with pytest.raises(
        LlvmToolchainConfigError, match="invalid Debian LLVM installer identity"
    ):
        llvm_toolchain.load_llvm_releases(tmp_path)


def test_wasm_ci_profile_verifies_and_projects_one_sdk_tool_family(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = _write_wasi_sdk_installation(tmp_path)
    seen: list[tuple[str, Path, str, bool]] = []
    monkeypatch.setattr(
        llvm_toolchain,
        "_tool_version_fact_and_identity",
        _recording_tool_versions(seen),
    )

    verified = llvm_toolchain.verify_wasm_ci_toolchain(ROOT, prefix)
    native_environment = {
        "PATH": "host-bin",
        "CC": "native-cc",
        "CXX": "native-cxx",
        "AR": "native-ar",
        "RANLIB": "native-ranlib",
        "CFLAGS": "-O2",
        "CFLAGS_wasm32_wasip1": "-fno-exceptions",
    }
    projected = llvm_toolchain.project_wasm_toolchain_environment(
        verified.installation, environ=native_environment
    )

    installed = prefix.resolve()
    sdk = installed / "sdk"
    wasm_ld = sdk / "bin" / verified.installation.wasm_ld.name
    llvm_nm = sdk / "bin" / verified.installation.llvm_nm.name
    # Both WebAssembly tools are held to the SDK's LLVM line, not the native
    # backend release.
    assert seen == [
        ("wasm-ld", wasm_ld, WASI_LLVM, True),
        ("llvm-nm", llvm_nm, WASI_LLVM, True),
    ]
    assert (verified.sdk_version, verified.llvm_version) == (
        WASI_SDK_VERSION,
        WASI_LLVM,
    )
    sysroot = str(sdk / "share" / "wasi-sysroot")
    assert projected["MOLT_WASI_SYSROOT"] == sysroot
    assert projected["WASI_SYSROOT"] == sysroot
    assert projected["WASI_SDK_PATH"] == str(sdk)
    assert projected["MOLT_WASM_LD"] == str(wasm_ld)
    assert projected["MOLT_LLVM_NM"] == str(llvm_nm)
    for key in ("PATH", "CC", "CXX", "AR", "RANLIB", "CFLAGS"):
        assert projected[key] == native_environment[key]
    for target in ("wasm32-wasip1", "wasm32-unknown-unknown"):
        for suffix in (target, target.replace("-", "_")):
            for role, name in (
                ("CC", "clang"),
                ("CXX", "clang++"),
                ("AR", "llvm-ar"),
                ("RANLIB", "llvm-ranlib"),
            ):
                assert projected[f"{role}_{suffix}"] == str(
                    sdk
                    / "bin"
                    / executable_filename(name, verified.installation.asset.id)
                )
            for flag in ("CFLAGS", "CXXFLAGS"):
                assert projected[f"{flag}_{suffix}"].endswith("--no-default-config")
    assert projected["CFLAGS_wasm32_wasip1"] == "-fno-exceptions --no-default-config"
    assert (
        llvm_toolchain.project_wasm_toolchain_environment(
            verified.installation, environ=projected
        )
        == projected
    )
    assert not (installed / "wasm-bin").exists()


def test_apply_provisioned_wasm_toolchain_keeps_explicit_selectors_consistent(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Local builds select WASM tools through the projection CI uses. An explicit
    # selector must agree with the selected SDK under each spelling; native
    # selectors stay untouched.
    prefix = _write_wasi_sdk_installation(tmp_path)
    monkeypatch.setattr(
        llvm_toolchain,
        "provisioned_wasi_sdk_prefix",
        lambda _root, *, environ=None, cwd=None: prefix,
    )
    asset = llvm_toolchain.wasi_sdk_host_asset(ROOT)
    sdk_bin = prefix.resolve() / SDK_DIRNAME / "bin"
    selected_clang = str(sdk_bin / executable_filename("clang", asset.id))
    selected_sysroot = str(prefix.resolve() / SDK_DIRNAME / "share/wasi-sysroot")
    env = {
        "PATH": "host-bin",
        "CC": "native-cc",
        "CC_wasm32_wasip1": selected_clang,
        "WASI_SYSROOT": selected_sysroot,
        "CFLAGS_wasm32-wasip1": "-O2",
    }

    managed = llvm_toolchain.apply_provisioned_wasm_toolchain(ROOT, env)
    assert {"CC_wasm32-wasip1", "AR_wasm32_wasip1", "MOLT_WASI_SYSROOT"} <= set(managed)

    assert (env["PATH"], env["CC"]) == ("host-bin", "native-cc")
    assert env["CC_wasm32-wasip1"] == env["CC_wasm32_wasip1"] == selected_clang
    assert env["MOLT_WASI_SYSROOT"] == env["WASI_SYSROOT"] == selected_sysroot
    for spelling in (
        "wasm32-wasip1",
        "wasm32_wasip1",
        "wasm32-unknown-unknown",
        "wasm32_unknown_unknown",
    ):
        assert env[f"AR_{spelling}"] == str(
            sdk_bin / executable_filename("llvm-ar", asset.id)
        )
    assert env["CC_wasm32-unknown-unknown"] == str(
        sdk_bin / executable_filename("clang", asset.id)
    )
    assert env["CFLAGS_wasm32-wasip1"] == "-O2 --no-default-config"
    assert env["CFLAGS_wasm32_wasip1"] == "--no-default-config"


@pytest.mark.parametrize(
    "key",
    [
        "CC_wasm32_wasip1",
        "WASI_SYSROOT",
        "MOLT_WASI_C_ABI_PLAN",
        "CARGO_TARGET_WASM32_WASIP1_LINKER",
    ],
)
@pytest.mark.parametrize("name_rule", [NameRule.EXACT, NameRule.WINDOWS])
def test_apply_wasi_projection_refuses_foreign_selector_atomically(
    tmp_path: Path, key: str, name_rule
) -> None:
    prefix = _write_wasi_sdk_installation(tmp_path)
    install = llvm_toolchain.load_wasi_sdk_installation(ROOT, prefix, verify_tree=False)
    environment = ProcessEnvironmentBuilder(
        {
            "WASI_SDK_PATH": str(install.sdk),
            key if name_rule is NameRule.EXACT else key.lower(): "foreign",
            "CFLAGS_wasm32-wasip1": "-O2",
        },
        rule=name_rule,
    )
    original = ProcessEnvironment(environment)
    with pytest.raises(llvm_toolchain.LlvmToolchainConfigError, match="differs"):
        llvm_toolchain.apply_provisioned_wasm_toolchain(
            ROOT, environment, rust_target="wasm32-wasip1"
        )
    assert ProcessEnvironment(environment) == original


def test_apply_provisioned_wasm_toolchain_never_guesses_without_an_sdk(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(
        llvm_toolchain,
        "provisioned_wasi_sdk_prefix",
        lambda _root, *, environ=None, cwd=None: tmp_path / "absent",
    )
    env = {"PATH": "host-bin"}

    assert llvm_toolchain.apply_provisioned_wasm_toolchain(ROOT, env) == ()
    assert env == {"PATH": "host-bin"}


@pytest.mark.parametrize(
    ("version_text", "include_llvm_nm", "message"),
    (
        (f"{WASI_SDK_VERSION}\nllvm-version: 1.0.0\n", True, "filesystem tree differs"),
        (
            f"{WASI_TAG - 1}.0\nllvm-version: {WASI_LLVM}\n",
            True,
            "filesystem tree differs",
        ),
        (
            f"{WASI_SDK_VERSION}\nllvm-version: {WASI_LLVM}\n",
            False,
            "filesystem tree differs",
        ),
    ),
)
def test_wasm_ci_profile_rejects_mismatched_or_incomplete_sdk(
    tmp_path: Path, version_text: str, include_llvm_nm: bool, message: str
) -> None:
    prefix = _write_wasi_sdk_installation(tmp_path)
    (prefix / "sdk/VERSION").write_text(version_text, encoding="utf-8")
    if not include_llvm_nm:
        (
            prefix
            / "sdk/bin"
            / executable_filename(
                "llvm-nm", llvm_toolchain.wasi_sdk_host_asset(ROOT).id
            )
        ).unlink()

    with pytest.raises(LlvmToolchainConfigError, match=message):
        llvm_toolchain.verify_wasm_ci_toolchain(ROOT, prefix)


def test_wasm_ci_profile_rejects_tree_mutation_after_provision(
    tmp_path: Path,
) -> None:
    prefix = _write_wasi_sdk_installation(tmp_path)
    errno_header = prefix / "sdk/share/wasi-sysroot/include/wasm32-wasip1/errno.h"
    errno_header.write_text("#define EINVAL 29\n", encoding="utf-8")

    with pytest.raises(LlvmToolchainConfigError, match="filesystem tree differs"):
        llvm_toolchain.verify_wasm_ci_toolchain(ROOT, prefix)


@pytest.mark.parametrize(
    "rust_target", [None, "wasm32-wasip1", "wasm32-unknown-unknown"]
)
def test_wasm_cli_exports_target_tools_without_replacing_native_environment(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    rust_target: str | None,
) -> None:
    prefix = _write_wasi_sdk_installation(tmp_path)
    seen: list[tuple[str, Path, str, bool]] = []
    monkeypatch.setattr(
        llvm_toolchain,
        "_tool_version_fact_and_identity",
        _recording_tool_versions(seen),
    )
    user_flags = "--cfg explicit_user_target"
    for target in ("WASM32_WASIP1", "WASM32_UNKNOWN_UNKNOWN"):
        monkeypatch.setenv(f"CARGO_TARGET_{target}_RUSTFLAGS", user_flags)
        monkeypatch.setenv(f"CARGO_TARGET_{target}_LINKER", "/explicit/user/linker")
    monkeypatch.setenv("RUSTFLAGS", "--cfg explicit_user_global")
    github_env = tmp_path / "github-env"
    assert (
        llvm_toolchain.main(
            [
                "--root",
                str(ROOT),
                "--verify-wasm",
                *([] if rust_target is None else ["--wasi-rust-target", rust_target]),
                "--wasi-sdk",
                str(prefix),
                "--format",
                "json",
                "--github-env",
                str(github_env),
            ]
        )
        == 0
    )
    capsys.readouterr()
    exported = dict(
        line.split("=", 1)
        for line in github_env.read_text(encoding="utf-8").splitlines()
    )
    assert (
        not {"PATH", "CC", "CXX", "AR", "RANLIB", "CFLAGS", "CXXFLAGS"}
        & exported.keys()
    )
    assert exported["CC_wasm32-wasip1"] == exported["CC_wasm32_wasip1"]
    assert exported["CFLAGS_wasm32_wasip1"] == "--no-default-config"
    assert exported["RANLIB_wasm32_unknown_unknown"].endswith(
        executable_filename("llvm-ranlib", llvm_toolchain.wasi_sdk_host_asset(ROOT).id)
    )
    assert llvm_toolchain.resolve_wasi_sdk_tool(
        ROOT, "wasm-ld", environ={"WASI_SDK_PATH": str(prefix / "sdk")}
    ) == Path(exported["MOLT_WASM_LD"])

    if rust_target is None:
        assert not any(key.startswith("CARGO_TARGET_") for key in exported)
        for target in ("WASM32_WASIP1", "WASM32_UNKNOWN_UNKNOWN"):
            assert os.environ[f"CARGO_TARGET_{target}_RUSTFLAGS"] == user_flags
            assert (
                os.environ[f"CARGO_TARGET_{target}_LINKER"] == "/explicit/user/linker"
            )
        return
    key = "CARGO_TARGET_" + rust_target.upper().replace("-", "_") + "_RUSTFLAGS"
    flags = FlagStringRule.CARGO_LIST.decode(exported[key])
    assert flags[:2] == (
        "-L",
        "native=" + str(prefix.resolve() / "sdk/share/wasi-sysroot/lib/wasm32-wasip1"),
    )
    if rust_target == "wasm32-wasip1":
        assert "CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS" not in exported
    assert flags[-4:] == ("-C", "link-self-contained=no", "-C", "linker-flavor=wasm-ld")
    assert ("--cfg", "explicit_user_target") == flags[4:6]


def test_default_wasm_projection_preserves_user_rust_selection_without_selecting_one(
    tmp_path: Path,
) -> None:
    prefix = _write_wasi_sdk_installation(tmp_path)
    installation = llvm_toolchain.load_wasi_sdk_installation(
        ROOT, prefix, verify_tree=False
    )
    prior = {
        "RUSTFLAGS": "opaque 'global flags",
        "CARGO_ENCODED_RUSTFLAGS": "opaque\x1fencoded\x1fflags",
        "PATH": "native-path",
        "CC": "native-cc",
    }
    for target in ("WASM32_WASIP1", "WASM32_UNKNOWN_UNKNOWN"):
        prior[f"CARGO_TARGET_{target}_RUSTFLAGS"] = "opaque 'target flags"
        prior[f"CARGO_TARGET_{target}_LINKER"] = "/explicit/user/linker"
    original = dict(prior)
    projected = llvm_toolchain.project_wasm_toolchain_environment(
        installation, environ=prior
    )
    assert prior == original
    assert {key: projected[key] for key in prior} == prior
    assert projected["MOLT_WASM_LD"] == str(installation.wasm_ld)
    assert (
        projected["MOLT_WASI_C_ABI_PLAN"]
        == llvm_toolchain.wasi_c_abi_plan(installation).encode()
    )
    assert (
        llvm_toolchain.project_wasm_toolchain_environment(
            installation, environ=projected
        )
        == projected
    )
    delta = llvm_toolchain.wasm_toolchain_environment_delta(installation, environ=prior)
    assert not any(key.startswith("CARGO_TARGET_") for key in delta)
    applied = dict(prior)
    managed = llvm_toolchain.apply_provisioned_wasm_toolchain(
        ROOT, applied, installation=installation
    )
    assert set(managed) == set(delta)
    assert (
        ProcessEnvironment(applied)
        == projected
        == ProcessEnvironment({**prior, **delta})
    )
    empty = llvm_toolchain.project_wasm_toolchain_environment(installation, environ={})
    assert not any(key.startswith("CARGO_TARGET_") for key in empty)


@pytest.mark.parametrize("name_rule", [NameRule.EXACT, NameRule.WINDOWS])
def test_wasm_sdk_projection_retains_name_rule_and_consumer_spelled_delta(
    tmp_path, name_rule
):
    prefix = _write_wasi_sdk_installation(tmp_path)
    installation = llvm_toolchain.load_wasi_sdk_installation(
        ROOT, prefix, verify_tree=False
    )
    key = "CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS"
    environment = ProcessEnvironment(
        {
            "PATH": "canonical path",
            "Path": "alias path",
            key: "--cfg canonical_flags",
            key.lower(): "--cfg alias_flags",
        },
        rule=name_rule,
    )
    projected = llvm_toolchain.project_wasm_toolchain_environment(
        installation, environ=environment, rust_target="wasm32-wasip1"
    )
    assert projected.rule is name_rule
    assert projected["PATH"] == (
        "canonical path" if name_rule is NameRule.EXACT else "alias path"
    )
    assert projected["Path"] == "alias path"
    flags = FlagStringRule.CARGO_LIST.decode(projected[key])
    assert (
        "canonical_flags" if name_rule is NameRule.EXACT else "alias_flags"
    ) in flags
    assert (
        "alias_flags" if name_rule is NameRule.EXACT else "canonical_flags"
    ) not in flags
    delta = llvm_toolchain.wasm_toolchain_environment_delta(
        installation, environ=environment, rust_target="wasm32-wasip1"
    )
    assert delta[key] == projected[key]
    assert key.lower() not in delta
    assert "CC_wasm32-wasip1" in delta
    assert dict(environment)["PATH"] == (
        "canonical path" if name_rule is NameRule.EXACT else "alias path"
    )


@pytest.mark.parametrize("name_rule", [NameRule.EXACT, NameRule.WINDOWS])
def test_native_sdk_projection_preserves_alias_and_path_precedence(
    tmp_path, monkeypatch, name_rule
):
    install_module_view(monkeypatch, "sys", sys, llvm_toolchain, platform="linux")
    pin = required_llvm_backend_pin(ROOT)
    assert pin is not None
    prefix = tmp_path / "SDK"
    verification = SimpleNamespace(
        prefix=prefix,
        llvm_config=prefix / "bin/llvm-config",
        version=pin.default_release,
    )
    environment = ProcessEnvironment(
        {"PATH": "canonical path", "Path": "alias path"}, rule=name_rule
    )
    projected = llvm_toolchain.project_llvm_toolchain_environment(
        ROOT,
        verification,
        environ=environment,
        native_link_plan=_projection_plan(verification),
    )
    assert projected.rule is name_rule
    assert projected["PATH"].split(os.pathsep) == [
        str(prefix / "bin"),
        "canonical path" if name_rule is NameRule.EXACT else "alias path",
    ]
    assert projected["Path"] == (
        "alias path" if name_rule is NameRule.EXACT else projected["PATH"]
    )
    assert environment["PATH"] == (
        "canonical path" if name_rule is NameRule.EXACT else "alias path"
    )
    assert projected[pin.env_var] == str(prefix)


@pytest.mark.parametrize("name_rule", [NameRule.EXACT, NameRule.WINDOWS])
def test_sdk_probe_environment_keeps_the_explicit_name_rule(monkeypatch, name_rule):
    install_module_view(monkeypatch, "sys", sys, llvm_toolchain, platform="linux")
    environment = ProcessEnvironment({"Path": "alias path"}, rule=name_rule)
    projected = llvm_toolchain.llvm_sdk_probe_environment(environment)
    assert projected == environment
    assert projected.rule is name_rule


def test_wasm_ci_profile_rejects_receipt_asset_drift(tmp_path: Path) -> None:
    prefix = _write_wasi_sdk_installation(tmp_path)
    receipt_path = prefix / INSTALL_RECEIPT_FILENAME
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    receipt["asset"]["sha256"] = "1" * 64
    receipt_path.write_text(json.dumps(receipt), encoding="utf-8")

    with pytest.raises(LlvmToolchainConfigError, match="receipt differs"):
        llvm_toolchain.verify_wasm_ci_toolchain(ROOT, prefix)


def test_wasm_ci_profile_rejects_substituted_sdk_linker(tmp_path: Path) -> None:
    prefix = _write_wasi_sdk_installation(tmp_path)
    linker = (
        prefix
        / "sdk"
        / "bin"
        / executable_filename("wasm-ld", llvm_toolchain.wasi_sdk_host_asset(ROOT).id)
    )
    linker.write_text("another linker", encoding="utf-8")

    with pytest.raises(LlvmToolchainConfigError, match="filesystem tree differs"):
        llvm_toolchain.verify_wasm_ci_toolchain(ROOT, prefix)


def test_wasm_ci_profile_rejects_a_prefix_outside_the_identity_address(
    tmp_path: Path,
) -> None:
    prefix = _write_wasi_sdk_installation(tmp_path)
    renamed = prefix.rename(prefix.with_name("wasi-sdk"))

    with pytest.raises(LlvmToolchainConfigError, match="identity-addressed"):
        llvm_toolchain.verify_wasm_ci_toolchain(ROOT, renamed)


def test_wasm_llvm_nm_explicit_override_uses_manifest_version_verifier(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    override = tmp_path / "overrides" / "llvm-nm-22"
    _write(override, "override")
    seen: list[tuple[Path, str, Path, str, bool]] = []

    def verify(
        prefix_arg, role, path, *, expected_version, exact_version, probe_timeout=None
    ):
        seen.append((prefix_arg, role, path, expected_version, exact_version))
        return (
            llvm_toolchain.LlvmToolVersionFact(
                role,
                f"external:{path}",
                expected_version,
                path.stat().st_size,
                "1" * 64,
            ),
            stable_regular_file_identity(path, label="test LLVM tool"),
        )

    monkeypatch.setattr(llvm_toolchain, "_tool_version_fact_and_identity", verify)
    verification = llvm_toolchain.verify_wasm_llvm_nm(
        ROOT,
        environ={"MOLT_LLVM_NM": str(override), "PATH": ""},
    )

    assert verification.path == override
    assert verification.fact.role == "llvm-nm"
    # An explicit reader is still held to the wasi-sdk LLVM release.
    assert seen == [(tmp_path, "llvm-nm", override, WASI_LLVM, True)]


def test_wasm_llvm_nm_defaults_to_the_custody_provisioned_sdk(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = _write_wasi_sdk_installation(tmp_path)
    seen: list[tuple[str, Path, str, bool]] = []
    monkeypatch.setattr(
        llvm_toolchain,
        "_tool_version_fact_and_identity",
        _recording_tool_versions(seen),
    )

    verification = llvm_toolchain.verify_wasm_llvm_nm(
        ROOT, environ={"MOLT_TARGET_ROOT": str(tmp_path), "PATH": ""}
    )

    llvm_nm = prefix.resolve() / "sdk" / "bin" / verification.path.name
    assert verification.path == llvm_nm
    assert seen == []
    assert isinstance(
        verification.executable_identity, llvm_toolchain.WasiSdkInstallation
    )
    assert verification.fact.sha256 == hashlib.sha256(llvm_nm.read_bytes()).hexdigest()


def test_wasm_llvm_nm_lookup_never_provisions(
    tmp_path: Path,
) -> None:
    with pytest.raises(LlvmToolchainConfigError, match="no wasi-sdk is provisioned"):
        llvm_toolchain.verify_wasm_llvm_nm(
            ROOT, environ={"MOLT_TARGET_ROOT": str(tmp_path), "PATH": ""}
        )

    assert not (tmp_path / "toolchains").exists()


def test_wasm_llvm_nm_rejects_generic_native_reader(
    tmp_path: Path,
) -> None:
    generic_nm = tmp_path / "nm"
    _write(generic_nm, "generic")

    with pytest.raises(LlvmToolchainConfigError, match="llvm-nm entrypoint"):
        llvm_toolchain.verify_wasm_llvm_nm(
            ROOT,
            environ={"MOLT_LLVM_NM": str(generic_nm), "PATH": ""},
        )


@pytest.mark.parametrize("selection", ["bare", "unquoted_path", "quoted_path"])
def test_wasm_llvm_nm_checks_resolved_entrypoint_and_content_custody(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    selection: str,
) -> None:
    selected = (
        tmp_path
        / "OneDrive - selected tools"
        / ("llvm-nm.exe" if os.name == "nt" else "llvm-nm")
    )
    _write(selected, "reader")
    raw = {
        "bare": selected.name,
        "unquoted_path": str(selected),
        "quoted_path": f'"{selected}"',
    }[selection]
    if selection == "bare":

        def find_executable(command, *, environment, cwd):
            assert command == selected.name
            assert environment == ProcessEnvironment(
                {"MOLT_LLVM_NM": raw, "PATH": str(selected.parent)}
            )
            assert cwd is None
            return selected

        monkeypatch.setattr(llvm_toolchain, "find_executable", find_executable)
    commands = []

    def run(command, **kwargs):
        commands.append(command)
        return SimpleNamespace(
            returncode=0, stdout=f"LLVM version {_WASI.llvm_version}", stderr=""
        )

    install_module_view(monkeypatch, "subprocess", subprocess, llvm_toolchain, run=run)
    verification = llvm_toolchain.verify_wasm_llvm_nm(
        ROOT,
        environ={"MOLT_LLVM_NM": raw, "PATH": str(selected.parent)},
    )
    assert verification.path.samefile(selected)
    assert commands == [[str(selected.absolute()), "--version"]]
    assert (
        verification.executable_identity.sha256 == hashlib.sha256(b"reader").hexdigest()
    )


@pytest.mark.parametrize("damage", ["content", "retarget"])
def test_tool_version_preserves_live_content_and_alias_custody(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    damage: str,
) -> None:
    content = (
        tmp_path
        / "OneDrive - content"
        / ("llvm-nm.exe" if os.name == "nt" else "llvm-nm")
    )
    _write(content, "reader")
    selected = content
    if damage == "retarget":
        selected = tmp_path / ("llvm-nm.exe" if os.name == "nt" else "llvm-nm")
        try:
            selected.symlink_to(content)
        except OSError as exc:
            pytest.skip(f"file symlink capability unavailable: {exc}")
    replacement = tmp_path / "replacement"
    _write(replacement, "reader")  # Equal content is not equal entrypoint identity.

    def run(command, **kwargs):
        assert command == [str(selected.absolute()), "--version"]
        if damage == "content":
            content.write_bytes(b"edited")
        else:
            selected.unlink()
            selected.symlink_to(replacement)
        return SimpleNamespace(
            returncode=0, stdout=f"LLVM version {_WASI.llvm_version}", stderr=""
        )

    install_module_view(monkeypatch, "subprocess", subprocess, llvm_toolchain, run=run)
    with pytest.raises(LlvmToolchainConfigError, match="changed"):
        llvm_toolchain._tool_version_fact_and_identity(
            tmp_path,
            "llvm-nm",
            selected,
            expected_version=_WASI.llvm_version,
            exact_version=True,
        )


@pytest.mark.parametrize(
    "selection",
    [
        '"{selected}',
        '"{selected}" --version',
        "llvm-nm --version",
    ],
)
def test_wasm_llvm_nm_rejects_invalid_executable_selections(
    tmp_path: Path,
    selection: str,
) -> None:
    selected = tmp_path / "selected tools" / "llvm-nm"
    _write(selected, "reader")

    with pytest.raises(
        LlvmToolchainConfigError,
        match="valid executable selection|without arguments",
    ):
        llvm_toolchain._explicit_wasm_tool(
            selection.format(selected=selected),
            selector="MOLT_LLVM_NM",
            environment={"PATH": str(selected.parent)},
        )


def test_cli_projects_verified_sdk_identity_to_github_environment(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setattr(
        llvm_toolchain,
        "select_native_llvm_link_plan",
        lambda _root, verification, **_kwargs: _projection_plan(verification),
    )
    prefix = tmp_path / "llvm-22"
    llvm_config = tmp_path / "bin" / "llvm-config-22"
    verification = llvm_toolchain.LlvmPrefixVerification(
        prefix=prefix,
        llvm_config=llvm_config,
        version="22.1.8",
        host_target="x86_64-unknown-linux-gnu",
        targets=("WebAssembly", "X86"),
        assets=(),
        tool_versions=(),
        library_facts=(),
        content_facts=(),
        content_digest=None,
        link_closure=(),
        link_probe=(),
        release=None,
    )
    monkeypatch.setattr(
        llvm_toolchain,
        "verify_available_llvm_toolchain",
        lambda _root: verification,
    )
    github_env = tmp_path / "github-env"

    assert (
        llvm_toolchain.main(
            [
                "--root",
                str(ROOT),
                "--verify",
                "--format",
                "json",
                "--github-env",
                str(github_env),
            ]
        )
        == 0
    )

    projected = github_env.read_text(encoding="utf-8")
    assert f"MOLT_LLVM_PREFIX={prefix}" in projected
    assert f"LLVM_SYS_221_PREFIX={llvm_config.parent.parent}" in projected
    assert f"LLVM_CONFIG_PATH={llvm_config}" in projected
    assert json.loads(capsys.readouterr().out)["llvm_config"] == str(llvm_config)


def test_cached_attestation_projects_compile_link_proof_without_rerunning_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch)
    verification = verify_llvm_toolchain_prefix(
        ROOT,
        prefix,
        expected_targets=("X86", "WebAssembly"),
        content_policy="full",
    )
    write_llvm_toolchain_attestation(
        ROOT,
        verification,
        projects=("clang", "lld", "mlir", "polly"),
    )
    monkeypatch.setattr(
        "molt.llvm_toolchain._compile_link_probe",
        lambda *_args, **_kwargs: pytest.fail("cached proof reran compile-link probe"),
    )

    cached = verify_llvm_toolchain_prefix(
        ROOT,
        prefix,
        expected_targets=("X86", "WebAssembly"),
        require_attestation=True,
        content_policy="cached",
    )
    assert cached.link_probe == verification.link_probe


def test_attestation_projects_one_full_content_verification_without_rehashing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch)
    calls: list[bool] = []
    real_content_manifest = llvm_toolchain._content_manifest

    def counted(prefix_arg, paths, *, hash_contents):
        calls.append(hash_contents)
        return real_content_manifest(prefix_arg, paths, hash_contents=hash_contents)

    monkeypatch.setattr("molt.llvm_toolchain._content_manifest", counted)
    verification = verify_llvm_toolchain_prefix(
        ROOT,
        prefix,
        expected_targets=("X86", "WebAssembly"),
        content_policy="full",
    )
    write_llvm_toolchain_attestation(
        ROOT,
        verification,
        projects=("clang", "lld", "mlir", "polly"),
    )

    assert calls.count(True) == 1
    assert calls.count(False) == 1


def test_attestation_publication_rejects_tool_drift_after_verification(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch)
    verification = verify_llvm_toolchain_prefix(
        ROOT,
        prefix,
        expected_targets=("X86", "WebAssembly"),
    )
    suffix = ".exe" if os.name == "nt" else ""
    _write(prefix / "bin" / f"clang{suffix}", "substituted")

    with pytest.raises(LlvmToolchainConfigError, match="changed before attestation"):
        write_llvm_toolchain_attestation(
            ROOT,
            verification,
            projects=("clang", "lld", "mlir", "polly"),
        )


def test_attestation_publication_rejects_header_drift_after_full_verification(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch)
    verification = verify_llvm_toolchain_prefix(
        ROOT,
        prefix,
        expected_targets=("X86", "WebAssembly"),
        content_policy="full",
    )
    header = prefix / "include" / "llvm" / "Test.h"
    original = header.stat()
    _write(header, "header-b")
    os.utime(header, ns=(original.st_atime_ns, original.st_mtime_ns))

    with pytest.raises(LlvmToolchainConfigError, match="changed before attestation"):
        write_llvm_toolchain_attestation(
            ROOT,
            verification,
            projects=("clang", "lld", "mlir", "polly"),
        )


def test_verifier_refuses_manifest_release_with_mixed_patch_tools(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_llvm_config(prefix, monkeypatch)

    def run(command, **_kwargs):
        if "-std=c++17" in command:
            return SimpleNamespace(returncode=0, stdout="", stderr="")
        name = Path(command[0]).name.lower()
        output = (
            "22.1.8\n"
            if name.startswith("llvm-config")
            else "clang version 22.1.9\n"
            if name.startswith("clang")
            else "LLD 22.1.8\n"
            if "lld" in name
            else "LLVM version 22.1.8\n"
        )
        return SimpleNamespace(returncode=0, stdout=output, stderr="")

    install_module_view(monkeypatch, "subprocess", subprocess, llvm_toolchain, run=run)
    with pytest.raises(LlvmToolchainConfigError, match="expected exactly 22.1.8"):
        verify_llvm_toolchain_prefix(
            ROOT,
            prefix,
            expected_targets=("X86", "WebAssembly"),
            content_policy="full",
        )


def test_staged_attestation_targets_published_prefix(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    staging = tmp_path / ".llvm.staging"
    published = tmp_path / "llvm"
    _write_complete_llvm_prefix(staging)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(staging, monkeypatch)
    verification = verify_llvm_toolchain_prefix(
        ROOT,
        staging,
        expected_targets=("X86", "WebAssembly"),
        content_policy="full",
    )

    attestation = write_llvm_toolchain_attestation(
        ROOT,
        verification,
        projects=("clang", "lld", "mlir", "polly"),
        published_prefix=published,
    )
    payload = json.loads(attestation.read_text(encoding="utf-8"))

    assert payload["prefix"] == str(published.resolve())
    assert payload["custody"] == "manifest-release-noncanonical-prefix"
    assert payload["llvm_config"] == str(
        published.resolve() / verification.llvm_config.relative_to(staging.resolve())
    )


def test_complete_prefix_verifier_rejects_missing_linker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    suffix = ".exe" if os.name == "nt" else ""
    host_linker = (
        "lld-link"
        if os.name == "nt"
        else "ld64.lld"
        if sys.platform == "darwin"
        else "ld.lld"
    )
    (prefix / "bin" / f"{host_linker}{suffix}").unlink()
    _mock_llvm_config(prefix, monkeypatch)

    with pytest.raises(LlvmToolchainConfigError, match="missing required tool"):
        verify_llvm_toolchain_prefix(
            ROOT,
            prefix,
            expected_targets=("X86", "WebAssembly"),
        )


def test_complete_prefix_verifier_rejects_missing_mlir_c_sdk_header(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    (prefix / "include" / "mlir-c" / "IR.h").unlink()
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch)

    with pytest.raises(LlvmToolchainConfigError, match="missing required SDK file"):
        verify_llvm_toolchain_prefix(
            ROOT,
            prefix,
            expected_targets=("X86", "WebAssembly"),
        )


def test_prefix_verification_rejects_mismatched_config_version(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_llvm_config(prefix, monkeypatch, version="21.1.7")
    _mock_tool_process_versions(monkeypatch)

    with pytest.raises(LlvmToolchainConfigError, match="found 21.1.7"):
        verify_llvm_toolchain_prefix(
            ROOT,
            prefix,
            expected_targets=("X86", "WebAssembly"),
        )


def test_canonical_prefix_requires_exact_patch_for_every_companion_tool(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(tmp_path))
    prefix = llvm_toolchain.managed_llvm_paths(ROOT).prefix
    _write_complete_llvm_prefix(prefix)
    _mock_llvm_config(prefix, monkeypatch)

    def run(command, **_kwargs):
        if "-std=c++17" in command:
            return SimpleNamespace(returncode=0, stdout="", stderr="")
        name = Path(command[0]).name.lower()
        output = (
            "22.1.8\n"
            if name.startswith("llvm-config")
            else "clang version 22.1.9\n"
            if name.startswith("clang")
            else "LLD 22.1.8\n"
            if "lld" in name
            else "LLVM version 22.1.8\n"
        )
        return SimpleNamespace(returncode=0, stdout=output, stderr="")

    install_module_view(monkeypatch, "subprocess", subprocess, llvm_toolchain, run=run)
    with pytest.raises(LlvmToolchainConfigError, match="expected exactly 22.1.8"):
        verify_llvm_toolchain_prefix(
            ROOT,
            prefix,
            expected_targets=("X86", "WebAssembly"),
        )


def test_compile_link_probe_uses_verified_host_linker_by_absolute_path(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    clangxx = prefix / "bin" / ("clang++.exe" if os.name == "nt" else "clang++")
    linker = (
        prefix
        / "bin"
        / (
            "lld-link.exe"
            if os.name == "nt"
            else "ld64.lld"
            if sys.platform == "darwin"
            else "ld.lld"
        )
    )
    library = prefix / "lib" / "LLVMCore.lib"
    for path in (clangxx, linker, library):
        _write(path, "")
    commands: list[tuple[list[str], dict[str, str]]] = []

    def run(command, **kwargs):
        commands.append((command, kwargs["env"]))
        return SimpleNamespace(returncode=0, stdout="", stderr="")

    install_module_view(monkeypatch, "subprocess", subprocess, llvm_toolchain, run=run)
    monkeypatch.setattr(
        "molt.platform_toolchain.select_darwin_toolchain",
        lambda _env: SimpleNamespace(environment=lambda: {"SDKROOT": "/pinned-sdk"}),
    )
    proof = llvm_toolchain._compile_link_probe(
        prefix,
        clangxx,
        linker,
        ("lib/LLVMCore.lib",),
        environ={"MOLT_SDK_PROBE_CONTEXT": "explicit"},
    )

    [(command, env)] = commands
    assert f"--ld-path={linker}" in command
    assert env["MOLT_SDK_PROBE_CONTEXT"] == "explicit"
    assert proof[1] == f"linker:bin/{linker.name}"
    # Upstream clang finds the macOS SDK only through SDKROOT.
    assert (env.get("SDKROOT") == "/pinned-sdk") == (sys.platform == "darwin")


def _link_test_layout(
    prefix: Path, *, libdir: Path | None = None, includedir: Path | None = None
) -> llvm_toolchain._LlvmConfigLayout:
    return llvm_toolchain._LlvmConfigLayout(
        "22.1.8",
        "x86_64-test",
        ("X86", "WebAssembly"),
        str(libdir or prefix / "lib"),
        str(includedir or prefix / "include"),
    )


def test_windows_style_llvm_config_link_closure_resolves_dot_lib(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    library = prefix / "lib" / "LLVMCore.lib"
    _write(library, "library")

    def run(_executable: Path, *arguments: str, probe_timeout=None) -> str:
        if arguments == ("--libnames", "--link-static"):
            return "LLVMCore.lib"
        if arguments == ("--system-libs", "--link-static"):
            return ""
        raise AssertionError(arguments)

    monkeypatch.setattr("molt.llvm_toolchain._run_llvm_config", run)
    rendered, paths = llvm_toolchain._llvm_link_closure(
        prefix, prefix / "bin" / "llvm-config", layout=_link_test_layout(prefix)
    )
    assert rendered == ("lib/LLVMCore.lib",)
    assert paths == (library.resolve(),)


@pytest.mark.skipif(os.name != "nt", reason="Windows llvm-config quoting policy")
def test_windows_llvm_config_link_closure_preserves_quoted_absolute_paths(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "prefix with spaces"
    library = prefix / "lib" / "LLVMCore.lib"
    _write(library, "library")

    def run(_executable: Path, *arguments: str, probe_timeout=None) -> str:
        if arguments == ("--libnames", "--link-static"):
            return f'"{library}"'
        if arguments == ("--system-libs", "--link-static"):
            return '"C:\\Program Files\\Windows Kits\\kernel32.lib"'
        raise AssertionError(arguments)

    monkeypatch.setattr("molt.llvm_toolchain._run_llvm_config", run)
    rendered, paths = llvm_toolchain._llvm_link_closure(
        prefix, prefix / "bin" / "llvm-config.exe", layout=_link_test_layout(prefix)
    )
    assert rendered == (
        "lib/LLVMCore.lib",
        r"system:C:\Program Files\Windows Kits\kernel32.lib",
    )
    assert paths == (library.resolve(),)


@pytest.mark.parametrize("defer", [False, True])
def test_complete_prefix_verifier_requires_real_compile_link_probe(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, defer: bool
) -> None:
    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_llvm_config(prefix, monkeypatch)

    def run(command, **_kwargs):
        if "-std=c++17" in command:
            return SimpleNamespace(
                returncode=1,
                stdout="",
                stderr="undefined reference to llvm::LLVMContext",
            )
        name = Path(command[0]).name.lower()
        output = (
            "22.1.8\n"
            if name.startswith("llvm-config")
            else "LLD 22.1.8\n"
            if "lld" in name
            else "clang version 22.1.8\n"
            if name.startswith("clang")
            else "LLVM version 22.1.8\n"
        )
        return SimpleNamespace(returncode=0, stdout=output, stderr="")

    install_module_view(monkeypatch, "subprocess", subprocess, llvm_toolchain, run=run)
    if defer:
        verification = verify_llvm_toolchain_prefix(
            ROOT,
            prefix,
            expected_targets=("X86", "WebAssembly"),
            defer_link_probe=True,
        )
        with pytest.raises(LlvmToolchainConfigError, match="unprobed LLVM/MLIR prefix"):
            llvm_toolchain.write_llvm_toolchain_attestation(
                ROOT, verification, projects=()
            )
        probe = verification.deferred_link_probe
        assert probe is not None
        with pytest.raises(LlvmToolchainConfigError, match="compile and link together"):
            probe.run()
        Path(probe.linker.content_path).write_bytes(b"changed linker")
        with pytest.raises(ValueError, match="changed"):
            probe.run()
    else:
        with pytest.raises(LlvmToolchainConfigError, match="compile and link together"):
            verify_llvm_toolchain_prefix(
                ROOT,
                prefix,
                expected_targets=("X86", "WebAssembly"),
            )


def test_canonical_prefix_requires_exact_manifest_patch_release(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(tmp_path))
    prefix = llvm_toolchain.managed_llvm_paths(ROOT).prefix
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch, version="22.1.9")

    with pytest.raises(LlvmToolchainConfigError, match="expected exactly 22.1.8"):
        verify_llvm_toolchain_prefix(
            ROOT,
            prefix,
            version="22.1.8",
            expected_targets=("X86", "WebAssembly"),
        )


def test_canonical_prefix_accepts_supported_target_superset(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(tmp_path))
    prefix = llvm_toolchain.managed_llvm_paths(ROOT).prefix
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch, targets="AArch64 WebAssembly X86")

    verification = verify_llvm_toolchain_prefix(
        ROOT,
        prefix,
        version="22.1.8",
        expected_targets=("X86", "WebAssembly"),
    )

    assert verification.targets == ("AArch64", "WebAssembly", "X86")


def test_a_superset_toolchain_serves_every_contract_it_satisfies(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """One shared toolchain serves an older and a newer contract (HF-989):
    an attested prefix with an extra target verifies against a contract that
    does not require it, and a contract requiring a target it lacks refuses.
    A digest-equality check broke every main-based build on 2026-11-29."""
    from dataclasses import replace as replace_contract

    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch, targets="AArch64 WebAssembly X86")
    verification = verify_llvm_toolchain_prefix(
        ROOT, prefix, expected_targets=("AArch64", "X86", "WebAssembly")
    )
    write_llvm_toolchain_attestation(
        ROOT, verification, projects=("clang", "lld", "mlir", "polly")
    )
    current = llvm_toolchain.load_llvm_architecture_contract(ROOT)

    def contract_with(*targets: str) -> None:
        other = replace_contract(current, required_targets=targets, digest="0" * 64)
        monkeypatch.setattr(
            llvm_toolchain, "load_llvm_architecture_contract", lambda _root: other
        )

    contract_with("WebAssembly")  # an older contract: X86 and AArch64 are extra
    verified = verify_llvm_toolchain_prefix(
        ROOT, prefix, expected_targets=("WebAssembly",), require_attestation=True
    )
    assert verified.targets == ("AArch64", "WebAssembly", "X86")
    contract_with("RISCV", "WebAssembly")  # a contract this toolchain lacks
    with pytest.raises(LlvmToolchainConfigError, match="missing required targets"):
        verify_llvm_toolchain_prefix(ROOT, prefix, require_attestation=True)


def test_managed_attestation_rejects_live_asset_drift(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch)
    verification = verify_llvm_toolchain_prefix(
        ROOT,
        prefix,
        expected_targets=("X86", "WebAssembly"),
    )
    write_llvm_toolchain_attestation(
        ROOT,
        verification,
        projects=("clang", "lld", "mlir", "polly"),
    )
    _write(prefix / "lib" / "MLIRDrift.lib", "drift")

    with pytest.raises(
        LlvmToolchainConfigError,
        match=r"attestation drift.*tools/bootstrap_llvm\.py --reattest",
    ):
        verify_llvm_toolchain_prefix(
            ROOT,
            prefix,
            expected_targets=("X86", "WebAssembly"),
            require_attestation=True,
        )


def test_content_manifest_hashes_distinct_paths_when_inode_identity_is_zero(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    left = prefix / "include" / "left.h"
    right = prefix / "include" / "right.h"
    _write(left, "left")
    _write(right, "rght")
    real_stat = Path.stat
    targets = {str(left.absolute()), str(right.absolute())}

    def zero_inode(path: Path, *args, **kwargs):
        observed = real_stat(path, *args, **kwargs)
        if str(path.absolute()) not in targets:
            return observed
        return SimpleNamespace(
            st_dev=0,
            st_ino=0,
            st_size=observed.st_size,
            st_mtime_ns=observed.st_mtime_ns,
            st_ctime_ns=observed.st_ctime_ns,
        )

    monkeypatch.setattr(Path, "stat", zero_inode)
    facts, digest = llvm_toolchain._content_manifest(
        prefix,
        (left, right),
        hash_contents=True,
    )
    assert digest is not None
    assert facts[0].sha256 != facts[1].sha256


def test_managed_attestation_rejects_substituted_tool(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch)
    verification = verify_llvm_toolchain_prefix(
        ROOT,
        prefix,
        expected_targets=("X86", "WebAssembly"),
    )
    write_llvm_toolchain_attestation(
        ROOT,
        verification,
        projects=("clang", "lld", "mlir", "polly"),
    )
    suffix = ".exe" if os.name == "nt" else ""
    _write(prefix / "bin" / f"clang{suffix}", "substituted")

    with pytest.raises(LlvmToolchainConfigError, match="attestation drift"):
        verify_llvm_toolchain_prefix(
            ROOT,
            prefix,
            expected_targets=("X86", "WebAssembly"),
            require_attestation=True,
        )


@pytest.mark.parametrize(
    ("relative_path", "replacement"),
    (
        ("include/llvm/Test.h", "header-b"),
        ("include/clang/Test.h", "clang-header-b"),
        ("lib/clang/22/include/stddef.h", "resource-header-b"),
        ("lib/LLVMCore.lib", "library-b"),
    ),
)
def test_managed_attestation_rejects_same_size_content_substitution_with_restored_mtime(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    relative_path: str,
    replacement: str,
) -> None:
    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch)
    verification = verify_llvm_toolchain_prefix(
        ROOT,
        prefix,
        expected_targets=("X86", "WebAssembly"),
    )
    write_llvm_toolchain_attestation(
        ROOT,
        verification,
        projects=("clang", "lld", "mlir", "polly"),
    )
    target = prefix / relative_path
    original = target.stat()
    _write(target, replacement)
    os.utime(target, ns=(original.st_atime_ns, original.st_mtime_ns))

    with pytest.raises(LlvmToolchainConfigError, match="content digest drift"):
        verify_llvm_toolchain_prefix(
            ROOT,
            prefix,
            expected_targets=("X86", "WebAssembly"),
            require_attestation=True,
        )


def test_unavailable_ntfs_change_time_forces_content_hashing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prefix = tmp_path / "llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch)
    verification = verify_llvm_toolchain_prefix(
        ROOT,
        prefix,
        expected_targets=("X86", "WebAssembly"),
    )
    write_llvm_toolchain_attestation(
        ROOT,
        verification,
        projects=("clang", "lld", "mlir", "polly"),
    )
    target = prefix / "include" / "llvm" / "Test.h"
    original = target.stat()
    _write(target, "header-b")
    os.utime(target, ns=(original.st_atime_ns, original.st_mtime_ns))
    monkeypatch.setattr(
        "molt.llvm_toolchain.content_change_time_ns", lambda *_args: None
    )

    with pytest.raises(LlvmToolchainConfigError, match="content digest drift"):
        verify_llvm_toolchain_prefix(
            ROOT,
            prefix,
            expected_targets=("X86", "WebAssembly"),
            require_attestation=True,
            content_policy="cached",
        )


@pytest.mark.parametrize("platform", ["darwin", "linux"])
def test_projection_hands_bindgen_the_selected_macos_sdk_only_on_darwin(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, platform: str
) -> None:
    # mlir-sys bindgen failed with "'inttypes.h' file not found" on macOS:
    # upstream libclang finds the SDK only through SDKROOT.
    from molt import platform_toolchain

    class Selected:
        def environment(self) -> dict[str, str]:
            return {
                "DEVELOPER_DIR": "/Xcode/Developer",
                "SDKROOT": "/Xcode/MacOSX.sdk",
                "MACOSX_DEPLOYMENT_TARGET": "26.5",
            }

    install_module_view(monkeypatch, "sys", sys, llvm_toolchain, platform=platform)
    monkeypatch.setattr(
        platform_toolchain, "select_darwin_toolchain", lambda _env: Selected()
    )
    prefix = tmp_path / "llvm-22"
    verification = llvm_toolchain.LlvmPrefixVerification(
        prefix=prefix,
        llvm_config=prefix / "bin" / "llvm-config",
        version="22.1.8",
        host_target="x86_64-unknown-linux-gnu",
        targets=("AArch64", "WebAssembly"),
        assets=(),
        tool_versions=(),
        library_facts=(),
        content_facts=(),
        content_digest=None,
        link_closure=(),
        link_probe=(),
        release=None,
    )

    projected = llvm_toolchain.project_llvm_toolchain_environment(
        ROOT,
        verification,
        environ={"PATH": "/usr/bin"},
        native_link_plan=_projection_plan(verification),
    )

    if platform == "darwin":
        assert projected["SDKROOT"] == "/Xcode/MacOSX.sdk"
        assert projected["DEVELOPER_DIR"] == "/Xcode/Developer"
    else:
        assert "SDKROOT" not in projected and "DEVELOPER_DIR" not in projected
    assert "MACOSX_DEPLOYMENT_TARGET" not in projected


def test_wasi_c_abi_projection_matches_independent_wire(tmp_path: Path) -> None:
    from tests.runtime_build_identity_helper import (
        RuntimeFixtureRoot,
        runtime_wasi_c_abi_plan,
    )
    from molt.wasi_sdk_identity import WasiCAbiProjection

    plan = runtime_wasi_c_abi_plan(RuntimeFixtureRoot(tmp_path))
    # Literal role/header order is an independent wire oracle also exercised by
    # runtime/molt-runtime/tests/wasm_cdylib_exports.rs.
    receipt = json.loads(
        (plan.sdk.parent / INSTALL_RECEIPT_FILENAME).read_text(encoding="utf-8")
    )
    fields = [
        "molt.wasi-c-abi.v2",
        "wasm32-wasip1",
        "single",
        WASI_SDK_VERSION,
        WASI_LLVM,
        receipt["tree"]["sha256"],
        str(plan.sdk),
        str(plan.sysroot),
        str(plan.include),
        str(plan.driver),
        str(plan.linker),
    ]
    for role in ("libc", "long_double", "compiler_rt", "crt_command", "crt_reactor"):
        path = plan.path(role)
        fields.extend(
            (
                role,
                str(path),
                str(path.stat().st_size),
                hashlib.sha256(path.read_bytes()).hexdigest(),
            )
        )
    expected = "\0".join(fields).encode("utf-8").hex()
    assert plan.encode() == expected
    assert WasiCAbiProjection.decode(expected) == plan
    for index, invalid in (
        (0, "molt.wasi-c-abi.v0"),
        (1, "wasm32-wasip2"),
        (2, "threads"),
        (3, "３４.0"),
        (4, "23.０.0"),
        (11, "compiler_rt"),
        (13, "01"),
        (13, "true"),
        (13, "8589934593"),
        (14, "A" * 64),
    ):
        changed = fields.copy()
        changed[index] = invalid
        with pytest.raises(ValueError):
            WasiCAbiProjection.decode("\0".join(changed).encode("utf-8").hex())
    if os.name != "nt":
        changed = fields.copy()
        changed[6] = "/" + changed[6]
        with pytest.raises(ValueError, match="canonical absolute"):
            WasiCAbiProjection.decode("\0".join(changed).encode("utf-8").hex())
    for invalid in (expected.upper(), expected + "00", "aa" * 16001, "zz", "00ff"):
        with pytest.raises(ValueError):
            WasiCAbiProjection.decode(invalid)


def test_wasi_projection_rejects_shape_before_encoding(tmp_path: Path) -> None:
    from dataclasses import replace
    from tests.runtime_build_identity_helper import (
        RuntimeFixtureRoot,
        runtime_wasi_c_abi_plan,
    )

    plan = runtime_wasi_c_abi_plan(RuntimeFixtureRoot(tmp_path))
    role, path, size, digest = plan.files[0]
    for invalid in (
        replace(plan, files=plan.files * 2),
        replace(plan, files=list(plan.files)),
        replace(plan, files=((role, path, True, digest), *plan.files[1:])),
        replace(plan, files=(plan.files[1], plan.files[0], *plan.files[2:])),
        replace(plan, sdk_version="9" * 129 + ".0"),
        replace(plan, sdk=Path("/" + "x" * 16001)),
    ):
        with pytest.raises(ValueError):
            invalid.encode()


def test_wasi_projection_declares_one_installed_protocol_source() -> None:
    import tomllib

    package = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    assert (
        "wasi_c_abi_protocol.txt"
        in package["tool"]["setuptools"]["package-data"]["molt"]
    )
    rust = (ROOT / "runtime/build_support/wasi_sysroot.rs").read_text(encoding="utf-8")
    assert 'include_str!("../../src/molt/wasi_c_abi_protocol.txt")' in rust
    assert (ROOT / "src/molt/wasi_c_abi_protocol.txt").read_text(
        encoding="ascii"
    ).splitlines() == [
        "schema=molt.wasi-c-abi.v2",
        "target=wasm32-wasip1",
        "variant=single",
        "linker_flavor=wasm-ld",
        "link_self_contained=no",
        "max_chars=32000",
        "max_member_bytes=8589934592",
        "max_version_chars=128",
        "max_path_chars=16000",
        "header=sdk_version,llvm_version,tree_sha256,sdk,sysroot,include,driver,linker",
        "members=libc,long_double,compiler_rt,crt_command,crt_reactor",
    ]


@pytest.mark.parametrize(
    "missing", ["libc", "long_double", "compiler_rt", "crt_command", "crt_reactor"]
)
def test_selected_wasi_generation_requires_complete_c_runtime_at_explicit_verification(
    tmp_path: Path, missing: str
) -> None:
    from tests.runtime_build_identity_helper import (
        RuntimeFixtureRoot,
        provisioned_wasi_sdk_fixture,
    )

    install = provisioned_wasi_sdk_fixture(RuntimeFixtureRoot(tmp_path))
    plan = llvm_toolchain.wasi_c_abi_plan(install)
    plan.path(missing).unlink()
    environment = {"WASI_SDK_PATH": str(install.sdk), "UNRELATED": "preserved"}
    llvm_toolchain.apply_provisioned_wasm_toolchain(ROOT, environment)
    assert environment["UNRELATED"] == "preserved"
    assert (
        llvm_toolchain.wasi_c_abi_plan(
            llvm_toolchain.load_wasi_sdk_installation(
                ROOT, install.prefix, verify_tree=False
            )
        )
        == plan
    )
    before_verification = dict(environment)
    with pytest.raises(
        llvm_toolchain.LlvmToolchainConfigError,
        match="content identity|tree|incomplete",
    ):
        llvm_toolchain.load_wasi_sdk_installation(
            ROOT, install.prefix, verify_tree=True
        )
    assert environment == before_verification


def test_managed_nm_recognizes_canonical_install_under_ancestor_alias(
    tmp_path, monkeypatch
):
    parent = tmp_path / "real"
    parent.mkdir()
    prefix = _write_wasi_sdk_installation(parent)
    alias = tmp_path / "alias"
    try:
        alias.symlink_to(parent, target_is_directory=True)
    except OSError:
        pytest.skip("directory aliases unavailable")
    lexical = alias / prefix.relative_to(parent)
    asset = llvm_toolchain.wasi_sdk_host_asset(ROOT)
    selected_path = lexical / "sdk" / "bin" / executable_filename("llvm-nm", asset.id)
    monkeypatch.setattr(
        llvm_toolchain,
        "_tool_version_fact_and_identity",
        lambda *args, **kwargs: pytest.fail("managed alias entered external verifier"),
    )
    selected = llvm_toolchain.verify_wasm_llvm_nm(
        ROOT,
        environ={
            "MOLT_TARGET_ROOT": str(alias),
            "MOLT_LLVM_NM": str(selected_path),
            "PATH": "",
        },
    )
    assert selected.path == selected_path
    assert isinstance(selected.executable_identity, llvm_toolchain.WasiSdkInstallation)
    assert selected.executable_identity.prefix == prefix.resolve()


@pytest.mark.parametrize("rust_target", ["wasm32-wasip1", "wasm32-unknown-unknown"])
def test_projected_sdk_target_flags_have_complete_ordered_search_context(
    tmp_path, rust_target
):
    prefix = _write_wasi_sdk_installation(tmp_path)
    installation = llvm_toolchain.load_wasi_sdk_installation(
        ROOT, prefix, verify_tree=False
    )
    plan = llvm_toolchain.wasi_c_abi_plan(installation)
    dirs = (plan.path("libc").parent, plan.path("compiler_rt").parent)
    user = tmp_path / "user-libraries"
    prior = {
        "CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS": FlagStringRule.CARGO_LIST.encode(
            ("-L", "native=" + str(user), "--cfg", "kept"),
            variable="CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS",
        ),
        "RUSTFLAGS": "--cfg native_unchanged",
        "PATH": "native-path",
    }
    key = "CARGO_TARGET_" + rust_target.upper().replace("-", "_") + "_RUSTFLAGS"
    prior[key] = prior.pop("CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS")
    projected = llvm_toolchain.project_wasm_toolchain_environment(
        installation, environ=prior, rust_target=rust_target
    )
    prefix = ("-L", "native=" + str(dirs[0]), "-L", "native=" + str(dirs[1]))
    assert FlagStringRule.CARGO_LIST.decode(projected[key])[:4] == prefix
    assert projected[key.removesuffix("RUSTFLAGS") + "LINKER"] == str(plan.linker)
    if rust_target == "wasm32-wasip1":
        assert "CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS" not in projected
        assert "CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_LINKER" not in projected
    assert FlagStringRule.CARGO_LIST.decode(projected[key])[4:8] == (
        "-L",
        "native=" + str(user),
        "--cfg",
        "kept",
    )
    assert projected["RUSTFLAGS"] == prior["RUSTFLAGS"]
    assert projected["PATH"] == prior["PATH"]
    assert (
        llvm_toolchain.project_wasm_toolchain_environment(
            installation, environ=projected, rust_target=rust_target
        )
        == projected
    )
    applied = dict(projected)
    llvm_toolchain.apply_provisioned_wasm_toolchain(
        ROOT, applied, installation=installation, rust_target=rust_target
    )
    assert ProcessEnvironment(applied) == projected


def test_production_llvm_feature_keeps_pin_and_has_one_link_owner():
    import tomllib
    from molt.compiler_distribution import PRODUCTION_COMPILER_FEATURES

    manifest = tomllib.loads(
        (ROOT / "runtime/molt-backend-native/Cargo.toml").read_text("utf-8")
    )
    assert "llvm22-1" in manifest["dependencies"]["inkwell"]["features"]
    assert "inkwell/llvm22-1-no-llvm-linking" in manifest["features"]["llvm"]
    assert "dep:molt-llvm-link" in manifest["features"]["llvm"]
    assert not any("force-static" in item for item in manifest["features"]["llvm"])
    assert required_llvm_backend_pin(ROOT).default_release == "22.1.8"
    assert PRODUCTION_COMPILER_FEATURES == (
        "llvm",
        "native-backend",
    )


def test_sdk_link_closure_captures_codegen_archives_and_static_system_flags(
    tmp_path, monkeypatch
):
    prefix = tmp_path / "sdk"
    libraries = ("libLLVMCore.a", "libLLVMX86CodeGen.a", "libLLVMAArch64CodeGen.a")
    for name in libraries:
        _write(prefix / "lib" / name, "archive")
    calls = []

    def query(_executable, *arguments, probe_timeout=None):
        calls.append(arguments)
        if arguments == ("--libnames", "--link-static"):
            return " ".join(libraries)
        if arguments == ("--system-libs", "--link-static"):
            return "-lm -lpthread"
        raise AssertionError(arguments)

    monkeypatch.setattr(llvm_toolchain, "_run_llvm_config", query)
    rendered, paths = llvm_toolchain._llvm_link_closure(
        prefix, prefix / "bin/llvm-config", layout=_link_test_layout(prefix)
    )
    assert rendered == (
        "lib/libLLVMCore.a",
        "lib/libLLVMX86CodeGen.a",
        "lib/libLLVMAArch64CodeGen.a",
        "system:-lm",
        "system:-lpthread",
    )
    assert paths == tuple((prefix / "lib" / name).resolve() for name in libraries)
    assert calls == [
        ("--libnames", "--link-static"),
        ("--system-libs", "--link-static"),
    ]


@pytest.mark.parametrize(
    "library", ["-lLLVMCore", "libLLVM.so", "libLLVM.dylib", "missing.a"]
)
def test_sdk_static_admission_never_substitutes_shared_library(
    tmp_path, monkeypatch, library
):
    prefix = tmp_path / "sdk"
    _write(prefix / "lib/libLLVM.so", "shared")
    _write(prefix / "lib/libLLVM.dylib", "shared")

    def query(_path, *args, probe_timeout=None):
        if args == ("--libnames", "--link-static"):
            return library
        return ""

    monkeypatch.setattr(llvm_toolchain, "_run_llvm_config", query)
    with pytest.raises(LlvmToolchainConfigError, match="non-archive|missing library"):
        llvm_toolchain._llvm_link_closure(
            prefix, prefix / "bin/llvm-config", layout=_link_test_layout(prefix)
        )


def test_sdk_verification_keeps_one_config_image_across_all_answers(
    tmp_path, monkeypatch
):
    prefix = tmp_path / "sdk"
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch)
    original = llvm_toolchain._run_llvm_config

    def replace_after_version(path, *args, probe_timeout=None):
        result = original(path, *args, probe_timeout=probe_timeout)
        if args[0] == "--version":
            path.write_bytes(b"different executable with same reported version")
        return result

    monkeypatch.setattr(llvm_toolchain, "_run_llvm_config", replace_after_version)
    with pytest.raises(ValueError, match="changed"):
        verify_llvm_toolchain_prefix(
            ROOT, prefix, expected_targets=("X86", "WebAssembly")
        )


@pytest.mark.parametrize("option", ["--libdir", "--includedir"])
def test_sdk_config_must_select_the_captured_library_and_header_roots(
    tmp_path, monkeypatch, option
):
    prefix = tmp_path / "sdk"
    _write(prefix / "lib/libLLVMCore.a", "archive")

    def query(_path, *args, probe_timeout=None):
        return {
            ("--libnames", "--link-static"): "libLLVMCore.a",
            ("--system-libs", "--link-static"): "",
        }[args]

    monkeypatch.setattr(llvm_toolchain, "_run_llvm_config", query)
    uncaptured = tmp_path / "uncaptured"
    layout = _link_test_layout(
        prefix,
        libdir=uncaptured if option == "--libdir" else None,
        includedir=uncaptured if option == "--includedir" else None,
    )
    with pytest.raises(
        LlvmToolchainConfigError, match="escapes the admitted SDK layout"
    ):
        llvm_toolchain._llvm_link_closure(
            prefix, prefix / "bin/llvm-config", layout=layout
        )


@pytest.mark.parametrize("installed", [False, True])
def test_sdk_and_native_llvm_share_selected_state_without_provisioning(
    tmp_path, monkeypatch, installed
):
    from molt import source_root

    source = ROOT
    if installed:
        source = tmp_path / "bundle" / "source"
        (source / "config").mkdir(parents=True)
        for name in ("llvm_toolchain_releases.toml", "llvm_toolchain_arches.toml"):
            (source / "config" / name).write_bytes(
                (ROOT / "config" / name).read_bytes()
            )
        (source / source_root.MANIFEST_NAME).write_text(
            "classification only", encoding="utf-8"
        )
    selected = tmp_path / "child tools"
    ambient = tmp_path / "ambient tools"
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(ambient))
    env = {"MOLT_TARGET_ROOT": str(selected)}
    pin = required_llvm_backend_pin(ROOT)
    assert pin is not None
    asset = llvm_toolchain.wasi_sdk_host_asset(source)
    assert llvm_toolchain.provisioned_wasi_sdk_prefix(source, environ=env) == (
        selected / "toolchains" / f"{asset.archive_root}-{asset.record_sha256[:16]}"
    )
    paths = llvm_toolchain.managed_llvm_paths(source, pin, environ=env)
    assert paths.root == selected / "toolchains"
    assert llvm_toolchain.managed_llvm_prefix(source, pin, environ=env) == paths.prefix
    assert all(
        selected in path.parents
        for path in (paths.prefix, paths.archive, paths.source_root, paths.build_dir)
    )
    assert not selected.exists() and not ambient.exists()
    if installed:
        home = tmp_path / "home"
        expected = home / "target-root" / "toolchains"
        assert (
            llvm_toolchain.managed_llvm_paths(
                source, pin, environ={"MOLT_HOME": str(home)}
            ).root
            == expected
        )
        assert (
            llvm_toolchain.provisioned_wasi_sdk_prefix(
                source, environ={"MOLT_HOME": str(home)}
            ).parent
            == expected
        )
        assert not home.exists()


@pytest.mark.parametrize("selector", ["native", "sdk"])
def test_tool_state_errors_keep_llvm_admission_boundary(tmp_path, selector):
    selected = tmp_path / "file-not-tool-state"
    selected.write_text("invalid root", encoding="utf-8")
    with pytest.raises(
        LlvmToolchainConfigError, match="toolchain custody is unresolved"
    ):
        if selector == "native":
            llvm_toolchain.managed_llvm_paths(
                ROOT, environ={"MOLT_TARGET_ROOT": str(selected)}
            )
        else:
            llvm_toolchain.provisioned_wasi_sdk_prefix(
                ROOT, environ={"MOLT_TARGET_ROOT": str(selected)}
            )


def test_explicit_native_llvm_keeps_unused_invalid_tool_state_out_of_admission(
    tmp_path, monkeypatch
):
    prefix = tmp_path / "external-llvm"
    _write_complete_llvm_prefix(prefix)
    _mock_tool_process_versions(monkeypatch)
    _mock_llvm_config(prefix, monkeypatch)
    invalid = tmp_path / "invalid-state"
    invalid.write_text("not a directory", encoding="utf-8")
    monkeypatch.setenv("MOLT_TARGET_ROOT", str(invalid))
    # Prefix verification uses a synthetic compiler. The actual guarded platform
    # query boundary is covered by the harness owner, without mocking its env.
    monkeypatch.setattr(
        "molt.platform_toolchain.select_darwin_toolchain",
        lambda _env: SimpleNamespace(environment=lambda: {}),
    )
    verification = verify_llvm_toolchain_prefix(
        ROOT, prefix, expected_targets=("X86", "WebAssembly")
    )
    attestation = write_llvm_toolchain_attestation(
        ROOT, verification, projects=("clang", "lld", "mlir", "polly")
    )
    assert (
        json.loads(attestation.read_text(encoding="utf-8"))["custody"]
        == "manifest-release-noncanonical-prefix"
    )
    with pytest.raises(LlvmToolchainConfigError, match="not a directory"):
        llvm_toolchain.managed_llvm_paths(ROOT)


def test_native_and_sdk_state_share_request_cwd_and_child_home(tmp_path, monkeypatch):
    cwd = tmp_path / "request"
    cwd.mkdir()
    key = "USERPROFILE" if os.name == "nt" else "HOME"
    monkeypatch.setenv(key, str(tmp_path / "ambient"))
    child_home = tmp_path / "child"
    for raw, expected in (("tools", cwd / "tools"), ("~/tools", child_home / "tools")):
        env = {key: str(child_home), "MOLT_TARGET_ROOT": raw}
        assert (
            llvm_toolchain.managed_llvm_paths(ROOT, environ=env, cwd=cwd).root
            == expected / "toolchains"
        )
        assert (
            llvm_toolchain.provisioned_wasi_sdk_prefix(
                ROOT, environ=env, cwd=cwd
            ).parent
            == expected / "toolchains"
        )
    assert (
        llvm_toolchain.selected_wasi_sdk_prefix(
            ROOT, environ={key: str(child_home), "WASI_SDK_PATH": "~/sdk"}, cwd=cwd
        )
        == child_home
    )


def test_external_wasm_nm_does_not_admit_unused_tool_state(tmp_path, monkeypatch):
    selected = tmp_path / "external" / "llvm-nm"
    _write(selected, "reader")
    invalid = tmp_path / "not-a-directory"
    invalid.write_text("file", encoding="utf-8")
    seen = []
    monkeypatch.setattr(
        llvm_toolchain,
        "_tool_version_fact_and_identity",
        _recording_tool_versions(seen),
    )
    env = {"MOLT_LLVM_NM": str(selected), "MOLT_TARGET_ROOT": str(invalid), "PATH": ""}
    actual = llvm_toolchain.verify_wasm_llvm_nm(ROOT, environ=env)
    assert actual.path == selected
    assert actual.executable_identity.sha256 == hashlib.sha256(b"reader").hexdigest()
    assert seen == [("llvm-nm", selected, WASI_LLVM, True)]
    with pytest.raises(
        LlvmToolchainConfigError, match="toolchain custody is unresolved"
    ):
        llvm_toolchain.provisioned_wasi_sdk_prefix(ROOT, environ=env)


def test_sdk_generation_capture_uses_the_selected_request_cwd(tmp_path, monkeypatch):
    cwd = tmp_path / "request"
    prefix = _write_wasi_sdk_installation(cwd / "relative-tools")
    ambient = tmp_path / "ambient"
    ambient.mkdir()
    monkeypatch.chdir(ambient)
    env = {"MOLT_TARGET_ROOT": "relative-tools"}
    selected = llvm_toolchain.resolve_wasi_sdk_tool(
        ROOT, "wasm-ld", environ=env, cwd=cwd
    )
    captured = llvm_toolchain.capture_wasi_sdk_selection(root=ROOT, env=env, cwd=cwd)
    assert Path(captured["sdk"]) == prefix / "sdk"
    assert selected.parent == Path(captured["sdk"]) / "bin"
    assert Path(captured["receipt"]["path"]).parent == prefix
    assert not (ambient / "relative-tools").exists()


def test_llvm_existing_probe_apis_consume_one_external_budget(monkeypatch):
    # This is the existing probe authority; the caller owns elapsed-time policy.
    remaining = [2.0]
    calls = []

    def limit(cap):
        if remaining[0] <= 0:
            raise TimeoutError("item exhausted")
        return min(cap, remaining[0])

    def run(command, **kwargs):
        calls.append(kwargs["timeout"])
        remaining[0] -= 1
        return SimpleNamespace(stdout="22.1.8", stderr="", returncode=0)

    install_module_view(monkeypatch, "subprocess", subprocess, llvm_toolchain, run=run)
    assert (
        llvm_toolchain._run_llvm_config(
            Path("fixture"), "--version", probe_timeout=limit
        )
        == "22.1.8"
    )
    assert llvm_toolchain._llvm_config_version("fixture", probe_timeout=limit) == (
        22,
        1,
        "22.1.8",
    )
    with pytest.raises(TimeoutError, match="item exhausted"):
        llvm_toolchain._run_llvm_config(Path("never"), "--version", probe_timeout=limit)
    assert calls == [2, 1]


def test_expired_llvm_link_probe_does_not_allocate_scratch(monkeypatch):
    def expired(cap):
        raise TimeoutError("item exhausted")

    monkeypatch.setattr(
        llvm_toolchain.tempfile,
        "TemporaryDirectory",
        lambda **kwargs: pytest.fail("expired probe allocated scratch"),
    )
    with pytest.raises(TimeoutError, match="item exhausted"):
        llvm_toolchain._compile_link_probe(
            Path("sdk"), Path("clang++"), Path("lld"), (), probe_timeout=expired
        )


def test_backend_pin_reads_its_release_from_the_pinning_checkout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A landing runs main's driver against a candidate checkout: the pin and
    # the release it selects both come from that candidate, not this tree.
    source = Path(llvm_toolchain.__file__).resolve().parents[2]
    for relative in (
        "runtime/molt-backend/Cargo.toml",
        "runtime/molt-backend-native/Cargo.toml",
        "config/llvm_toolchain_releases.toml",
    ):
        target = tmp_path / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes((source / relative).read_bytes())
    read: list[Path] = []
    cached = llvm_toolchain._load_llvm_releases_cached

    def spy(path: str, revision: object) -> object:
        read.append(Path(path))
        return cached(path, revision)

    monkeypatch.setattr(llvm_toolchain, "_load_llvm_releases_cached", spy)
    pin = llvm_toolchain.required_llvm_backend_pin(tmp_path)

    assert pin is not None
    assert (
        pin.default_release == llvm_toolchain.load_llvm_releases(source).default_release
    )
    assert read[0] == (tmp_path / "config" / "llvm_toolchain_releases.toml").resolve()


@pytest.mark.parametrize(
    "mode", ["default", "portable", "unavailable", "explicit-static"]
)
def test_native_llvm_plan_selects_real_per_library_linkage(tmp_path, monkeypatch, mode):
    owner, verification, system, capability = native_link_selection_fixture(
        tmp_path, monkeypatch
    )
    if mode == "unavailable":
        (system / "libcompression.a").unlink()
    elif mode == "explicit-static":
        verification = replace(
            verification,
            link_closure=(
                "lib/libLLVMCore.a",
                f"system:{system / 'libcompression.a'}",
                "system:-lm",
            ),
        )
    selected = owner.select_native_llvm_link_plan(
        ROOT,
        verification,
        environ={"CXXSTDLIB": ""},
        shared_capability=capability if mode in {"portable", "unavailable"} else None,
    )
    compression, math = selected.libraries[1:]
    assert (compression.kind, compression.path, compression.policy_admitted) == (
        ("static", system / "libcompression.a", True)
        if mode == "portable"
        else ("dylib", system / "libcompression.so", False)
        if mode == "unavailable"
        else ("static", system / "libcompression.a", None)
        if mode == "explicit-static"
        else ("dylib", system / "libcompression.so", None)
    )
    assert math.kind == "dylib" and math.path == system / "libm.so"
    assert math.policy_admitted is (
        True if mode in {"portable", "unavailable"} else None
    )
    assert selected.libraries[0].kind == "static"
    assert selected.system_paths == (compression.path, math.path)
    payload = json.loads(selected.environment_value())
    assert payload["libraries"][1]["path"] == str(compression.path)
    assert payload["libraries"][1]["kind"] == compression.kind
    # Shared paths are observations, not an exact-file Rust dylib selector.
    assert payload["libraries"][2]["name"] == "m"
    if mode in {"portable", "unavailable"}:
        assert payload["policy"]["shared_libraries"] == ["libm.so.6"]
        assert capability[0]["shared_libraries"] == ("libm.so.6",)
    assert payload["host_abi"] == {
        "architecture": "aarch64",
        "header_bits": 64,
        "pointer_bits": 64,
        "byte_order": "little",
    }


@pytest.mark.parametrize(
    "mutation", ["non-tuple", "non-string", "duplicate", "identity", "membership"]
)
def test_native_llvm_plan_refuses_malformed_policy_before_driver_probe(
    tmp_path, monkeypatch, mutation
):
    owner, verification, _, capability = native_link_selection_fixture(
        tmp_path, monkeypatch
    )
    identity, allowed = capability
    if mutation == "non-tuple":
        identity["shared_libraries"] = "libm.so.6"
    elif mutation == "non-string":
        identity["shared_libraries"] = (object(),)
    elif mutation == "duplicate":
        identity["shared_libraries"] = ("libm.so.6", "libm.so.6")
    elif mutation == "identity":
        identity["policy_sha256"] = "unverified"
    else:
        allowed = frozenset({"libunrequested.so.1"})

    def unexpected_probe(*_args):
        pytest.fail("invalid policy must be refused before the driver query")

    monkeypatch.setattr(owner, "_driver_library_directories", unexpected_probe)
    with pytest.raises(ValueError, match="capability"):
        owner.select_native_llvm_link_plan(
            ROOT,
            verification,
            environ={"CXXSTDLIB": ""},
            shared_capability=(identity, allowed),
        )


@pytest.mark.parametrize(
    "mutation", ["driver", "missing", "duplicate", "selector", "search"]
)
def test_native_llvm_plan_refuses_unbound_dependency_inputs(
    tmp_path, monkeypatch, mutation
):
    owner, verification, system, _ = native_link_selection_fixture(
        tmp_path, monkeypatch
    )
    if mutation == "driver":
        (verification.prefix / "bin/clang++").write_bytes(b"replacement driver")
    elif mutation == "missing":
        (system / "libcompression.a").unlink()
        (system / "libcompression.so").unlink()
    elif mutation == "duplicate":
        verification = replace(
            verification, link_closure=(*verification.link_closure, "system:-lm")
        )
    elif mutation == "selector":
        verification = replace(
            verification,
            link_closure=(*verification.link_closure, "system:-Wl,--as-needed"),
        )
    else:

        def fail_search(*_args):
            raise subprocess.CalledProcessError(
                1, [str(verification.prefix / "bin/clang++")]
            )

        monkeypatch.setattr(owner, "_driver_library_directories", fail_search)
    with pytest.raises(ValueError):
        owner.select_native_llvm_link_plan(
            ROOT, verification, environ={"CXXSTDLIB": ""}
        )
    with pytest.raises(
        LlvmToolchainConfigError, match="native LLVM dependency selection"
    ):
        llvm_toolchain.project_llvm_toolchain_environment(
            ROOT, verification, environ={"CXXSTDLIB": ""}
        )


@pytest.mark.parametrize("mode", ["Release", "Debug", "unknown"])
def test_native_llvm_plan_preserves_windows_runtime_selection(monkeypatch, mode):
    from molt.llvm_link_plan import _abi_libraries

    monkeypatch.setattr(llvm_toolchain, "_run_llvm_config", lambda _config, *args: mode)
    verification = SimpleNamespace(
        version="22.1.8", llvm_config=Path("/SDK/llvm-config")
    )
    if mode == "unknown":
        with pytest.raises(ValueError, match="build mode"):
            _abi_libraries(verification, {}, "windows")
    else:
        assert _abi_libraries(verification, {}, "windows") == (
            ("msvcrtd",) if mode == "Debug" else ()
        )
        assert _abi_libraries(
            verification, {"LLVM_SYS_221_USE_DEBUG_MSVCRT": "1"}, "windows"
        ) == ("msvcrtd",)


def test_native_llvm_plan_projects_every_declared_rust_architecture():
    from molt.llvm_link_plan import _rust_target_arches

    rows = llvm_toolchain.load_llvm_architecture_contract(ROOT).architectures
    for row in rows:
        assert _rust_target_arches(row.rust_cfg)
    assert _rust_target_arches(
        'any(target_arch = "powerpc", target_arch = "powerpc64")'
    ) == ("powerpc", "powerpc64")
    with pytest.raises(ValueError, match="architecture contract"):
        _rust_target_arches('any(target_arch = "x86_64", target_os = "linux")')
