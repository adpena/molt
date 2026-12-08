from __future__ import annotations


import copy
from dataclasses import replace
import hashlib
import json
import os
import sys
from pathlib import Path

import pytest
from molt import disk_capacity
from molt.process_environment import NameRule, ProcessEnvironment
from tests.test_python_external_custody import standard_finders  # noqa: F401
from tests.process_guard_common import run_guarded_test_process
from molt.source_admission import repository_source_paths

from tools.proof_queue_pkg import cargo_cache_custody as cache
from tools.proof_queue_pkg import (
    custody_cas,
    execution_environment,
    command_identity,
    supervisor_custody,
    cargo_output_environment,
    command_admission,
)


pytestmark = pytest.mark.usefixtures("cargo_output_implementation_source")


@pytest.fixture(autouse=True)
def source_admission(monkeypatch):
    """Model neighbors' space; retain the real probe for actual Cargo oracles."""
    actual_free_space = disk_capacity._default_measure_free_bytes
    monkeypatch.setattr(
        execution_environment,
        "repository_source_paths",
        lambda root, *, run_git, include_untracked=False: [root / "main.rs"],
    )
    monkeypatch.setattr(
        disk_capacity,
        "_default_measure_free_bytes",
        lambda path: 1 << 50,
    )
    return actual_free_space


def _capture(inputs, overlays=(), *, hash_workers=1):
    reference, telemetry, verify = execution_environment.capture_source_content(
        source_root=inputs["source_root"],
        env=inputs["env"],
        overlays=overlays,
        cas_root=inputs["result_root"] / "custody-cas",
        hash_workers=hash_workers,
    )
    inputs["source_content"] = reference
    return telemetry, verify


@pytest.mark.parametrize("fault", ["missing-appears", "external-hardlink"])
def test_git_source_capture_retains_missing_and_alias_custody(
    tmp_path, monkeypatch, fault
):
    # Exercise the real shared Git inventory and the existing capture owner,
    # rather than the synthetic single-file inventory used by Cargo fixtures.
    monkeypatch.setattr(
        execution_environment, "repository_source_paths", repository_source_paths
    )
    root = tmp_path / "source with spaces"
    root.mkdir()
    for arguments in (
        ("init", "--quiet"),
        ("add", "main.rs", "missing.rs", ".gitignore"),
    ):
        if arguments[0] == "add":
            (root / "main.rs").write_bytes(b"fn main() {}\n")
            (root / "missing.rs").write_bytes(b"missing input\n")
            (root / ".gitignore").write_text("ignored-cache/\n", encoding="utf-8")
        run_guarded_test_process(["git", *arguments], cwd=root, check=True, timeout=30)
    (root / "missing.rs").unlink()
    ignored = root / "ignored-cache"
    ignored.mkdir()
    (ignored / "mutable").write_bytes(b"not source")
    if fault == "external-hardlink":
        os.link(root / "main.rs", tmp_path / "unadmitted-alias")
        with pytest.raises(ValueError, match="aliases outside admitted source"):
            execution_environment.capture_source_content(
                source_root=root,
                env=dict(os.environ),
                overlays=(),
                cas_root=tmp_path / "cas",
                hash_workers=1,
            )
        return
    reference, telemetry, verify = execution_environment.capture_source_content(
        source_root=root,
        env=dict(os.environ),
        overlays=(),
        cas_root=tmp_path / "cas",
        hash_workers=1,
    )
    payload = custody_cas.read_ref(reference, expected_root=tmp_path / "cas")
    assert payload["missing"] == ["missing.rs"]
    assert {row["path"] for row in payload["files"]} == {"main.rs", ".gitignore"}
    assert telemetry["file_count"] == 2
    (ignored / "mutable").write_bytes(b"still not source")
    verify()
    (root / "missing.rs").write_bytes(b"appeared\n")
    with pytest.raises(ValueError, match="missing source input appeared"):
        verify()


def _outputs(command: list[str]) -> cargo_output_environment.CargoOutputEnvironment:
    """Derive output roles from admitted Cargo syntax, never execution rewriting."""
    return cargo_output_environment.CargoOutputEnvironment.for_invocation(
        command_admission.parse_cargo_invocation(command)
    )


def _inputs(tmp_path: Path) -> dict:
    source = tmp_path / "source"
    source.mkdir()
    (source / "main.rs").write_text("fn main() {}\n", encoding="utf-8")
    inputs = {
        "result_root": tmp_path / "proofs",
        "source_root": source,
        "toolchains": {},
        "command": ["cargo", "test", "--offline"],
        "env": {"RUSTFLAGS": "-Cdebuginfo=0", "CARGO_TARGET_DIR": "requested"},
        "requested_target": "requested",
        "run_id": "unit-one",
        "execution_nonce_sha256": "a" * 64,
        "timeout_s": 0.0,
        "source_snapshot": {"root": str(source), "commit": "initial"},
    }
    inputs["outputs"] = _outputs(inputs["command"])
    _capture(inputs)
    return inputs


@pytest.mark.parametrize(
    "name",
    [
        "MOLT_GUARD_SCRATCH_ROOT",
        "MOLT_MEMORY_GUARD_ACTIVE",
        "MOLT_MEMORY_GUARD_PID",
        "MOLT_MEMORY_GUARD_TOKEN",
        "MOLT_MEMORY_GUARD_MARKER",
    ],
)
def test_guard_transport_changes_do_not_fork_cargo_compilation_identity(name):
    arguments = {"source": {}, "toolchains": {}, "command": ["cargo", "test"]}
    arguments["outputs"] = _outputs(arguments["command"])
    base = cache.input_identity(**arguments, env={"RUSTFLAGS": "-Cdebuginfo=0"})
    changed = cache.input_identity(
        **arguments, env={"RUSTFLAGS": "-Cdebuginfo=0", name: "per-run-custody"}
    )
    assert base == changed
    assert name in command_identity._QUEUE_CUSTODY_ENV_NAMES


@pytest.mark.parametrize("rule", list(NameRule))
def test_cache_transport_filter_uses_child_environment_rule(rule):
    command = ["cargo", "test"]
    arguments = {
        "source": {},
        "toolchains": {},
        "command": command,
        "outputs": _outputs(command),
    }
    base = cache.input_identity(
        **arguments, env=ProcessEnvironment({"RUSTFLAGS": "flags"}, rule=rule)
    )
    changed = cache.input_identity(
        **arguments,
        env=ProcessEnvironment(
            {"RUSTFLAGS": "flags", "molt_guard_scratch_root": "semantic-on-posix"},
            rule=rule,
        ),
    )
    assert (base == changed) is (rule is NameRule.WINDOWS)


def test_queue_environment_preserves_scratch_custody_without_admitting_secrets(
    tmp_path,
):
    from molt import temporary_artifacts as scratch

    state = tmp_path / "tmp" / "memory_guard"
    inherited = {
        "MOLT_MEMORY_GUARD_STATE_ROOT": str(state),
        "MOLT_MEMORY_GUARD_TOKEN": "a" * 32,
        "MOLT_MEMORY_GUARD_MARKER": str(state / "active" / "fixture.json"),
        "MOLT_API_TOKEN": "external-credential",
    }
    lease = scratch.acquire_guard_scratch(tmp_path, inherited)
    inherited[scratch.SCRATCH_ENV] = str(lease.target)
    try:
        selected, contract = execution_environment._deterministic_execution_environment(
            inherited, override_names=[]
        )
        assert scratch.guard_scratch(selected) == lease.target
        assert contract["omitted_names"] == ["MOLT_API_TOKEN"]
        for name in selected:
            assert execution_environment.environment_override_policy_error(
                {name: "forged"}
            )
        authority = execution_environment._execution_environment_authority(
            selected,
            applied_cargo_policies=[],
            fingerprint_key=b"fixture",
            contract=contract,
        )
        assert "a" * 32 not in json.dumps(authority)
        assert authority["variables"]["MOLT_MEMORY_GUARD_TOKEN"]["redacted"] is True
    finally:
        scratch.finish_guard_scratch(
            lease,
            closed=True,
            success=True,
            evidence={"authority": "fixture"},
            timings=scratch.ScratchFinalizationTimings(),
        )


@pytest.mark.parametrize(
    "name",
    [
        "TMPDIR",
        "TMP",
        "TEMP",
        "MOLT_BACKEND_MEMORY_AVAILABLE_GB",
        "MOLT_BACKEND_MAX_PROCESS_RSS_GB",
    ],
)
def test_caller_temp_and_backend_policy_remain_compilation_inputs(name):
    arguments = {"source": {}, "toolchains": {}, "command": ["cargo", "build"]}
    arguments["outputs"] = _outputs(arguments["command"])
    assert cache.input_identity(**arguments, env={name: "one"}) != cache.input_identity(
        **arguments, env={name: "two"}
    )


@pytest.mark.parametrize(
    "subcommand", ["test", "doc", "rustdoc", "build", "check", "run"]
)
def test_output_environment_roundtrips_acquisition_and_parent_policy(
    tmp_path, subcommand
):
    inputs = _inputs(tmp_path)
    inputs["command"] = ["cargo", "+fixture", subcommand, "--offline"]
    inputs["outputs"] = _outputs(inputs["command"])
    inputs["env"].update(
        TEMP="caller-temp",
        TMP="caller-tmp",
        TMPDIR="caller-tmpdir",
        MOLT_CARGO_BUILD_DIR_BASE=str(tmp_path / "unleased-intermediates"),
    )
    original = dict(inputs["env"])
    lease = cache.acquire(**inputs)
    try:
        outputs = inputs["outputs"]
        assert isinstance(lease.environment, ProcessEnvironment)
        assert lease.environment.rule is NameRule.host()
        assert lease.environment.child_block() == outputs.bind(
            original, target=lease.target
        )
        assert inputs["env"] == original
        final_env, contract = execution_environment._cargo_output_environment_contract(
            lease.environment,
            {"passed_names": sorted(original), "override_names": []},
            outputs=outputs,
            target=lease.target,
        )
        assert set(final_env) == set(contract["passed_names"])
        assert contract["cargo_output_environment"] == outputs.identity()
        identity = custody_cas.read_ref(
            lease.provenance["inputs"], expected_root=lease.cas_root
        )["identity"]
        assert identity["output_environment"] == outputs.identity()
        assert str(lease.target) not in json.dumps(identity["output_environment"])
        # This is the parent consumer which rejected ci77 after its successful
        # command, not just a test of environment dictionary edits.
        cache.validate_prelaunch(
            lease.provenance,
            cas_root=lease.cas_root,
            command=inputs["command"],
            outputs=outputs,
            env=final_env,
            toolchains=inputs["toolchains"],
            source_root=str(inputs["source_root"]),
            source_snapshot=inputs["source_snapshot"],
            source_content=inputs["source_content"],
        )
    finally:
        lease.close()


@pytest.mark.parametrize(
    "name",
    [
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_BUILD_DIR",
        "MOLT_CARGO_BUILD_DIR_BASE",
        "TEMP",
        "TMP",
        "TMPDIR",
    ],
)
@pytest.mark.parametrize("mutation", ["redirect", "remove"])
def test_symbolic_output_identity_never_admits_forged_actual_binding(
    tmp_path, name, mutation
):
    inputs = _inputs(tmp_path)
    lease = cache.acquire(**inputs)
    try:
        forged = dict(lease.environment)
        if mutation == "redirect":
            forged[name] = str(tmp_path / "unowned")
        else:
            del forged[name]
        with pytest.raises(ValueError, match="output environment differs"):
            cache.validate_prelaunch(
                lease.provenance,
                cas_root=lease.cas_root,
                command=inputs["command"],
                outputs=inputs["outputs"],
                env=forged,
                toolchains=inputs["toolchains"],
                source_root=str(inputs["source_root"]),
                source_snapshot=inputs["source_snapshot"],
                source_content=inputs["source_content"],
            )
    finally:
        lease.close()


@pytest.mark.parametrize("subcommand", ["test", "doc", "rustdoc"])
def test_owned_temporary_paths_are_roles_not_caller_values(subcommand):
    arguments = {"source": {}, "toolchains": {}, "command": ["cargo", subcommand]}
    arguments["outputs"] = _outputs(arguments["command"])
    base = cache.input_identity(**arguments, env={"TEMP": "one", "RUSTFLAGS": "one"})
    assert base == cache.input_identity(
        **arguments, env={"TEMP": "two", "TMPDIR": "added", "RUSTFLAGS": "one"}
    )
    assert base != cache.input_identity(
        **arguments, env={"TEMP": "one", "RUSTFLAGS": "two"}
    )
    assert base != cache.input_identity(
        **arguments,
        env={"TEMP": "one", "RUSTFLAGS": "one", "MOLT_BACKEND_MAX_PROCESS_RSS_GB": "4"},
    )


def test_output_variable_case_follows_host_environment_semantics(tmp_path):
    outputs = _outputs(["cargo", "test"])
    env = outputs.bind({"temp": "caller-lowercase"}, target=tmp_path)
    if os.name == "nt":
        assert "temp" not in env
        with pytest.raises(ValueError, match="output environment differs"):
            outputs.validate({**env, "temp": str(tmp_path)}, target=tmp_path)
    else:
        assert env["temp"] == "caller-lowercase"
        assert outputs.caller_environment(env) == {"temp": "caller-lowercase"}
    outputs.validate(env, target=tmp_path)


def test_output_policy_uses_parsed_operation_not_argument_spellings():
    outputs = _outputs(["cargo", "--config", "test", "build", "--package", "rustdoc"])
    assert outputs.names == (
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_BUILD_DIR",
        "MOLT_CARGO_BUILD_DIR_BASE",
    )
    assert _outputs(
        ["cargo", "test", "--", "--target-dir=opaque-harness-argument"]
    ).documentation
    assert not _outputs(["cargo", "test", "--help"]).documentation


def test_admitted_delegated_outputs_survive_python_custody_rewriting(tmp_path):
    """The parent reconstructs Cargo output roles from admission, not transport."""
    admitted_argv = [
        "uv",
        "run",
        "--no-sync",
        "python",
        "tools/guarded_exec.py",
        "--",
        "cargo",
        "test",
    ]
    envelope = command_admission.envelope_for_command(admitted_argv)
    outputs = cargo_output_environment.CargoOutputEnvironment.for_envelope(envelope)
    execution_command = command_admission._python_bootstrap_command(
        envelope, admitted_argv, environment_root=Path(sys.prefix)
    )
    assert command_admission._nested_command(execution_command) is None
    with pytest.raises(ValueError):
        command_admission.parse_cargo_invocation(execution_command)

    inputs = _inputs(tmp_path)
    inputs["command"] = execution_command
    inputs["outputs"] = outputs
    lease = cache.acquire(**inputs)
    try:
        final_env, _contract = execution_environment._cargo_output_environment_contract(
            lease.environment,
            {"passed_names": [], "override_names": []},
            outputs=outputs,
            target=lease.target,
        )
        identity = custody_cas.read_ref(
            lease.provenance["inputs"], expected_root=lease.cas_root
        )["identity"]
        assert identity["command"] == execution_command
        assert identity["output_environment"] == outputs.identity()

        reconstructed = cargo_output_environment.CargoOutputEnvironment.for_envelope(
            envelope
        )
        cache.validate_prelaunch(
            lease.provenance,
            cas_root=lease.cas_root,
            command=execution_command,
            outputs=reconstructed,
            env=final_env,
            toolchains=inputs["toolchains"],
            source_root=str(inputs["source_root"]),
            source_snapshot=inputs["source_snapshot"],
            source_content=inputs["source_content"],
        )
        with pytest.raises(ValueError, match="identity mismatch"):
            cache.validate_prelaunch(
                lease.provenance,
                cas_root=lease.cas_root,
                command=[*execution_command, "--nocapture"],
                outputs=reconstructed,
                env=final_env,
                toolchains=inputs["toolchains"],
                source_root=str(inputs["source_root"]),
                source_snapshot=inputs["source_snapshot"],
                source_content=inputs["source_content"],
            )
        wrong_policy = cargo_output_environment.CargoOutputEnvironment(
            documentation=False
        )
        with pytest.raises(ValueError, match="identity mismatch"):
            cache.validate_prelaunch(
                lease.provenance,
                cas_root=lease.cas_root,
                command=execution_command,
                outputs=wrong_policy,
                env=final_env,
                toolchains=inputs["toolchains"],
                source_root=str(inputs["source_root"]),
                source_snapshot=inputs["source_snapshot"],
                source_content=inputs["source_content"],
            )
    finally:
        lease.close()


@pytest.mark.parametrize("hash_workers", [1, 4])
def test_source_inventory_uses_planned_workers_with_identical_content_and_fences(
    tmp_path, hash_workers
):
    inputs = _inputs(tmp_path)
    overlay = inputs["source_root"] / "overlay.rs"
    overlay.write_bytes(b"const VALUE: u8 = 7;\n")
    serial, _ = _capture(inputs, [overlay], hash_workers=1)
    reference = inputs["source_content"]
    telemetry, verify = _capture(inputs, [overlay], hash_workers=hash_workers)
    assert inputs["source_content"] == reference
    profile = telemetry["inventory_profile"]
    assert profile["hash_workers"] == hash_workers
    assert profile["hashed_files"] == telemetry["file_count"] == 2
    assert (
        profile["hashed_bytes"] == telemetry["bytes_hashed"] == serial["bytes_hashed"]
    )
    assert 0 <= profile["hash_seconds"] <= telemetry["capture_s"]
    verify()
    overlay.write_bytes(b"const VALUE: u8 = 8;\n")
    with pytest.raises(ValueError, match="changed"):
        verify()


def _terminal_receipt(
    lease: cache.CargoCacheLease, *, process_cleanup_safe: bool = True
) -> dict:
    return {
        "schema": cache.TERMINAL_RECEIPT_SCHEMA,
        "cargo_target_layout": lease.provenance["cargo_target_layout"],
        "workspace_sha256": lease.provenance.get("workspace_sha256"),
        **(
            {"cargo_output_root": lease.provenance["cargo_output_root"]}
            if "cargo_output_root" in lease.provenance
            else {}
        ),
        "run_id": lease.provenance["generation_run_id"],
        "execution_nonce_sha256": lease.provenance["execution_nonce_sha256"],
        "input_sha256": lease.provenance["input_sha256"],
        "generation_id": lease.provenance.get("generation_id"),
        "target": lease.provenance["path"],
        "execution_custody_sha256": "b" * 64,
        "process_cleanup_safe": process_cleanup_safe,
        "guard_receipt": {"sha256": "c" * 64},
        "process_supervisor": {"receipt": {"state": "COMPLETE"}},
        "queue_terminal": {
            "schema": supervisor_custody.QUEUE_TERMINAL_SCHEMA,
            "status": "failed",
            "returncode": 2,
            "command_returncode": None,
            "execution_error": None,
        },
    }


def test_compact_target_requires_exclusive_creation_even_if_empty(
    tmp_path, monkeypatch
):
    inputs = _inputs(tmp_path)
    derive = cache.cargo_output_layout.CargoOutputLayout.target
    targets = []

    def preexisting(self, *args, **kwargs):
        target = derive(self, *args, **kwargs)
        target.mkdir(parents=True)
        targets.append(target)
        return target

    monkeypatch.setattr(
        cache.cargo_output_layout.CargoOutputLayout, "target", preexisting
    )
    with pytest.raises(FileExistsError):
        cache.acquire(**inputs)
    assert targets and targets[0].is_dir()
    assert not list(targets[0].iterdir())


@pytest.mark.parametrize(
    "mutation", ["old-schema", "missing-outcome", "command-substitution"]
)
def test_terminal_contract_rejects_legacy_or_substituted_outcomes(tmp_path, mutation):
    inputs = _inputs(tmp_path)
    lease = cache.acquire(**inputs)
    lease.close()
    receipt = _terminal_receipt(lease)
    if mutation == "old-schema":
        receipt["schema"] = "molt.proof-cargo-cache-terminal-receipt.v1"
    elif mutation == "missing-outcome":
        receipt.pop("queue_terminal")
    else:
        receipt["command_returncode"] = 0
    with pytest.raises(
        ValueError, match="schema mismatch|final queue outcome|command result"
    ):
        cache.record_terminal_receipt(
            result_root=inputs["result_root"],
            provenance=lease.provenance,
            terminal_receipt=receipt,
        )
    assert lease.target.is_dir()


@pytest.mark.parametrize(
    "dimension", ["source", "revision", "toolchain", "command", "environment"]
)
def test_semantic_input_changes_never_admit_previous_generation(tmp_path, dimension):
    inputs = _inputs(tmp_path)
    first = cache.acquire(**inputs)
    first.close()
    if dimension == "source":
        (inputs["source_root"] / "main.rs").write_text(
            "fn main() { panic!(); }\n", encoding="utf-8"
        )
        _capture(inputs)
    elif dimension == "revision":
        inputs["source_snapshot"]["commit"] = "new-revision"
    elif dimension == "toolchain":
        inputs["toolchains"] = {
            "rustc": {"path": str(tmp_path / "rustc"), "sha256": "a" * 64, "size": 1}
        }
    elif dimension == "command":
        inputs["command"] += ["--target", "wasm32-unknown-unknown"]
        inputs["outputs"] = _outputs(inputs["command"])
    else:
        inputs["env"]["RUSTFLAGS"] = "-Cdebuginfo=1"
    second = cache.acquire(**inputs)
    try:
        assert second.provenance["state"] == "cold"
        assert second.target != first.target
    finally:
        second.close()


def test_runner_input_binding_rejects_forged_semantic_environment(tmp_path):
    inputs = _inputs(tmp_path)
    lease = cache.acquire(**inputs)
    try:
        original = lease.environment
        forged = original.updated({"RUSTFLAGS": "changed"})
        assert lease.environment is original
        assert forged.rule is original.rule
        assert forged["RUSTFLAGS"] == "changed"
        with pytest.raises(ValueError, match="identity mismatch"):
            cache.validate_prelaunch(
                lease.provenance,
                cas_root=lease.cas_root,
                command=inputs["command"],
                outputs=inputs["outputs"],
                env=forged,
                toolchains=inputs["toolchains"],
                source_root=str(inputs["source_root"]),
                source_snapshot=inputs["source_snapshot"],
                source_content=inputs["source_content"],
            )
    finally:
        lease.close()


@pytest.mark.parametrize(
    "field,value",
    [
        ("generation_id", "0" * 16),
        ("generation_run_id", ""),
        ("execution_nonce_sha256", "not-a-digest"),
    ],
)
def test_prelaunch_rejects_substituted_generation_provenance(tmp_path, field, value):
    inputs = _inputs(tmp_path)
    lease = cache.acquire(**inputs)
    try:
        forged = copy.deepcopy(lease.provenance)
        forged[field] = value
        with pytest.raises(ValueError, match="generation provenance|coordinate"):
            cache.validate_prelaunch(
                forged,
                cas_root=lease.cas_root,
                command=inputs["command"],
                outputs=inputs["outputs"],
                env=lease.environment,
                toolchains=inputs["toolchains"],
                source_root=str(inputs["source_root"]),
                source_snapshot=inputs["source_snapshot"],
                source_content=inputs["source_content"],
            )
    finally:
        lease.close()


def test_explicit_target_argument_cannot_bypass_effective_target(
    tmp_path: Path,
) -> None:
    inputs = _inputs(tmp_path)
    inputs["command"] += ["--target-dir", str(tmp_path / "escape")]
    with pytest.raises(ValueError, match="bypasses proof target custody"):
        _outputs(inputs["command"])


def test_source_admission_excludes_local_cache_but_includes_explicit_overlay(
    tmp_path: Path,
) -> None:
    inputs = _inputs(tmp_path)
    original = inputs["source_content"]
    ignored = inputs["source_root"] / "ignored-cache"
    ignored.write_bytes(b"not an admitted source")
    telemetry, verify = _capture(inputs)
    assert inputs["source_content"] == original
    assert telemetry["file_count"] == 1
    ignored.write_bytes(b"changed cache")
    verify()
    _capture(inputs, [ignored])
    assert inputs["source_content"] != original


def test_current_source_receipt_cannot_be_substituted_by_cache_inputs(
    tmp_path: Path,
) -> None:
    inputs = _inputs(tmp_path)
    lease = cache.acquire(**inputs)
    try:
        (inputs["source_root"] / "main.rs").write_bytes(b"different dirty bytes")
        _capture(inputs)
        with pytest.raises(ValueError, match="identity mismatch"):
            cache.validate_prelaunch(
                lease.provenance,
                cas_root=lease.cas_root,
                command=inputs["command"],
                outputs=inputs["outputs"],
                env=lease.environment,
                toolchains=inputs["toolchains"],
                source_root=str(inputs["source_root"]),
                source_snapshot=inputs["source_snapshot"],
                source_content=inputs["source_content"],
            )
    finally:
        lease.close()


def test_source_content_terminal_fence_rejects_changed_bytes(tmp_path: Path) -> None:
    inputs = _inputs(tmp_path)
    _, verify = _capture(inputs)
    (inputs["source_root"] / "main.rs").write_bytes(b"changed")
    with pytest.raises(ValueError):
        verify()


def test_current_receipt_cannot_assert_unsupported_warm_admission(
    tmp_path: Path,
) -> None:
    inputs = _inputs(tmp_path)
    lease = cache.acquire(**inputs)
    try:
        forged = copy.deepcopy(lease.provenance)
        forged["state"] = "reused"
        with pytest.raises(ValueError, match="prelaunch state is invalid"):
            cache.validate_prelaunch(
                forged,
                cas_root=lease.cas_root,
                command=inputs["command"],
                outputs=inputs["outputs"],
                env=lease.environment,
                toolchains=inputs["toolchains"],
                source_root=str(inputs["source_root"]),
                source_snapshot=inputs["source_snapshot"],
                source_content=inputs["source_content"],
            )
    finally:
        lease.close()


@pytest.mark.parametrize(
    "operation,member",
    [
        ("c", "selected-gcc"),
        ("c", "cc1"),
        ("c", "as"),
        ("c", "selected-ar"),
        ("c++", "selected-g++"),
        ("c++", "cc1plus"),
    ],
)
def test_native_build_process_closure_participates_in_cargo_cache_inputs(
    tmp_path, monkeypatch, operation, member
):
    from tests.tools.test_toolchain_capture import _native_build_capture_fixture
    from tools.proof_queue_pkg import toolchain_capture

    identity, tools, env, command, _calls = _native_build_capture_fixture(
        tmp_path, monkeypatch, operation=operation
    )
    arguments = {
        "source": {"root": str(tmp_path), "commit": "fixed"},
        "toolchains": {"rustc": identity},
        "command": command,
        "outputs": _outputs(command),
        "env": env,
    }
    arguments["outputs"] = replace(arguments["outputs"], cache_domain="cargo-workspace")
    before = cache.input_identity(**arguments)
    tools[member].write_bytes(b"replacement C build input")
    # A new generation must come from the actual capture producer, including
    # helper transcripts, rather than resealing stale closure metadata.
    images, selection = toolchain_capture.capture_rust_link_process_images(
        rustc=tools["rustc"],
        cargo=tools["cargo"],
        cwd=tmp_path,
        env=env,
        target=None,
        rustc_version="rustc 1.99.0\nhost: x86_64-unknown-linux-gnu\n",
        command_argv=command,
        admitted_command=command,
        native_units={"target": ["c"]} if operation == "c" else {"host": ["c++"]},
    )
    refreshed = dict(
        identity,
        process_images=[identity["process_images"][0], *images],
        link_selection=selection,
    )
    refreshed.pop("identity_sha256")
    refreshed["identity_sha256"] = cache.canonical_json_sha256(refreshed)
    arguments["toolchains"] = {"rustc": refreshed}
    after = cache.input_identity(**arguments)
    assert after != before
    assert cache._workspace_identity(after) != cache._workspace_identity(before)


def test_selected_ignored_differential_source_has_replay_capture_and_terminal_fences(
    tmp_path, monkeypatch
):
    inputs = _inputs(tmp_path)
    root = inputs["source_root"]
    ignored = root / "ignored.py"
    ignored.write_bytes(b"print('before')\n")
    # Existing source-admission fixture supplies only main.rs as Git-visible;
    # this selected file must enter through the real explicit overlay owner.
    monkeypatch.setattr(command_admission, "_REPO_ROOT", root)
    command = command_admission.selected_differential_lane_command(
        "runtime.public-consumers.native", cases=["ignored.py"]
    )
    envelope = command_admission.envelope_for_command(command)
    expected = command_admission.differential_source_bindings(envelope)
    assert expected == {"ignored.py": hashlib.sha256(b"print('before')\n").hexdigest()}
    source_ref, telemetry, verify = execution_environment.capture_source_content(
        source_root=root,
        env=inputs["env"],
        overlays=[ignored],
        cas_root=inputs["result_root"] / "custody-cas",
        hash_workers=1,
        expected_files=expected,
    )
    assert telemetry["file_count"] == 2
    recorded = custody_cas.read_ref(
        source_ref, expected_root=inputs["result_root"] / "custody-cas"
    )
    assert (
        next(row["sha256"] for row in recorded["files"] if row["path"] == "ignored.py")
        == expected["ignored.py"]
    )
    command_admission.validate_envelope(envelope, command)
    verify()
    ignored.write_bytes(b"print('after!')\n")
    # Independent replay, capture-gap, and live-generation controls all observe
    # the actual ignored input bytes through their existing production owners.
    with pytest.raises(ValueError, match="envelope"):
        command_admission.validate_envelope(envelope, command)
    with pytest.raises(ValueError, match="changed since command admission"):
        execution_environment.capture_source_content(
            source_root=root,
            env=inputs["env"],
            overlays=[ignored],
            cas_root=inputs["result_root"] / "custody-cas",
            hash_workers=1,
            expected_files=expected,
        )
    with pytest.raises(ValueError):
        verify()
    with pytest.raises(ValueError, match="missing from"):
        execution_environment.capture_source_content(
            source_root=root,
            env=inputs["env"],
            overlays=(),
            cas_root=inputs["result_root"] / "custody-cas",
            hash_workers=1,
            expected_files=expected,
        )


@pytest.mark.parametrize("selected_cases", [False, True])
def test_python_driver_output_roles_survive_acquisition_and_parent_validation(
    tmp_path: Path, selected_cases: bool
) -> None:
    inputs = _inputs(tmp_path)
    lane = command_admission.proof_plan.ProofPlan.load().named_lane(
        "runtime.public-consumers.native"
    )
    argv = (
        command_admission.selected_differential_lane_command(
            lane.id, cases=lane.differential_cases[:1]
        )
        if selected_cases
        else list(lane.argv)
    )
    envelope = command_admission.envelope_for_command(argv)
    outputs = cargo_output_environment.CargoOutputEnvironment.for_envelope(envelope)
    inputs["command"] = command_admission._python_bootstrap_command(
        envelope, argv, environment_root=Path(sys.prefix)
    )
    inputs["outputs"] = outputs
    scratch = (tmp_path / "proof-scratch").resolve()
    scratch.mkdir()
    receipts = str(tmp_path / "differential-receipts")
    inputs["env"].update(
        MOLT_PROOF_SCRATCH_ROOT=str(scratch),
        MOLT_DIFF_ROOT=receipts,
        MOLT_DIFF_CARGO_TARGET_DIR="old-diff-target",
        MOLT_DIFF_TMPDIR="old-diff-scratch",
        MOLT_COMPAT_SCRATCH_ROOT="old-compat-scratch",
    )
    lease = cache.acquire(**inputs)
    try:
        bound = lease.environment
        assert bound["CARGO_TARGET_DIR"] == str(lease.target)
        assert bound["MOLT_DIFF_CARGO_TARGET_DIR"] == str(lease.target)
        assert bound["MOLT_DIFF_TMPDIR"] == str(scratch)
        assert bound["MOLT_COMPAT_SCRATCH_ROOT"] == str(scratch)
        assert bound["MOLT_DIFF_ROOT"] == receipts
        assert outputs.identity()["bindings"]["MOLT_DIFF_TMPDIR"] == {
            "role": "scratch-output"
        }
        assert outputs.identity()["bindings"]["MOLT_DIFF_CARGO_TARGET_DIR"] == {
            "role": "build-output"
        }
        identity = custody_cas.read_ref(
            lease.provenance["inputs"], expected_root=lease.cas_root
        )["identity"]
        identity_arguments = {
            "source": identity["source"],
            "toolchains": inputs["toolchains"],
            "command": inputs["command"],
            "outputs": outputs,
        }
        assert cache.input_identity(**identity_arguments, env=inputs["env"]) == identity
        other_nonce = {
            **inputs["env"],
            "MOLT_PROOF_SCRATCH_ROOT": str(tmp_path / "other-proof-nonce"),
            "MOLT_DIFF_CARGO_TARGET_DIR": "different-diff-target",
            "MOLT_DIFF_TMPDIR": "different-diff-scratch",
            "MOLT_COMPAT_SCRATCH_ROOT": "different-compat-scratch",
        }
        assert cache.input_identity(**identity_arguments, env=other_nonce) == identity
        assert (
            cache.input_identity(
                **identity_arguments, env={**other_nonce, "RUSTFLAGS": "-Cdebuginfo=1"}
            )
            != identity
        )
        final, _contract = execution_environment._cargo_output_environment_contract(
            bound,
            {"passed_names": [], "override_names": []},
            outputs=outputs,
            target=lease.target,
        )
        # Independently reconstruct from original admission after Python transport
        # rewriting, as the real terminal parent does.
        reconstructed = cargo_output_environment.CargoOutputEnvironment.for_envelope(
            envelope
        )

        def validate(env):
            cache.validate_prelaunch(
                lease.provenance,
                cas_root=lease.cas_root,
                command=inputs["command"],
                outputs=reconstructed,
                env=env,
                toolchains=inputs["toolchains"],
                source_root=str(inputs["source_root"]),
                source_snapshot=inputs["source_snapshot"],
                source_content=inputs["source_content"],
            )

        validate(final)
        for name in (
            "MOLT_DIFF_CARGO_TARGET_DIR",
            "MOLT_DIFF_TMPDIR",
            "MOLT_COMPAT_SCRATCH_ROOT",
        ):
            for value in (None, "escaped"):
                forged = dict(final)
                if value is None:
                    del forged[name]
                else:
                    forged[name] = value
                with pytest.raises(ValueError, match="output environment differs"):
                    validate(forged)
    finally:
        lease.close()


def _workspace_inputs(tmp_path):
    inputs = _inputs(tmp_path)
    plan = command_admission._proof_command_registry()["plan"]
    registered = next(
        c for c in plan.commands if c.id == "rust.test.runtime-cold-lifecycle"
    )
    envelope = command_admission.envelope_for_command(registered.argv)
    inputs["outputs"] = cargo_output_environment.CargoOutputEnvironment.for_envelope(
        envelope
    )
    # The driver has a separate, run-owned scratch boundary.
    scratch = tmp_path / "scratch"
    scratch.mkdir()
    inputs["env"]["MOLT_PROOF_SCRATCH_ROOT"] = str(scratch)
    return inputs


def _finish_workspace(lease, inputs):
    lease.close()
    return cache.record_terminal_receipt(
        result_root=inputs["result_root"],
        provenance=lease.provenance,
        terminal_receipt=_terminal_receipt(lease),
    )


def test_workspace_reuses_after_edits(tmp_path: Path) -> None:
    inputs = _workspace_inputs(tmp_path)
    first = cache.acquire(**inputs)
    (first.target / "compiler-artifact").write_bytes(b"built")
    projection = _finish_workspace(first, inputs)
    inputs.update(run_id="unit-two", execution_nonce_sha256="d" * 64)
    (inputs["source_root"] / "main.rs").write_text(
        'fn main() {println!("edited");}\n', encoding="utf-8"
    )
    _capture(inputs)
    inputs["command"] = ["cargo", "test", "different-filter"]
    second = cache.acquire(**inputs)
    try:
        assert second.target == first.target
        assert second.provenance["input_sha256"] != first.provenance["input_sha256"]
        assert second.provenance["state"] == "reused"
        assert (second.target / "compiler-artifact").read_bytes() == b"built"
        cache.validate_terminal_receipt(
            result_root=inputs["result_root"],
            projection=projection,
            provenance=first.provenance,
            run_id="unit-one",
            execution_nonce_sha256="a" * 64,
        )
    finally:
        second.close()


@pytest.mark.skipif(
    sys.platform == "win32",
    reason="Windows passes no lock; its job object ends the tree",
)
def test_a_surviving_descendant_holds_its_target_until_it_exits(tmp_path: Path) -> None:
    """The orphan guard: a process that inherited the run's run-owner lock, such
    as an orphan rustc or linker under Cargo, refuses the next run until it
    exits, and the target is reused after."""
    import subprocess

    from tools.command_execution import CommandExecutor

    inputs = _workspace_inputs(tmp_path)
    first = cache.acquire(**inputs)
    # The product spawn path: guarded_execution passes the same descriptor.
    commands = CommandExecutor.for_file(__file__, stem="MOLT_PROOF")
    survivor = commands.start_owned(
        [sys.executable, "-c", "import sys; sys.stdin.readline()"],
        stdin=subprocess.PIPE,
        pass_fds=first.inherited_fds,
        start_new_session=True,
    )
    try:
        first.close()
        inputs.update(run_id="unit-two", execution_nonce_sha256="d" * 64)
        with pytest.raises(cache.TargetHeld) as held:
            cache.acquire(**inputs)
        assert held.value.target == first.target
    finally:
        assert survivor.stdin is not None
        survivor.stdin.close()
        assert commands.wait_owned(survivor, timeout=30) == 0
    second = cache.acquire(**inputs)
    try:
        assert second.target == first.target
        assert second.provenance["state"] == "reused"
    finally:
        second.close()


@pytest.mark.slow
@pytest.mark.usefixtures("standard_finders")
def test_workspace_real_cargo_warm_and_declared_edits(
    tmp_path, monkeypatch, source_admission
):
    import shutil
    import py_compile
    from tests.test_python_external_custody import _ExternalFixture
    from molt.python_environment_location import locate_current_python_environment
    from tools.proof_queue_pkg.process_image_capture import capture_image
    from tools.harness_memory_guard import guarded_completed_process

    # Modeled neighbors use admitted space; this real crate measures the disk.
    monkeypatch.setattr(disk_capacity, "_default_measure_free_bytes", source_admission)
    cargo = shutil.which("cargo")
    if cargo is None:
        pytest.skip("real Cargo oracle requires Cargo")
    inputs = _workspace_inputs(tmp_path)
    source = inputs["source_root"]
    # Exercise the real editable-import inventory producer, including pyc.
    # The fixture supplies a .pth declaration and active external import root;
    # it does not fabricate hashes or exclude the checkout from custody.
    editable = _ExternalFixture(tmp_path)
    bytecode = editable.imports / "module.pyc"
    location = locate_current_python_environment()
    python_images = [
        capture_image(role, Path(location[field]), preserve_path=True)
        for role, field in (
            ("selected-interpreter", "selected_executable"),
            ("base-interpreter", "base_executable"),
        )
    ]
    (source / "Cargo.toml").write_text(
        '[package]\nname="queue-workspace-oracle"\nversion="0.1.0"\nedition="2021"\n'
        '[lib]\npath="main.rs"\n[workspace]\n',
        encoding="utf-8",
    )
    script = """fn main() {
        println!("cargo:rerun-if-changed=input.txt");
        println!("cargo:rerun-if-changed=abi.txt");
        println!("cargo:rerun-if-env-changed=WITNESS_ENV");
        println!("cargo:rustc-env=WITNESS_INPUT={}", std::fs::read_to_string("input.txt").unwrap());
        println!("cargo:rustc-env=WITNESS_ABI={}", std::fs::read_to_string("abi.txt").unwrap());
        println!("cargo:rustc-env=WITNESS_ENV={}", std::env::var("WITNESS_ENV").unwrap());
    }"""
    (source / "build.rs").write_text(script, encoding="utf-8")
    (source / "input.txt").write_text("one", encoding="utf-8")
    (source / "abi.txt").write_text("abi1", encoding="utf-8")
    (source / "driver.py").write_text("# first Python driver\n", encoding="utf-8")
    program = '#[test] fn witness() { println!("WITNESS={}:{}:{}:A", env!("WITNESS_INPUT"), env!("WITNESS_ABI"), env!("WITNESS_ENV")); }\n'
    (source / "main.rs").write_text(program, encoding="utf-8")
    ambient = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith("CARGO_")
        and key not in {"RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"}
    }
    inputs["env"].update(ambient)
    inputs["env"].update(
        WITNESS_ENV="alpha",
        CARGO_INCREMENTAL="0",
        CARGO_LOG="cargo::core::compiler::fingerprint=info",
        MOLT_RUST_COMPILER_CACHE="off",
        MOLT_PROOF_SCRATCH_ROOT=str(tmp_path / "scratch"),
        # The dependency-free fixture owns its headroom, not the runtime floor.
        MOLT_DISK_GUARD_HIGH_WATER_GB="1",
    )
    inputs["command"] = [
        cargo,
        "test",
        "--offline",
        "--message-format=json",
        "--",
        "--nocapture",
    ]
    overlays = [
        source / name
        for name in ("Cargo.toml", "build.rs", "input.txt", "abi.txt", "driver.py")
    ]
    rows = []
    first = None
    retained_binary_receipts = tmp_path / "binary-receipts"
    for index, (step, expected, fresh) in enumerate(
        [
            ("cold", "one:abi1:alpha:A", False),
            ("warm", "one:abi1:alpha:A", True),
            ("python-edit", "one:abi1:alpha:A", True),
            ("rust-edit", "one:abi1:alpha:B", False),
            ("declared-file-edit", "two:abi1:alpha:B", False),
            ("abi-edit", "two:abi2:alpha:B", False),
            ("declared-env-edit", "two:abi2:beta:B", False),
        ]
    ):
        if step == "python-edit":
            (source / "driver.py").write_text(
                "# changed Python driver\n", encoding="utf-8"
            )
            (editable.imports / "module.py").write_text(
                "VALUE = 200\n", encoding="utf-8"
            )
        elif step == "rust-edit":
            (source / "main.rs").write_text(
                program.replace(":A", ":B"), encoding="utf-8"
            )
        elif step == "declared-file-edit":
            (source / "input.txt").write_text("two", encoding="utf-8")
        elif step == "abi-edit":
            (source / "abi.txt").write_text("abi2", encoding="utf-8")
        elif step == "declared-env-edit":
            inputs["env"]["WITNESS_ENV"] = "beta"
        inputs.update(
            run_id=f"oracle-{index}",
            execution_nonce_sha256=hashlib.sha256(str(index).encode()).hexdigest(),
        )
        py_compile.compile(
            str(editable.imports / "module.py"), cfile=str(bytecode), doraise=True
        )
        external_custody = editable.capture()
        editable.validate(external_custody)
        inputs["toolchains"] = {
            "python": {
                "schema": "molt.proof-python-toolchain.v3",
                "location": location,
                "process_images": python_images,
                "environment": {"external_import_custody": external_custody},
                "file_custody": editable.context.file_custody(),
            }
        }
        captured_paths = {
            row["path"] for row in inputs["toolchains"]["python"]["file_custody"]
        }
        assert str(editable.imports / "module.py") in captured_paths
        assert str(bytecode) in captured_paths
        assert any(path.endswith(".pyc") for path in captured_paths)
        _capture(inputs, overlays=overlays)
        lease = cache.acquire(**inputs)
        if step == "python-edit":
            assert lease.provenance["input_sha256"] != first.provenance["input_sha256"]
        try:
            result = guarded_completed_process(
                inputs["command"],
                prefix="MOLT_PYTEST",
                cwd=source,
                env=lease.environment,
                # A hang guard, not a latency bound: postsubmit under four
                # lanes' load passed 30 s on this crate's cold build (2026-11-29).
                timeout=300,
            )
            assert result.returncode == 0, result.stderr
            assert "WITNESS=" + expected in result.stdout
            artifacts = [
                json.loads(line)
                for line in result.stdout.splitlines()
                if line.startswith('{"reason":')
            ]
            test_image = next(
                row
                for row in artifacts
                if row.get("reason") == "compiler-artifact" and row.get("executable")
            )
            assert test_image["fresh"] is fresh, (
                f"Cargo freshness: expected {fresh!r}, observed {test_image['fresh']!r}\n"
                f"step={step}, workspace={source}, target_dir={lease.target}\n"
                f"Cargo stdout:\n{result.stdout}\nCargo stderr:\n{result.stderr}"
            )
            from tools import cargo_test_binary_runner, run_cargo_test_truth

            if step == "cold":
                assert (
                    cargo_test_binary_runner.main(
                        [
                            "--timeout-seconds",
                            "10",
                            "--receipt-dir",
                            str(retained_binary_receipts),
                            "--run-id",
                            "original-cargo-image",
                            "--",
                            test_image["executable"],
                            "--nocapture",
                        ]
                    )
                    == 0
                )
            # Original executed paths stay original; later Cargo edits must not
            # invalidate byte evidence of the previous successful execution.
            assert (
                len(
                    run_cargo_test_truth.load_binary_receipts(
                        retained_binary_receipts, expected_run_id="original-cargo-image"
                    )
                )
                == 1
            )
            if step != "cold":
                assert lease.target == first.target
                assert lease.provenance["state"] == "reused"
        finally:
            lease.close()
        terminal = _terminal_receipt(lease)
        terminal.update(command_returncode=0)
        terminal["queue_terminal"].update(
            status="passed", returncode=0, command_returncode=0
        )
        cache.record_terminal_receipt(
            result_root=inputs["result_root"],
            provenance=lease.provenance,
            terminal_receipt=terminal,
        )
        if first is None:
            first = lease
        rows.append(
            {
                "step": step,
                "fresh": fresh,
                "cargo_seconds": result.elapsed_s,
                "output": expected,
                "state": lease.provenance["state"],
            }
        )
    print("QUEUE_CARGO_WORKSPACE_ORACLE=" + json.dumps(rows, sort_keys=True))


def test_workspace_uses_actual_run_context_scratch_and_session_provenance(tmp_path):
    from molt.dx import RunContext, scratch_dir

    inputs = _workspace_inputs(tmp_path)
    source = inputs["source_root"]
    targets = []
    identities = []
    for session in ("generated-one", "generated-two", "pinned-one", "pinned-two"):
        base = {"PATH": os.environ.get("PATH", ""), "MOLT_RUST_COMPILER_CACHE": "off"}
        if session.startswith("pinned"):
            base["MOLT_SESSION_ID"] = session
        env = RunContext(source, session_prefix=session).canonical_env(
            base, create_dirs=False
        )
        env = env.updated(
            {
                "MOLT_DIFF_ROOT": str(scratch_dir(source, "diff-" + session, env)),
                "MOLT_PROOF_SCRATCH_ROOT": str(tmp_path / "scratch"),
            }
        )
        inputs.update(
            env=env,
            run_id=session,
            execution_nonce_sha256=hashlib.sha256(session.encode()).hexdigest(),
        )
        lease = cache.acquire(**inputs)
        targets.append(lease.target)
        identities.append(lease.provenance["input_sha256"])
        _finish_workspace(lease, inputs)
    assert targets[0] == targets[1]
    assert len(set(targets[1:])) == 3
    assert identities[0] != identities[1]


@pytest.mark.parametrize("changed", ["interpreter", "location"])
def test_workspace_python_selection_still_partitions_storage(tmp_path, changed):
    from tools.proof_queue_pkg.process_image_capture import capture_image

    inputs = _workspace_inputs(tmp_path)
    interpreter = inputs["source_root"] / ".venv/bin/python"
    interpreter.parent.mkdir(parents=True)
    interpreter.write_bytes(b"selected interpreter")
    interpreter.chmod(0o755)

    def capture():
        image = capture_image("selected-interpreter", interpreter)
        return {
            "python": {
                "schema": "molt.proof-python-toolchain.v3",
                "location": {"prefix": str(interpreter.parent.parent)},
                "process_images": [image],
                "file_custody": [
                    {
                        "path": image["path"],
                        "size": image["size_bytes"],
                        "sha256": image["sha256"],
                    }
                ],
            }
        }

    inputs["toolchains"] = capture()
    first = cache.acquire(**inputs)
    _finish_workspace(first, inputs)
    if changed == "interpreter":
        interpreter.write_bytes(b"replacement interpreter")
    inputs["toolchains"] = capture()
    if changed == "location":
        inputs["toolchains"]["python"]["location"]["prefix"] = str(
            tmp_path / "other-env"
        )
    inputs.update(run_id="new-python-selection", execution_nonce_sha256="b" * 64)
    second = cache.acquire(**inputs)
    try:
        assert second.target != first.target
        assert second.provenance["state"] == "cold"
    finally:
        second.close()


@pytest.mark.parametrize("domain", ["cargo-workspace", "none"])
def test_actual_guard_memory_changes_reuse_only_development_workspace(tmp_path, domain):
    from tools.memory_guard_core.process_custody import (
        _inject_guard_memory_contract_env,
    )

    inputs = _workspace_inputs(tmp_path)
    inputs["outputs"] = replace(inputs["outputs"], cache_domain=domain)
    base = {
        **inputs["env"],
        "MOLT_SESSION_ID": "proof-native-build-cargo-native-runtime",
    }
    leases = []
    selected_envs = []
    for index, limit in enumerate((4.644984245300293, 4.67650032043457)):
        env = dict(base)
        _inject_guard_memory_contract_env(
            env,
            max_rss_kb=int(limit * 1024 * 1024),
            child_rlimit_kb=int(limit * 1024 * 1024),
        )
        selected, _contract = (
            execution_environment._deterministic_execution_environment(
                env, override_names=[]
            )
        )
        selected_envs.append(selected)
        inputs.update(
            env=selected,
            run_id=f"guard-{index}",
            execution_nonce_sha256=str(index) * 64,
        )
        lease = cache.acquire(**inputs)
        leases.append(lease)
        _finish_workspace(lease, inputs)
    assert all("MOLT_BACKEND_MEMORY_AVAILABLE_GB" not in env for env in selected_envs)
    assert (
        selected_envs[0]["MOLT_BACKEND_MAX_PROCESS_RSS_GB"]
        != selected_envs[1]["MOLT_BACKEND_MAX_PROCESS_RSS_GB"]
    )
    assert leases[0].provenance["input_sha256"] != leases[1].provenance["input_sha256"]
    assert (leases[0].target == leases[1].target) is (domain == "cargo-workspace")
    assert leases[1].provenance["state"] == (
        "reused" if domain == "cargo-workspace" else "cold"
    )


@pytest.mark.parametrize(
    "name,value",
    [
        ("RUSTFLAGS", "-Ctarget-cpu=native"),
        ("CARGO_PROFILE_RELEASE_LTO", "true"),
        ("CC", "/selected-other-compiler"),
        ("MOLT_SESSION_ID", "explicit-other-session"),
        ("MOLT_LLVM_PREFIX", "/different SDK"),
        ("LLVM_CONFIG_PATH", "/different SDK/bin/llvm-config"),
        ("LLVM_SYS_221_PREFIX", "/different llvm-sys search"),
    ],
)
def test_workspace_compile_environment_and_pinned_session_still_partition(
    tmp_path, name, value
):
    inputs = _workspace_inputs(tmp_path)
    first = cache.acquire(**inputs)
    _finish_workspace(first, inputs)
    inputs["env"][name] = value
    inputs.update(run_id="changed-compilation-input", execution_nonce_sha256="b" * 64)
    second = cache.acquire(**inputs)
    try:
        assert second.target != first.target
        assert second.provenance["state"] == "cold"
    finally:
        second.close()
