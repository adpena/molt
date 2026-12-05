"""Cargo auxiliary tools share captured executable and generated-output custody."""

from __future__ import annotations

import os
from pathlib import Path
import subprocess
import tomllib
from types import SimpleNamespace
import sys

import pytest

from molt.process_environment import NameRule, ProcessEnvironment
from tools.proof_queue_pkg import (
    command_admission,
    command_identity,
    cargo_output_environment,
    execution_environment,
    supervisor_custody,
    toolchain_capture,
)
from tests.executable_test_support import custody_spelling
from tests.process_guard_common import install_module_view
from tests.rustc_test_support import rustc_target_metadata_output


# An explicit selector (CLANG_PATH, LLVM_CONFIG_PATH, RUSTFMT, RUSTDOC) passes
# through proof custody, so the product binds and probes its custody spelling.
# A driver found through PATH or `llvm-config --bindir` keeps the spelling of
# the directory that selected it. Image rows always carry custody spelling.
def _tool(root: Path, name: str) -> Path:
    path = root / (name + (".exe" if os.name == "nt" else ""))
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(name.encode())
    path.chmod(0o755)
    return path


def _no_processes(monkeypatch):
    def fail(*_args, **_kwargs):
        pytest.fail("selection must not execute the compiler or probe again")

    monkeypatch.setattr(toolchain_capture, "_COMMANDS", SimpleNamespace(run=fail))


def _outputs(command: list[str]) -> cargo_output_environment.CargoOutputEnvironment:
    return cargo_output_environment.CargoOutputEnvironment.for_invocation(
        command_admission.parse_cargo_invocation(command)
    )


@pytest.mark.parametrize("rule", list(NameRule))
def test_proof_tool_binding_replaces_only_equivalent_environment_names(
    tmp_path, monkeypatch, rule
):
    cargo = tmp_path / "selected-cargo"
    monkeypatch.setattr(
        command_identity, "_cargo_executable_path", lambda *_a, **_k: cargo
    )
    monkeypatch.setattr(
        execution_environment,
        "_require_cargo_build_tool_environment_context",
        lambda *_a, **_k: {},
    )
    monkeypatch.setattr(
        toolchain_capture,
        "select_cargo_build_tool_environment",
        lambda **_k: ({"CC": "selected-cc"}, {}),
    )
    inherited = ProcessEnvironment(
        {
            "Cargo": "mixed-cargo",
            "Cc": "mixed-cc",
            "CC": "old-cc",
            "Rustup_Toolchain": "old",
        },
        rule=rule,
    )
    selected, contract = execution_environment._bind_cargo_build_tool_environment(
        command_admission.envelope_for_command(["cargo", "+nightly", "build"]),
        inherited,
        {"override_names": ["CC"]},
        cwd=tmp_path,
    )
    expected = {"CARGO": str(cargo), "CC": "selected-cc", "RUSTUP_TOOLCHAIN": "nightly"}
    if rule is NameRule.EXACT:
        expected.update(
            {"Cargo": "mixed-cargo", "Cc": "mixed-cc", "Rustup_Toolchain": "old"}
        )
    assert selected.rule is rule
    assert dict(selected) == expected
    assert contract["override_names"] == ["CC"]
    assert inherited["Cargo"] == "mixed-cargo"


@pytest.mark.parametrize("rule", list(NameRule))
def test_proof_config_tool_lookup_uses_environment_rule(tmp_path, monkeypatch, rule):
    config = tmp_path / "cargo.toml"
    config.write_text('build.rustc = "configured-rustc"', encoding="utf-8")
    monkeypatch.setattr(
        command_identity,
        "_tool_configuration_identities",
        lambda *_a, **_k: [{"path": str(config)}],
    )
    command = ["cargo", "build"]
    env = ProcessEnvironment(
        {"Rustc": "selected-rustc", "CARGO_HOME": str(tmp_path / "home")}, rule=rule
    )
    if rule is NameRule.EXACT:
        with pytest.raises(ValueError, match="defines build.rustc"):
            execution_environment._require_cargo_build_tool_environment_context(
                command_admission.envelope_for_command(command),
                outputs=_outputs(command),
                cwd=tmp_path,
                env=env,
            )
    else:
        effective = execution_environment._require_cargo_build_tool_environment_context(
            command_admission.envelope_for_command(command),
            outputs=_outputs(command),
            cwd=tmp_path,
            env=env,
        )
        assert effective["RUSTC"] == "selected-rustc"


@pytest.mark.parametrize("rule", list(NameRule))
def test_proof_secondary_output_lookup_uses_environment_rule(
    tmp_path, monkeypatch, rule
):
    monkeypatch.setattr(
        command_identity, "_tool_configuration_identities", lambda *_a, **_k: []
    )
    env = ProcessEnvironment(
        {"Cargo_Build_Target_Dir": "other", "CARGO_HOME": str(tmp_path / "home")},
        rule=rule,
    )
    outputs = cargo_output_environment.CargoOutputEnvironment(
        False, external_placement=True
    )
    envelope = command_admission.envelope_for_command(["cargo", "build"])
    if rule is NameRule.WINDOWS:
        with pytest.raises(ValueError, match="secondary build-dir/target-dir"):
            execution_environment._require_cargo_build_tool_environment_context(
                envelope, outputs=outputs, cwd=tmp_path, env=env
            )
    else:
        effective = execution_environment._require_cargo_build_tool_environment_context(
            envelope, outputs=outputs, cwd=tmp_path, env=env
        )
        assert effective["Cargo_Build_Target_Dir"] == "other"


@pytest.mark.parametrize("rule", list(NameRule))
def test_cargo_flag_capture_preserves_rules_and_serializes_cargo_names(
    tmp_path, monkeypatch, rule
):
    target = "x86_64-unknown-linux-gnu"
    rustc = _tool(tmp_path, "rustc")
    configuration = tmp_path / ".cargo"
    configuration.mkdir()
    (configuration / "config.toml").write_text(
        '[env]\nRUSTFLAGS="-C opt-level=2"\n', encoding="utf-8"
    )

    def probe(command, **_kwargs):
        stdout, stderr = rustc_target_metadata_output(tmp_path, target=target)
        return subprocess.CompletedProcess(command, 0, stdout, stderr)

    monkeypatch.setattr(toolchain_capture, "_run_rust_link_probe", probe)
    cache = {}
    other = NameRule.EXACT if rule is NameRule.WINDOWS else NameRule.WINDOWS
    captured = {}
    for selected_rule in (other, rule):
        context, _env = toolchain_capture._cargo_flag_context(
            command=("cargo", "rustc", "--target", target),
            cwd=tmp_path,
            env=ProcessEnvironment(
                {"rustflags": "-C opt-level=1", "CARGO_HOME": str(tmp_path / "home")},
                rule=selected_rule,
            ),
            target=target,
            host_unit=False,
            rustc=rustc,
            probes=[],
            capture_inputs=cache,
        )
        captured[selected_rule] = context
        assert isinstance(_env, ProcessEnvironment)
        assert _env.rule is selected_rule
        assert _env["rustflags"] == "-C opt-level=1"
        if selected_rule is NameRule.EXACT:
            assert _env["RUSTFLAGS"] == "-C opt-level=2"
        else:
            assert "RUSTFLAGS" not in _env.child_block()
    assert captured[NameRule.EXACT]["environment"] == {}
    assert captured[NameRule.EXACT]["selected_flags"] == ["-C", "opt-level=2"]
    assert captured[NameRule.WINDOWS]["environment"] == {"RUSTFLAGS": "-C opt-level=1"}
    assert captured[NameRule.WINDOWS]["selected_flags"] == ["-C", "opt-level=1"]


@pytest.mark.parametrize("rule", list(NameRule))
def test_cargo_output_binding_obeys_the_caller_name_rule(tmp_path, rule):
    outputs = _outputs(["cargo", "build"])
    target = tmp_path.resolve()
    env = ProcessEnvironment(
        {"Cargo_Target_Dir": "/old", "Path": "tools", "PATH": "other"}, rule=rule
    )
    caller = outputs.caller_environment(env)
    bound = outputs.bind(env, target=target)
    if rule is NameRule.WINDOWS:
        assert caller == {"Path": "other"}
        assert bound == {
            "Path": "other",
            "CARGO_TARGET_DIR": str(target),
            "CARGO_BUILD_BUILD_DIR": str(target),
            "MOLT_CARGO_BUILD_DIR_BASE": str(target),
        }
    else:
        assert caller == {"Cargo_Target_Dir": "/old", "Path": "tools", "PATH": "other"}
        assert bound == {
            **caller,
            "CARGO_TARGET_DIR": str(target),
            "CARGO_BUILD_BUILD_DIR": str(target),
            "MOLT_CARGO_BUILD_DIR_BASE": str(target),
        }
    outputs.validate(ProcessEnvironment(bound, rule=rule), target=target)
    assert env["Cargo_Target_Dir"] == "/old"


@pytest.mark.parametrize("rule", list(NameRule))
def test_cargo_output_validation_uses_consumer_spellings(tmp_path, rule):
    outputs = _outputs(["cargo", "build"])
    env = ProcessEnvironment(
        {
            "Cargo_Target_Dir": str(tmp_path),
            "CARGO_BUILD_BUILD_DIR": str(tmp_path),
            "MOLT_CARGO_BUILD_DIR_BASE": str(tmp_path),
        },
        rule=rule,
    )
    if rule is NameRule.WINDOWS:
        outputs.validate(env, target=tmp_path)
    else:
        with pytest.raises(ValueError, match="differs from its leased generation"):
            outputs.validate(env, target=tmp_path)
    with pytest.raises(ValueError, match="differs from its leased generation"):
        outputs.validate(
            env.updated({"CARGO_BUILD_BUILD_DIR": "/wrong"}), target=tmp_path
        )


def test_explicit_bindgen_driver_wins_without_discovery(tmp_path, monkeypatch):
    driver = _tool(tmp_path / "chosen tools", "clang")
    ambient = _tool(tmp_path / "ambient", "clang")
    _no_processes(monkeypatch)
    updates, receipt = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path,
        env={"CLANG_PATH": str(driver), "PATH": str(ambient.parent)},
    )
    assert updates == {"CLANG_PATH": custody_spelling(driver)}
    assert receipt["source"] == "CLANG_PATH"
    assert receipt["available"] is True
    assert receipt["probes"] == []
    assert receipt["bound_names"] == ["CLANG_PATH"]
    assert "environment" not in receipt


def test_relative_explicit_driver_has_no_shared_build_script_cwd(tmp_path, monkeypatch):
    driver = _tool(tmp_path / "chosen", "clang")
    _no_processes(monkeypatch)
    with pytest.raises(ValueError, match="requires an absolute executable path"):
        toolchain_capture.select_cargo_build_tool_environment(
            cwd=tmp_path, env={"CLANG_PATH": str(driver.relative_to(tmp_path))}
        )


def test_bindgen_missing_explicit_driver_does_not_fall_back(tmp_path, monkeypatch):
    ambient = _tool(tmp_path / "ambient", "clang")
    _no_processes(monkeypatch)
    with pytest.raises(ValueError, match="CLANG_PATH must name one executable"):
        toolchain_capture.select_cargo_build_tool_environment(
            cwd=tmp_path,
            env={"CLANG_PATH": str(tmp_path / "missing"), "PATH": str(ambient.parent)},
        )


def test_bindgen_selector_uses_exact_llvm_config_bindir(tmp_path, monkeypatch):
    config = _tool(tmp_path / "config", "llvm-config")
    driver = _tool(tmp_path / "llvm bin", "clang")
    ambient = _tool(tmp_path / "ambient", "clang")
    calls = []

    def run(command, **kwargs):
        calls.append(list(command))
        assert kwargs["cwd"] == tmp_path
        assert command == [custody_spelling(config), "--bindir"]
        return subprocess.CompletedProcess(command, 0, str(driver.parent) + "\n", "")

    monkeypatch.setattr(toolchain_capture, "_COMMANDS", SimpleNamespace(run=run))
    updates, receipt = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path,
        env={"LLVM_CONFIG_PATH": str(config), "PATH": str(ambient.parent)},
    )
    assert updates == {
        "CLANG_PATH": str(driver),
        "LLVM_CONFIG_PATH": custody_spelling(config),
    }
    assert receipt["source"] == "llvm-config --bindir"
    assert calls == [[custody_spelling(config), "--bindir"]]
    assert receipt["probes"][0]["stdout"] == str(driver.parent) + "\n"


@pytest.mark.parametrize("returncode,stdout", [(1, ""), (0, ""), (0, "one\ntwo\n")])
def test_bindgen_selector_fails_closed_on_invalid_discovery(
    tmp_path, monkeypatch, returncode, stdout
):
    config = _tool(tmp_path, "llvm-config")
    monkeypatch.setattr(
        toolchain_capture,
        "_COMMANDS",
        SimpleNamespace(
            run=lambda command, **_kwargs: subprocess.CompletedProcess(
                command, returncode, stdout, "diagnostic"
            )
        ),
    )
    with pytest.raises(toolchain_capture.RustLinkCaptureError) as raised:
        toolchain_capture.select_cargo_build_tool_environment(
            cwd=tmp_path, env={"LLVM_CONFIG_PATH": str(config)}
        )
    assert raised.value.diagnostic["unit"] == "cargo-bindgen"
    assert raised.value.diagnostic["probes"][0]["stderr"] == "diagnostic"


def test_bindgen_path_selects_one_driver_not_installation_inventory(
    tmp_path, monkeypatch
):
    versioned = _tool(tmp_path / "first", "clang-21")
    driver = _tool(tmp_path / "first", "clang")
    other = _tool(tmp_path / "second", "clang")
    _tool(tmp_path / "first", "unrelated-helper")
    _no_processes(monkeypatch)
    updates, receipt = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path,
        env={"PATH": os.pathsep.join((str(driver.parent), str(other.parent)))},
    )
    assert updates == {"CLANG_PATH": str(driver)}
    assert receipt["source"] == "PATH"
    driver.unlink()
    updates, _ = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path,
        env={"PATH": os.pathsep.join((str(versioned.parent), str(other.parent)))},
    )
    assert updates == {"CLANG_PATH": str(versioned)}


def test_bindgen_capability_is_optional_when_unavailable(tmp_path, monkeypatch):
    _no_processes(monkeypatch)
    updates, receipt = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path, env={}
    )
    assert updates == {}
    assert receipt["available"] is False


def test_ordinary_driver_does_not_enumerate_its_directory(tmp_path, monkeypatch):
    driver = _tool(tmp_path, "clang")
    _no_processes(monkeypatch)

    def forbidden(*_args, **_kwargs):
        pytest.fail(
            "an existing ordinary entrypoint does not require directory listing"
        )

    monkeypatch.setattr(Path, "glob", forbidden)
    updates, receipt = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path, env={"PATH": str(tmp_path)}
    )
    assert updates["CLANG_PATH"] == str(driver)
    assert receipt["search_diagnostics"] == []


def test_inaccessible_implicit_directory_records_signal_and_reaches_later_driver(
    tmp_path, monkeypatch
):
    blocked = tmp_path / "blocked"
    blocked.mkdir()
    driver = _tool(tmp_path / "usable", "clang")
    _no_processes(monkeypatch)
    original = Path.glob

    def glob(path, pattern):
        if path == blocked:
            raise PermissionError(13, "fixture denied directory enumeration", str(path))
        return original(path, pattern)

    monkeypatch.setattr(Path, "glob", glob)
    updates, receipt = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path, env={"PATH": os.pathsep.join((str(blocked), str(driver.parent)))}
    )
    assert updates["CLANG_PATH"] == str(driver)
    assert len(receipt["search_diagnostics"]) == 1
    assert receipt["search_diagnostics"][0]["directory"] == str(blocked)
    assert receipt["search_diagnostics"][0]["exception_type"] == "PermissionError"


def test_failed_implicit_selector_is_retained_without_requiring_unused_capability(
    tmp_path, monkeypatch
):
    config = _tool(tmp_path, "llvm-config")
    monkeypatch.setattr(
        toolchain_capture,
        "_COMMANDS",
        SimpleNamespace(
            run=lambda command, **_kwargs: subprocess.CompletedProcess(
                command, 1, "", "no SDK"
            )
        ),
    )
    updates, receipt = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path, env={"PATH": str(tmp_path)}
    )
    assert set(updates) == {"LLVM_CONFIG_PATH"}
    assert Path(updates["LLVM_CONFIG_PATH"]) == config
    assert receipt["available"] is False
    assert receipt["probes"][0]["stderr"] == "no SDK"


def test_usable_driver_does_not_probe_unused_macos_selector(tmp_path, monkeypatch):
    driver = _tool(tmp_path, "clang")
    _tool(tmp_path, "xcrun")
    install_module_view(monkeypatch, "sys", sys, toolchain_capture, platform="darwin")
    _no_processes(monkeypatch)
    updates, _ = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path, env={"PATH": str(tmp_path)}
    )
    assert updates == {"CLANG_PATH": str(driver)}


def test_bindgen_inputs_survive_filter_and_selected_driver_reaches_supervisor(
    tmp_path, monkeypatch
):
    driver = _tool(tmp_path / "llvm", "clang")
    unrelated = _tool(tmp_path / "llvm", "other")
    prefixed = _tool(tmp_path / "llvm", "wasm32-wasip1-clang")
    cargo = _tool(tmp_path, "cargo")
    _no_processes(monkeypatch)
    inherited = {
        "PATH": str(driver.parent),
        "CARGO": str(cargo),
        "LIBCLANG_PATH": str(driver.parent),
        "LIBCLANG_STATIC_PATH": str(driver.parent),
        "BINDGEN_EXTRA_CLANG_ARGS": "-DPROJECT=1",
        "BINDGEN_EXTRA_CLANG_ARGS_wasm32_wasip1": "--target=wasm32-wasip1 --sysroot=/sdk",
    }
    env, contract = execution_environment._deterministic_execution_environment(
        inherited, override_names=[]
    )
    assert env == ProcessEnvironment(inherited, rule=NameRule.host())
    envelope = command_admission.envelope_for_command(["cargo", "build"])
    env, contract = execution_environment._bind_cargo_build_tool_environment(
        envelope, env, contract, cwd=tmp_path
    )
    assert env["CLANG_PATH"] == str(driver)
    assert (
        env["BINDGEN_EXTRA_CLANG_ARGS_wasm32_wasip1"]
        == inherited["BINDGEN_EXTRA_CLANG_ARGS_wasm32_wasip1"]
    )
    assert contract["passed_names"] == sorted(env, key=str.casefold)
    identities = execution_environment._execution_environment_executable_identities(
        env, cwd=tmp_path
    )
    assert set(identities) == {"CLANG_PATH", "CARGO"}
    _, fixed = supervisor_custody._supervisor_fixed_images({}, identities, [str(cargo)])
    selected = [row for row in fixed if row["role"] == "env:CLANG_PATH"]
    assert len(selected) == 1
    assert selected[0]["path"] == custody_spelling(driver)
    assert selected[0]["sha256"] == command_identity._hash_file(driver)
    assert custody_spelling(unrelated) not in {row["path"] for row in fixed}
    assert custody_spelling(prefixed) not in {row["path"] for row in fixed}
    driver.write_bytes(b"changed driver")
    after = execution_environment._execution_environment_executable_identities(
        env, cwd=tmp_path
    )
    assert identities != after


def test_native_dependency_config_is_bound_before_tool_identity_and_cache_selection(
    tmp_path, monkeypatch
):
    source = Path(__file__).resolve().parents[2]
    raw = (source / ".cargo/config.toml").read_bytes()
    assert tomllib.loads(raw.decode("utf-8"))["env"]["AWS_LC_SYS_USE_SYSTEM"] == "0"
    (tmp_path / ".cargo").mkdir()
    (tmp_path / ".cargo/config.toml").write_bytes(raw)
    cargo = _tool(tmp_path, "cargo")
    inherited = {
        "CARGO": str(cargo),
        "PATH": str(tmp_path),
        "CARGO_HOME": str(tmp_path / "cargo-home"),
        "AWS_LC_SYS_SMALL": "1",
        "AWS_LC_SYS_USE_SYSTEM_aarch64_unknown_linux_gnu": "1",
        "AWS_LC_SYS_CMAKE_BUILDER": "1",
        "AWS_LC_SYS_CMAKE_BUILDER_x86_64_unknown_linux_gnu": "",
        "HOST_CFLAGS_aarch64_unknown_linux_gnu": "-include /inactive.h",
        "TARGET_CFLAGS_aarch64_unknown_linux_gnu": "",
    }
    before = dict(inherited)
    env, contract = execution_environment._deterministic_execution_environment(
        inherited, override_names=["AWS_LC_SYS_SMALL"]
    )
    assert env == ProcessEnvironment(inherited, rule=NameRule.host())

    def select(**kwargs):
        assert kwargs["env"]["AWS_LC_SYS_USE_SYSTEM"] == "0"
        assert kwargs["env"]["AWS_LC_SYS_SMALL"] == "1"
        return {}, {"bound_names": []}

    monkeypatch.setattr(
        toolchain_capture, "select_cargo_build_tool_environment", select
    )
    env, contract = execution_environment._bind_cargo_build_tool_environment(
        command_admission.envelope_for_command(
            ["cargo", "build", "--target", "x86_64-unknown-linux-gnu"]
        ),
        env,
        contract,
        cwd=tmp_path,
    )
    assert inherited == before
    assert env["AWS_LC_SYS_USE_SYSTEM"] == "0"
    assert env["AWS_LC_SYS_USE_SYSTEM_aarch64_unknown_linux_gnu"] == "1"
    assert env["AWS_LC_SYS_CMAKE_BUILDER_x86_64_unknown_linux_gnu"] == ""
    assert env["HOST_CFLAGS_aarch64_unknown_linux_gnu"] == "-include /inactive.h"
    assert env["TARGET_CFLAGS_aarch64_unknown_linux_gnu"] == ""
    assert "AWS_LC_SYS_USE_SYSTEM" in contract["passed_names"]
    assert contract["override_names"] == ["AWS_LC_SYS_SMALL"]
    assert set(command_identity.compile_environment_selection(env)) >= {
        "AWS_LC_SYS_USE_SYSTEM",
        "AWS_LC_SYS_SMALL",
        "AWS_LC_SYS_USE_SYSTEM_aarch64_unknown_linux_gnu",
        "AWS_LC_SYS_CMAKE_BUILDER",
        "AWS_LC_SYS_CMAKE_BUILDER_x86_64_unknown_linux_gnu",
        "HOST_CFLAGS_aarch64_unknown_linux_gnu",
        "TARGET_CFLAGS_aarch64_unknown_linux_gnu",
    }


def test_native_dependency_queue_rejection_preserves_caller_and_precedes_tool_capture(
    tmp_path, monkeypatch
):
    cargo = _tool(tmp_path, "cargo")
    (tmp_path / ".cargo").mkdir()
    (tmp_path / ".cargo/config.toml").write_text(
        '[env]\nAWS_LC_SYS_USE_SYSTEM="0"\n', encoding="utf-8"
    )
    inherited = {
        "CARGO": str(cargo),
        "PATH": str(tmp_path),
        "AWS_LC_SYS_USE_SYSTEM_aarch64_unknown_linux_gnu": "1",
        "AWS_LC_SYS_INCLUDES_aarch64_unknown_linux_gnu": "/unowned/include",
    }
    contract = {"passed_names": sorted(inherited), "override_names": []}
    before = dict(inherited)
    before_contract = dict(contract)

    def forbidden(**_kwargs):
        pytest.fail("unsupported provider must fail before build-tool capture")

    monkeypatch.setattr(
        toolchain_capture, "select_cargo_build_tool_environment", forbidden
    )
    with pytest.raises(ValueError, match="AWS-LC") as raised:
        execution_environment._bind_cargo_build_tool_environment(
            command_admission.envelope_for_command(
                ["cargo", "build", "--target", "aarch64-unknown-linux-gnu"]
            ),
            inherited,
            contract,
            cwd=tmp_path,
        )
    assert "AWS_LC_SYS_USE_SYSTEM_aarch64_unknown_linux_gnu" in str(raised.value)
    assert "AWS_LC_SYS_INCLUDES_aarch64_unknown_linux_gnu" in str(raised.value)
    assert inherited == before
    assert contract == before_contract
    assert not (tmp_path / "cargo-home").exists()


@pytest.mark.skipif(
    os.name != "nt", reason="Windows environment names are case-insensitive"
)
@pytest.mark.parametrize("hook,tool", [("CLANG_PATH", "clang"), ("RUSTDOC", "rustdoc")])
def test_bindgen_binding_normalizes_environment_case_without_duplicate_keys(
    tmp_path, monkeypatch, hook, tool
):
    driver = _tool(tmp_path, tool)
    cargo = _tool(tmp_path, "cargo")
    _no_processes(monkeypatch)
    env, contract = execution_environment._deterministic_execution_environment(
        {hook.lower(): str(driver), "cargo": str(cargo)}, override_names=[hook.lower()]
    )
    env, contract = execution_environment._bind_cargo_build_tool_environment(
        command_admission.envelope_for_command(["cargo", "build"]),
        env,
        contract,
        cwd=tmp_path,
    )
    assert env == ProcessEnvironment(
        {hook: custody_spelling(driver), "CARGO": str(cargo)}, rule=NameRule.WINDOWS
    )
    assert contract["override_names"] == [hook]


@pytest.mark.parametrize(
    "command", [["cargo", "--help"], ["cargo", "test", "--help"], ["git", "status"]]
)
def test_non_build_command_does_not_select_bindgen(command, tmp_path, monkeypatch):
    def fail(**_kwargs):
        pytest.fail("leaf/non-Cargo command does not select a build capability")

    monkeypatch.setattr(toolchain_capture, "select_cargo_build_tool_environment", fail)
    env, contract = execution_environment._bind_cargo_build_tool_environment(
        command_admission.envelope_for_command(command),
        {},
        {"passed_names": [], "override_names": []},
        cwd=tmp_path,
    )
    assert env == ProcessEnvironment({}, rule=NameRule.host())
    assert "build_tool_selection" not in contract


@pytest.mark.parametrize(
    "key",
    [
        "CLANG_PATH",
        "LLVM_CONFIG_PATH",
        "CARGO",
        "RUSTC",
        "CARGO_BUILD_RUSTC",
        "RUSTFMT",
        "RUSTDOC",
        "CARGO_BUILD_RUSTDOC",
        "PATH",
        "CARGO_TARGET_DIR",
        "TMPDIR",
        "TMP",
        "TEMP",
    ],
)
@pytest.mark.parametrize("inline", [False, True])
def test_config_owned_bindgen_driver_requires_actual_cargo_context(
    tmp_path, monkeypatch, key, inline
):
    config = tmp_path / "selected-cargo.toml"
    value = f'env.{key} = {{ value = "selected-driver", force = true }}'
    config.write_text(value, encoding="utf-8")
    monkeypatch.setattr(
        command_identity,
        "_tool_configuration_identities",
        lambda *_args, **_kwargs: [] if inline else [{"path": str(config)}],
    )
    command = ["cargo", "--config", value if inline else str(config), "build"]
    with pytest.raises(ValueError, match=f"defines env.{key}") as raised:
        execution_environment._require_cargo_build_tool_environment_context(
            command_admission.envelope_for_command(command),
            outputs=_outputs(command),
            cwd=tmp_path,
            env={key: "existing-driver"},
        )
    assert "Cargo-owned build-script environment" in str(raised.value)
    assert ("Cargo --config entry 1" if inline else str(config)) in str(raised.value)
    assert "selected-driver" not in str(raised.value)


def test_config_default_driver_is_not_silently_replaced(tmp_path, monkeypatch):
    config = tmp_path / "selected-cargo.toml"
    config.write_text('env.CLANG_PATH = "configured-driver"', encoding="utf-8")
    monkeypatch.setattr(
        command_identity,
        "_tool_configuration_identities",
        lambda *_args, **_kwargs: [{"path": str(config)}],
    )
    with pytest.raises(ValueError, match="defines env.CLANG_PATH"):
        execution_environment._require_cargo_build_tool_environment_context(
            command_admission.envelope_for_command(["cargo", "build"]),
            outputs=_outputs(["cargo", "build"]),
            cwd=tmp_path,
            env={},
        )
    # A non-forced default does not supersede an already explicit environment.
    execution_environment._require_cargo_build_tool_environment_context(
        command_admission.envelope_for_command(["cargo", "build"]),
        outputs=_outputs(["cargo", "build"]),
        cwd=tmp_path,
        env={"CLANG_PATH": "explicit-driver"},
    )


@pytest.mark.parametrize("inline", [False, True])
@pytest.mark.parametrize("inherited", [False, True])
def test_config_output_default_requires_known_effective_environment(
    tmp_path, monkeypatch, inline, inherited
):
    config = tmp_path / "cargo.toml"
    definition = 'env.CARGO_TARGET_DIR = "outside"'
    config.write_text(definition, encoding="utf-8")
    monkeypatch.setattr(
        command_identity,
        "_tool_configuration_identities",
        lambda *_args, **_kwargs: [] if inline else [{"path": str(config)}],
    )
    command = ["cargo", "--config", definition if inline else str(config), "test"]
    env = {"CARGO_TARGET_DIR": str(tmp_path / "selected")} if inherited else {}
    if inherited:
        execution_environment._require_cargo_build_tool_environment_context(
            command_admission.envelope_for_command(command),
            outputs=_outputs(command),
            cwd=tmp_path,
            env=env,
        )
    else:
        with pytest.raises(ValueError, match="defines env.CARGO_TARGET_DIR"):
            execution_environment._require_cargo_build_tool_environment_context(
                command_admission.envelope_for_command(command),
                outputs=_outputs(command),
                cwd=tmp_path,
                env=env,
            )


def test_unrelated_cargo_environment_does_not_require_driver_context(
    tmp_path, monkeypatch
):
    config = tmp_path / "selected-cargo.toml"
    config.write_text('env.PROJECT_MODE = "fixture"', encoding="utf-8")
    monkeypatch.setattr(
        command_identity,
        "_tool_configuration_identities",
        lambda *_args, **_kwargs: [{"path": str(config)}],
    )
    execution_environment._require_cargo_build_tool_environment_context(
        command_admission.envelope_for_command(["cargo", "build"]),
        outputs=_outputs(["cargo", "build"]),
        cwd=tmp_path,
        env={},
    )


def test_ignored_config_toml_is_not_mistaken_for_selected_cargo_context(
    tmp_path, monkeypatch
):
    home = tmp_path / "cargo-home"
    home.mkdir()
    config = home / "config"
    config.write_text('env.PROJECT_MODE = "fixture"', encoding="utf-8")
    ignored = home / "config.toml"
    ignored.write_text('env.CLANG_PATH = "ignored-driver"', encoding="utf-8")
    execution_environment._require_cargo_build_tool_environment_context(
        command_admission.envelope_for_command(["cargo", "build"]),
        outputs=_outputs(["cargo", "build"]),
        cwd=tmp_path,
        env={"CARGO_HOME": str(home)},
    )
    with pytest.raises(ValueError, match="defines env.CLANG_PATH"):
        execution_environment._require_cargo_build_tool_environment_context(
            command_admission.envelope_for_command(
                ["cargo", "--config", str(ignored), "build"]
            ),
            outputs=_outputs(["cargo", "--config", str(ignored), "build"]),
            cwd=tmp_path,
            env={"CARGO_HOME": str(home)},
        )


def test_explicit_clang_still_binds_independent_library_discovery(
    tmp_path, monkeypatch
):
    driver = _tool(tmp_path / "driver", "clang")
    config = _tool(tmp_path / "library", "llvm-config")
    _no_processes(monkeypatch)
    updates, _ = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path, env={"CLANG_PATH": str(driver), "PATH": str(config.parent)}
    )
    assert set(updates) == {"CLANG_PATH", "LLVM_CONFIG_PATH"}
    assert Path(updates["CLANG_PATH"]) == driver
    assert Path(updates["LLVM_CONFIG_PATH"]) == config


def test_relative_llvm_config_cannot_borrow_invocation_cwd(tmp_path, monkeypatch):
    config = _tool(tmp_path / "library", "llvm-config")
    _no_processes(monkeypatch)
    with pytest.raises(ValueError, match="requires an absolute executable path"):
        toolchain_capture.select_cargo_build_tool_environment(
            cwd=tmp_path, env={"LLVM_CONFIG_PATH": str(config.relative_to(tmp_path))}
        )


@pytest.mark.parametrize(
    "key",
    [
        "CLANG_PATH",
        "LLVM_CONFIG_PATH",
        "RUSTFMT",
        "RUSTDOC",
        "CARGO_BUILD_RUSTDOC",
        "CC",
        "AR",
    ],
)
def test_environment_image_projection_keeps_selection_and_resolved_paths(tmp_path, key):
    resolved = _tool(tmp_path / "resolved", "compiler")
    selected = tmp_path / "selected" / "compiler"
    selected.parent.mkdir()
    try:
        selected.symlink_to(resolved)
    except OSError as exc:
        if os.name == "nt" and exc.winerror == 1314:
            pytest.skip("Windows host lacks symbolic-link creation privilege")
        raise
    root = _tool(tmp_path, "cargo")
    # Real producer capture, including the independently observable alias target.
    identities = execution_environment._execution_environment_executable_identities(
        {key: str(selected)}, cwd=tmp_path
    )
    _, images = supervisor_custody._supervisor_fixed_images({}, identities, [str(root)])
    assert {row["path"] for row in images if row["role"] == f"env:{key}"} == {
        custody_spelling(selected),
        custody_spelling(resolved),
    }


def test_default_cargo_home_is_guarded(tmp_path):
    profile = tmp_path / "profile"
    config = profile / ".cargo" / "config.toml"
    config.parent.mkdir(parents=True)
    config.write_text(
        'env.CLANG_PATH = { value = "configured-driver", force = true }',
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="defines env.CLANG_PATH"):
        execution_environment._require_cargo_build_tool_environment_context(
            command_admission.envelope_for_command(["cargo", "build"]),
            outputs=_outputs(["cargo", "build"]),
            cwd=tmp_path,
            env={"USERPROFILE" if os.name == "nt" else "HOME": str(profile)},
        )


def test_bindgen_formatter_is_an_optional_shared_executable_input(
    tmp_path, monkeypatch
):
    formatter = _tool(tmp_path, "rustfmt")
    _no_processes(monkeypatch)
    env, receipt = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path, env={"RUSTFMT": str(formatter)}
    )
    assert env == {"RUSTFMT": custody_spelling(formatter)}
    assert receipt["formatter_available"] is True
    identities = execution_environment._execution_environment_executable_identities(
        env, cwd=tmp_path
    )
    assert set(identities) == {"RUSTFMT"}
    assert identities["RUSTFMT"]["executable"]["sha256"] == command_identity._hash_file(
        formatter
    )
    formatter.write_bytes(b"mutated formatter")
    assert (
        execution_environment._execution_environment_executable_identities(
            env, cwd=tmp_path
        )
        != identities
    )


def test_bindgen_rustup_formatter_is_bound_to_actual_selected_binary(
    tmp_path, monkeypatch
):
    from molt import process_guard

    formatter = _tool(tmp_path / "proxy", "rustfmt")
    rustup = _tool(formatter.parent, "rustup")
    formatter.write_bytes(rustup.read_bytes())
    content = _tool(tmp_path / "selected", "rustfmt")
    calls = []

    def run(command, **kwargs):
        calls.append(command)
        assert kwargs["cwd"] == tmp_path
        return subprocess.CompletedProcess(command, 0, str(content) + "\n", "")

    monkeypatch.setattr(process_guard, "run_completed_command", run)
    updates, _ = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path, env={"RUSTFMT": str(formatter)}
    )
    assert updates["RUSTFMT"] == str(content)
    assert calls == [[custody_spelling(rustup), "which", "rustfmt"]]


def test_relative_bindgen_formatter_does_not_adopt_invocation_cwd(
    tmp_path, monkeypatch
):
    formatter = _tool(tmp_path, "rustfmt")
    _no_processes(monkeypatch)
    with pytest.raises(ValueError, match="requires an absolute executable path"):
        toolchain_capture.select_cargo_build_tool_environment(
            cwd=tmp_path, env={"RUSTFMT": formatter.name}
        )


@pytest.mark.parametrize("explicit", [False, True])
def test_missing_rustup_formatter_component_preserves_optional_vs_explicit_policy(
    tmp_path, monkeypatch, explicit
):
    from molt import process_guard, rust_toolchain

    formatter = _tool(tmp_path / "proxy", "rustfmt")
    rustup = _tool(formatter.parent, "rustup")
    formatter.write_bytes(rustup.read_bytes())
    env = {"RUSTFMT": str(formatter)} if explicit else {"PATH": str(formatter.parent)}

    def unavailable(command, **kwargs):
        assert kwargs["cwd"] == tmp_path
        assert kwargs["env"] == ProcessEnvironment(env, rule=NameRule.host())
        return subprocess.CompletedProcess(command, 1, "", "component not installed\n")

    monkeypatch.setattr(process_guard, "run_completed_command", unavailable)
    if explicit:
        with pytest.raises(rust_toolchain.RustupProxyUnavailable) as raised:
            toolchain_capture.select_cargo_build_tool_environment(cwd=tmp_path, env=env)
        diagnostic = raised.value.diagnostic
    else:
        updates, receipt = toolchain_capture.select_cargo_build_tool_environment(
            cwd=tmp_path, env=env
        )
        assert updates == {}
        assert receipt["formatter_available"] is False
        (diagnostic,) = receipt["probes"]
    selector = custody_spelling(rustup) if explicit else str(rustup)
    assert diagnostic["argv"] == [selector, "which", "rustfmt"]
    assert diagnostic["returncode"] == 1
    assert diagnostic["stderr"] == "component not installed\n"


@pytest.mark.parametrize("lexical_rustup", [False, True])
def test_rustup_formatter_alias_resolves_through_content_directory(
    tmp_path, monkeypatch, lexical_rustup
):
    from molt import process_guard

    rustup = _tool(tmp_path / "real", "rustup")
    alias = tmp_path / "alias" / ("rustfmt.exe" if os.name == "nt" else "rustfmt")
    alias.parent.mkdir()
    try:
        alias.symlink_to(rustup)
    except OSError as exc:
        if os.name == "nt" and exc.winerror == 1314:
            pytest.skip("Windows symlink creation privilege unavailable")
        raise
    if lexical_rustup:
        _tool(alias.parent, "rustup").write_bytes(b"unrelated custom binary")
    actual = _tool(tmp_path / "selected", "rustfmt")
    calls = []

    def run(command, **kwargs):
        calls.append(command)
        return subprocess.CompletedProcess(command, 0, str(actual) + "\n", "")

    monkeypatch.setattr(process_guard, "run_completed_command", run)
    updates, _ = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path, env={"RUSTFMT": str(alias)}
    )
    assert Path(updates["RUSTFMT"]) == actual
    assert calls == [[str(rustup), "which", "rustfmt"]]


@pytest.mark.parametrize("stdout", ["", "relative-rustfmt", "one\ntwo\n"])
def test_optional_formatter_does_not_hide_malformed_successful_selector(
    tmp_path, monkeypatch, stdout
):
    from molt import process_guard

    rustup = _tool(tmp_path, "rustup")
    _tool(tmp_path, "rustfmt").write_bytes(rustup.read_bytes())
    monkeypatch.setattr(
        process_guard,
        "run_completed_command",
        lambda command, **kwargs: subprocess.CompletedProcess(command, 0, stdout, ""),
    )
    with pytest.raises(ValueError, match="one absolute path"):
        toolchain_capture.select_cargo_build_tool_environment(
            cwd=tmp_path, env={"PATH": str(tmp_path)}
        )


def test_cargo_selector_owns_environment_before_all_build_tool_capture(
    tmp_path, monkeypatch
):
    calls = []

    def capture(*, cwd, env, rustdoc_required):
        calls.append(dict(env))
        assert rustdoc_required is True
        return {}, {"bound_names": []}

    monkeypatch.setattr(
        toolchain_capture, "select_cargo_build_tool_environment", capture
    )
    env, contract = execution_environment._deterministic_execution_environment(
        {"RUSTUP_TOOLCHAIN": "older-context", "CARGO": str(_tool(tmp_path, "cargo"))},
        override_names=[],
    )
    env, contract = execution_environment._bind_cargo_build_tool_environment(
        command_admission.envelope_for_command(["cargo", "+selected-context", "test"]),
        env,
        contract,
        cwd=tmp_path,
    )
    assert calls[0]["RUSTUP_TOOLCHAIN"] == "selected-context"
    assert env["RUSTUP_TOOLCHAIN"] == "selected-context"
    assert "RUSTUP_TOOLCHAIN" in contract["passed_names"]


@pytest.mark.parametrize("hook", ["RUSTDOC", "CARGO_BUILD_RUSTDOC"])
def test_cargo_documentation_tool_reaches_exact_image_custody(
    tmp_path, monkeypatch, hook
):
    documenter = _tool(tmp_path / "selected toolchain", "rustdoc")
    unrelated = _tool(documenter.parent, "unrelated-helper")
    cargo = _tool(tmp_path, "cargo")
    _no_processes(monkeypatch)
    env, contract = execution_environment._deterministic_execution_environment(
        {hook: str(documenter), "CARGO": str(cargo)}, override_names=[hook]
    )
    env, contract = execution_environment._bind_cargo_build_tool_environment(
        command_admission.envelope_for_command(["cargo", "test"]),
        env,
        contract,
        cwd=tmp_path,
    )
    assert env["RUSTDOC"] == custody_spelling(documenter)
    assert contract["build_tool_selection"]["rustdoc_required"] is True
    assert contract["build_tool_selection"]["rustdoc_available"] is True
    assert set(contract["passed_names"]) == set(env)
    identities = execution_environment._execution_environment_executable_identities(
        env, cwd=tmp_path
    )
    assert identities["RUSTDOC"]["executable"]["sha256"] == command_identity._hash_file(
        documenter
    )
    _, images = supervisor_custody._supervisor_fixed_images(
        {}, identities, [str(cargo)]
    )
    admitted = [row for row in images if row["role"] == "env:RUSTDOC"]
    assert len(admitted) == 1 and admitted[0]["path"] == custody_spelling(documenter)
    assert custody_spelling(unrelated) not in {row["path"] for row in images}
    documenter.write_bytes(b"changed documenter")
    assert (
        identities
        != execution_environment._execution_environment_executable_identities(
            env, cwd=tmp_path
        )
    )


def test_documenter_direct_hook_collapses_shadowed_cargo_hook(tmp_path, monkeypatch):
    selected = _tool(tmp_path / "selected", "rustdoc")
    shadowed = _tool(tmp_path / "shadowed", "rustdoc")
    _no_processes(monkeypatch)
    updates, _ = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path,
        env={"RUSTDOC": str(selected), "CARGO_BUILD_RUSTDOC": str(shadowed)},
        rustdoc_required=True,
    )
    assert updates == {
        "RUSTDOC": custody_spelling(selected),
        "CARGO_BUILD_RUSTDOC": custody_spelling(selected),
    }
    identities = execution_environment._execution_environment_executable_identities(
        updates, cwd=tmp_path
    )
    assert {row["executable"]["path"] for row in identities.values()} == {
        custody_spelling(selected)
    }


@pytest.mark.parametrize("explicit", [False, True])
def test_documenter_proxy_binds_selected_component_in_cargo_context(
    tmp_path, monkeypatch, explicit
):
    from molt import process_guard

    proxy = _tool(tmp_path / "proxy", "rustdoc")
    rustup = _tool(proxy.parent, "rustup")
    proxy.write_bytes(rustup.read_bytes())
    actual = _tool(tmp_path / "selected", "rustdoc")
    calls = []

    def run(command, **kwargs):
        calls.append(command)
        assert kwargs["env"]["RUSTUP_TOOLCHAIN"] == "selected-toolchain"
        return subprocess.CompletedProcess(command, 0, str(actual) + "\n", "")

    monkeypatch.setattr(process_guard, "run_completed_command", run)
    inherited = {
        "RUSTUP_TOOLCHAIN": "older-context",
        "PATH": str(proxy.parent),
        "CARGO": str(_tool(tmp_path, "cargo")),
    }
    if explicit:
        inherited["RUSTDOC"] = str(proxy)
    env, contract = execution_environment._deterministic_execution_environment(
        inherited, override_names=[]
    )
    env, _ = execution_environment._bind_cargo_build_tool_environment(
        command_admission.envelope_for_command(
            ["cargo", "+selected-toolchain", "test"]
        ),
        env,
        contract,
        cwd=tmp_path,
    )
    assert env["RUSTDOC"] == str(actual)
    selector = custody_spelling(rustup) if explicit else str(rustup)
    assert calls == [[selector, "which", "rustdoc"]]


def test_required_documenter_missing_never_degrades_to_late_custody_failure(
    tmp_path, monkeypatch
):
    _no_processes(monkeypatch)
    with pytest.raises(ValueError, match="requires an available rustdoc"):
        toolchain_capture.select_cargo_build_tool_environment(
            cwd=tmp_path, env={}, rustdoc_required=True
        )
    updates, receipt = toolchain_capture.select_cargo_build_tool_environment(
        cwd=tmp_path, env={}
    )
    assert updates == {} and receipt["rustdoc_available"] is False


@pytest.mark.parametrize("hook", ["RUSTDOC", "CARGO_BUILD_RUSTDOC"])
def test_documenter_explicit_path_must_be_absolute_and_available(
    tmp_path, monkeypatch, hook
):
    ambient = _tool(tmp_path, "rustdoc")
    _no_processes(monkeypatch)
    for value in [ambient.name, str(tmp_path / "missing-documenter")]:
        with pytest.raises(ValueError, match=hook):
            toolchain_capture.select_cargo_build_tool_environment(
                cwd=tmp_path, env={hook: value, "PATH": str(tmp_path)}
            )


@pytest.mark.parametrize("inline", [False, True])
@pytest.mark.parametrize("role", ["rustc", "rustdoc"])
def test_cargo_owned_compiler_config_requires_explicit_selection(
    tmp_path, monkeypatch, inline, role
):
    definition = f'build.{role} = "configured-tool"'
    config = tmp_path / "cargo.toml"
    config.write_text(definition, encoding="utf-8")
    monkeypatch.setattr(
        command_identity,
        "_tool_configuration_identities",
        lambda *_args, **_kwargs: [] if inline else [{"path": str(config)}],
    )
    command = ["cargo", "--config", definition if inline else str(config), "test"]
    for env in ({}, {f"CARGO_BUILD_{role.upper()}": "potentially-shadowed-tool"}):
        with pytest.raises(ValueError, match=f"defines build.{role}"):
            execution_environment._require_cargo_build_tool_environment_context(
                command_admission.envelope_for_command(command),
                outputs=_outputs(command),
                cwd=tmp_path,
                env=env,
            )
    execution_environment._require_cargo_build_tool_environment_context(
        command_admission.envelope_for_command(command),
        outputs=_outputs(command),
        cwd=tmp_path,
        env={role.upper(): "explicit-tool"},
    )


@pytest.mark.parametrize("required", [False, True])
def test_documentation_temporary_executables_stay_in_existing_cargo_root(
    tmp_path, required
):
    target = tmp_path / "leased-generation"
    target.mkdir()
    original = {
        "CARGO_TARGET_DIR": str(target),
        "TEMP": str(tmp_path / "guard-scratch"),
    }
    contract = {
        "passed_names": sorted(original),
        "override_names": [],
        "build_tool_selection": {"rustdoc_required": required},
    }
    command = ["cargo", "test" if required else "build"]
    outputs = _outputs(command)
    env, bound = execution_environment._cargo_output_environment_contract(
        outputs.bind(original, target=target), contract, outputs=outputs, target=target
    )
    roots = supervisor_custody._supervisor_derived_roots(
        descendants="declared-toolchains", env=env
    )
    assert roots == [{"role": "build-output", "path": str(target)}]
    # docs/agent/PROOF_QUEUE.md names the typed build-output bindings that
    # follow the leased generation for every Cargo operation.
    build_outputs = {
        name: str(target)
        for name in (
            "CARGO_TARGET_DIR",
            "CARGO_BUILD_BUILD_DIR",
            "MOLT_CARGO_BUILD_DIR_BASE",
        )
    }
    assert {name: env[name] for name in build_outputs} == build_outputs
    if required:
        for name in ("TMPDIR", "TMP", "TEMP"):
            assert env[name] == str(target)
            assert name in bound["passed_names"] and name in bound["override_names"]
        assert bound["cargo_output_environment"] == outputs.identity()
    else:
        # A non-documentation build keeps the caller's temporary directory.
        assert env == ProcessEnvironment(
            {**original, **build_outputs}, rule=NameRule.host()
        )
        assert bound["cargo_output_environment"] == outputs.identity()
    assert original["TEMP"] == str(tmp_path / "guard-scratch")


def test_documentation_scratch_cannot_override_native_supervisor_requirements(tmp_path):
    with pytest.raises(ValueError, match="supervisor-owned"):
        execution_environment._cargo_output_environment_contract(
            {},
            {
                "build_tool_selection": {"rustdoc_required": True},
                "supervisor_owned_names": ["TEMP"],
            },
            outputs=_outputs(["cargo", "test"]),
            target=tmp_path,
        )


@pytest.mark.parametrize(
    "explicit,required", [(False, False), (True, False), (False, True)]
)
def test_unavailable_documenter_proxy_never_selects_an_alternate(
    tmp_path, monkeypatch, explicit, required
):
    documenter = _tool(tmp_path, "rustdoc")

    def unavailable(path, *, role, root, env):
        assert path == documenter and role == "rustdoc"
        raise toolchain_capture.RustupProxyUnavailable(
            role, {"stderr": "component unavailable", "unit": role}
        )

    monkeypatch.setattr(toolchain_capture, "resolve_rustup_proxy", unavailable)
    env = {"RUSTDOC": str(documenter)} if explicit else {"PATH": str(tmp_path)}
    if explicit or required:
        with pytest.raises(toolchain_capture.RustupProxyUnavailable):
            toolchain_capture.select_cargo_build_tool_environment(
                cwd=tmp_path, env=env, rustdoc_required=required
            )
    else:
        updates, receipt = toolchain_capture.select_cargo_build_tool_environment(
            cwd=tmp_path, env=env
        )
        assert updates == {} and receipt["rustdoc_available"] is False
        assert receipt["probes"][0]["unit"] == "rustdoc"


@pytest.mark.parametrize("unit", ["target", "host"])
@pytest.mark.parametrize(
    "language,role,flags", [("c", "CC", "CFLAGS"), ("c++", "CXX", "CXXFLAGS")]
)
def test_native_build_selection_uses_exact_unit_precedence_without_probes(
    tmp_path, monkeypatch, unit, language, role, flags
):
    host, target = "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"
    triple = target if unit == "target" else host
    chosen = _tool(tmp_path / "selected", "cc")
    archive = _tool(tmp_path / "independent", "ar")
    other = _tool(tmp_path / "ambient", "cc")
    _no_processes(monkeypatch)
    env = {
        role: str(other),
        "TARGET_" + role: str(other),
        "HOST_" + role: str(other),
        role + "_" + triple: str(chosen),
        "AR_" + triple: str(archive),
        flags: "-O1",
        flags + "_" + triple: "-O2",
        "PATH": "",
    }
    rows = toolchain_capture.select_cargo_native_units(
        required={unit: [language]}, target=target, host=host, cwd=tmp_path, env=env
    )
    assert rows == [
        {
            "units": {unit: [language]},
            "target": triple,
            "compilers": {language: [str(chosen), "-O1", "-O2"]},
            "archiver": str(archive),
            "resource_roots": [],
        }
    ]


def test_native_c_selection_deduplicates_equal_target_host_and_skips_rust_only(
    tmp_path, monkeypatch
):
    triple = "x86_64-unknown-linux-gnu"
    cc, ar = _tool(tmp_path, "cc"), _tool(tmp_path, "ar")
    _no_processes(monkeypatch)
    rows = toolchain_capture.select_cargo_native_units(
        required={"target": ["c"], "host": ["c"]},
        target=triple,
        host=triple,
        cwd=tmp_path,
        env={"CC": str(cc), "AR": str(ar)},
    )
    assert len(rows) == 1 and rows[0]["units"] == {"target": ["c"], "host": ["c"]}
    assert (
        toolchain_capture.select_cargo_native_units(
            required={}, target="wasm32-wasip1", host=triple, cwd=tmp_path, env={}
        )
        == []
    )
    with pytest.raises(ValueError, match="not native C"):
        toolchain_capture.select_cargo_native_units(
            required={"target": ["c"]},
            target="wasm32-wasip1",
            host=triple,
            cwd=tmp_path,
            env={},
        )


@pytest.mark.parametrize(
    "entry",
    [
        '[env]\nHOST_CC={value="foreign",force=true}\n',
        '[env]\nARFLAGS="--plugin=foreign"\n',
        '[build]\ntarget="aarch64-unknown-linux-gnu"\n',
    ],
)
def test_native_c_cargo_context_rejects_unresolved_selection_before_probe(
    tmp_path, monkeypatch, entry
):
    config = tmp_path / "config.toml"
    config.write_text(entry, encoding="utf-8")
    _no_processes(monkeypatch)
    monkeypatch.setattr(
        command_identity,
        "_tool_configuration_identities",
        lambda *args, **kwargs: [{"path": str(config)}],
    )
    with pytest.raises(ValueError, match="unsupported Cargo|explicit Cargo target"):
        execution_environment._require_cargo_build_tool_environment_context(
            command_admission.envelope_for_command(["cargo", "build"]),
            outputs=_outputs(["cargo", "build"]),
            cwd=tmp_path,
            env={"HOST_CC": "selected"},
            native_required=True,
        )


@pytest.mark.parametrize("kind", ["direct", "delegated", "python"])
@pytest.mark.parametrize(
    ("explicit", "inherited", "error"),
    [
        (None, None, "explicit Cargo target"),
        ("aarch64-unknown-linux-gnu", None, None),
        (None, "aarch64-unknown-linux-gnu", None),
        ("aarch64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", None),
        # Cargo CLI target overrides the inherited build target.
        ("aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu", None),
    ],
)
def test_native_c_context_uses_admitted_target_semantics(
    tmp_path, monkeypatch, kind, explicit, inherited, error
):
    config = tmp_path / "config.toml"
    config.write_text('[build]\ntarget="configured-unknown-target"\n', encoding="utf-8")
    _no_processes(monkeypatch)
    if kind == "python":
        # Real declared Cargo child: its --target wasm is a Molt alias.
        command = [
            "python3",
            "tools/venv_exec.py",
            "python3",
            "-m",
            "molt.cli",
            "internal-backend-build",
            "--target",
            "wasm",
            "--json",
        ]
        expected_error = "explicit Cargo target" if inherited is None else None
    else:
        command = ["cargo", "build"]
        if explicit is not None:
            command.extend(["--target", explicit])
        if kind == "delegated":
            command = [
                "uv",
                "run",
                "--no-sync",
                "python",
                "tools/guarded_exec.py",
                "--",
                *command,
            ]
        expected_error = error
    envelope = command_admission.envelope_for_command(command)
    seen = []

    def configurations(_name, *, cwd, env, command_argv):
        seen.append(list(command_argv))
        return [{"path": str(config)}]

    monkeypatch.setattr(
        command_identity, "_tool_configuration_identities", configurations
    )
    env = {} if inherited is None else {"CARGO_BUILD_TARGET": inherited}

    def admit():
        execution_environment._require_cargo_build_tool_environment_context(
            envelope,
            outputs=cargo_output_environment.CargoOutputEnvironment.for_envelope(
                envelope
            ),
            cwd=tmp_path,
            env=env,
            native_required=True,
        )

    if expected_error is None:
        admit()
        expected_target = inherited if kind == "python" else explicit or inherited
        assert (
            command_identity._rust_target(envelope, env, cwd=tmp_path)
            == expected_target
        )
    else:
        with pytest.raises(ValueError, match=expected_error):
            admit()
    expected_command = ["cargo", "build"]
    if explicit is not None:
        expected_command.extend(["--target", explicit])
    assert seen == [["cargo"] if kind == "python" else expected_command]


@pytest.mark.parametrize("delegated", [False, True])
def test_cargo_context_keeps_admitted_inline_config_before_binding(
    tmp_path, monkeypatch, delegated
):
    _no_processes(monkeypatch)
    command = ["cargo", "--config", 'build.rustc="unresolved-compiler"', "build"]
    if delegated:
        command = [
            "uv",
            "run",
            "--no-sync",
            "python",
            "tools/guarded_exec.py",
            "--",
            *command,
        ]
    envelope = command_admission.envelope_for_command(command)
    # A selected physical tool may have any filename; it cannot replace the
    # original admitted role/configuration coordinate.
    cargo = _tool(tmp_path, "selected-compiler-driver")
    with pytest.raises(ValueError, match="defines build.rustc"):
        execution_environment._require_cargo_build_tool_environment_context(
            envelope,
            outputs=cargo_output_environment.CargoOutputEnvironment.for_envelope(
                envelope
            ),
            cwd=tmp_path,
            env={"CARGO": str(cargo)},
            native_required=True,
        )


def test_cargo_and_native_build_environment_have_one_identity_authority():
    env = {
        "CARGO": "/selected/cargo",
        "HOST_CC": "/selected/cc",
        "TARGET_AR": "/selected/ar",
        "HOST_CFLAGS": "-O2",
        "ARFLAGS_aarch64_unknown_linux_gnu": "s",
    }
    assert execution_environment.environment_override_policy_error(env) is None
    assert set(command_identity.compile_environment_selection(env)) == set(env)
    assert (
        execution_environment.environment_override_policy_error(
            {"UNREGISTERED_TOOL": "x"}
        )
        is not None
    )


@pytest.mark.parametrize("operation", ["c", "c++"])
@pytest.mark.parametrize("unowned_flags", [False, True])
def test_locator_publishes_captured_physical_rust_and_native_build_selections(
    tmp_path, monkeypatch, operation, unowned_flags
):
    import hashlib
    import json
    from tests.tools.test_toolchain_capture import _native_build_capture_fixture
    from molt.exact_json import canonical_json_sha256
    from tools.proof_queue_pkg import process_image_capture

    identity, tools, env, command, _calls = _native_build_capture_fixture(
        tmp_path, monkeypatch, operation=operation
    )
    env.update(
        {
            "AWS_LC_SYS_USE_SYSTEM": "0",
            "AWS_LC_SYS_TARGET_"
            + ("CC" if operation == "c" else "CXX"): "/inactive-cross-only-driver",
            "AWS_LC_SYS_"
            + ("CC" if operation == "c" else "CXX"): "/ineffective-private-driver",
        }
    )
    if unowned_flags:
        env["HOST_CFLAGS_x86_64_unknown_linux_gnu"] = "-include /not-captured.h"
    observed = []

    def capture(plan, name, _envelope, _exact, **kwargs):
        observed.append((name, dict(kwargs["env"])))
        policy = next(row for row in plan.toolchain_policies if row.name == name)
        if name == "rustc":
            result = dict(identity)
        else:
            image = process_image_capture.capture_image("cargo", tools["cargo"])
            result = {
                "path": str(tools["cargo"]),
                "content_path": str(tools["cargo"]),
                "launcher_sha256": image["sha256"],
                "executable_sha256": image["sha256"],
                "version": f"cargo {policy.data['setup_value']}",
                "probe_cwd": str(tmp_path),
                "configuration_files": [],
                "process_images": [image],
            }
        result["policy_sha256"] = hashlib.sha256(
            json.dumps(policy.data, sort_keys=True, separators=(",", ":")).encode()
        ).hexdigest()
        result.pop("identity_sha256", None)
        result["identity_sha256"] = canonical_json_sha256(result)
        return result

    monkeypatch.setattr(command_identity, "_tool_identity", capture)
    envelope = {
        "argv": command,
        "toolchains": ["cargo", "rustc"],
        "cargo_native_units": {"target": ["c"]}
        if operation == "c"
        else {"host": ["c++"]},
    }

    def locate():
        return execution_environment._locate_toolchain_watch_roots(
            envelope, command, cwd=tmp_path, env=env, supervisor_binary=tools["rustc"]
        )

    if unowned_flags:
        before = dict(env)
        with pytest.raises(ValueError, match="HOST_CFLAGS_x86_64_unknown_linux_gnu"):
            locate()
        assert env == before
        return
    _, _, _, updates = locate()
    assert [name for name, _ in observed] == ["cargo", "rustc"]
    assert observed[1][1]["CARGO"] == str(tools["cargo"])
    assert updates[
        ("CC" if operation == "c" else "CXX") + "_x86_64_unknown_linux_gnu"
    ] == str(tools["selected-gcc" if operation == "c" else "selected-g++"])
    assert updates["RUSTC"] == str(tools["rustc"])
    assert updates["CARGO"] == str(tools["cargo"])
    assert env.get("RUSTC") is None and env.get("CARGO") is None


def test_native_build_selection_unions_languages_without_reselecting_shared_target(
    tmp_path, monkeypatch
):
    host = "x86_64-unknown-linux-gnu"
    cc, cxx, ar = (_tool(tmp_path, name) for name in ("cc", "cxx", "ar"))
    _no_processes(monkeypatch)
    selected = toolchain_capture.select_cargo_native_units(
        required={"target": ["c"], "host": ["c++"]},
        target=host,
        host=host,
        cwd=tmp_path,
        env={
            "CC": str(cc),
            "CXX": str(cxx),
            "AR": str(ar),
            "CFLAGS": "-DC_ONLY=1",
            "CXXFLAGS": "-DCPP_ONLY=1",
        },
    )
    assert selected == [
        {
            "units": {"target": ["c"], "host": ["c++"]},
            "target": host,
            "compilers": {
                "c": [str(cc), "-DC_ONLY=1"],
                "c++": [str(cxx), "-DCPP_ONLY=1"],
            },
            "archiver": str(ar),
            "resource_roots": [],
        }
    ]


def test_native_host_cpp_in_wasm_build_does_not_select_a_native_c_driver(
    tmp_path, monkeypatch
):
    host = "x86_64-unknown-linux-gnu"
    cxx, ar = (_tool(tmp_path, name) for name in ("cxx", "ar"))
    _no_processes(monkeypatch)
    selected = toolchain_capture.select_cargo_native_units(
        required={"host": ["c++"]},
        target="wasm32-wasip1",
        host=host,
        cwd=tmp_path,
        env={
            "HOST_CXX": str(cxx),
            "HOST_AR": str(ar),
            "CC": str(tmp_path / "must-not-resolve-cc"),
            "PATH": "",
        },
    )
    assert selected[0]["units"] == {"host": ["c++"]}
    assert selected[0]["target"] == host
    assert selected[0]["compilers"] == {"c++": [str(cxx)]}
    published = toolchain_capture.native_build_environment(
        {"native_build": [{"selection": selected[0]}]}
    )
    assert published == {
        "CXX_x86_64-unknown-linux-gnu": str(cxx),
        "CXX_x86_64_unknown_linux_gnu": str(cxx),
        "AR_x86_64-unknown-linux-gnu": str(ar),
        "AR_x86_64_unknown_linux_gnu": str(ar),
    }
