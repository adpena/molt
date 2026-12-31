from __future__ import annotations
import shutil

import ast
import fnmatch
import hashlib
import json
import os
from collections.abc import Callable, Iterable, Mapping
from dataclasses import replace
from datetime import datetime, timedelta
from pathlib import Path
import re
import shlex
import subprocess
import sys
import threading
import time
import tomllib
from typing import Any
from types import SimpleNamespace

import pytest

from molt import process_model, tool_releases
from molt.cargo_execution_policy import (
    CARGO_WRAPPER_ENV_NAMES,
    PROOF_COMMAND_TIMEOUT_ENV,
    RUST_COMPILER_CACHE_ENV,
)
from molt.python_environment_identity import python_capture_authority_paths
from tools import (
    check_subprocess_guard_coverage,
    gen_proof_plan,
    proof_command_argv,
    proof_executor,
    proof_plan,
    proof_plan_cli,
    proof_receipts,
    toolchain_probe,
)
from tools.dependency_manifests import cargo_workspace_dirs
from tools.proof_queue_pkg import command_admission, supervisor_custody
from tools.proof_queue_pkg import evidence as proof_queue_evidence
from tests.executable_test_support import custody_spelling
from tests.process_guard_common import (
    HUNG_CHILD_SOURCE,
    install_module_view,
    keep_probe_commands_as_written,
    run_guarded_test_process,
)


PLAN = proof_plan.ProofPlan.load()


@pytest.mark.parametrize("scope", ["structured", "rule", "always"])
@pytest.mark.parametrize(
    "format_args",
    [
        ["--message-format", "json"],
        ["--message-format=json"],
        ["--message-format=json-render-diagnostics"],
        ["--message-format", "json,diagnostic-short"],
        ["--message-format=human,json-diagnostic-rendered-ansi"],
    ],
)
def test_clippy_json_diagnostics_cannot_bypass_warning_policy(scope, format_args):
    original = next(
        command
        for command in PLAN.commands
        if command.id == "rust.clippy.workspace-default"
    )
    argv = [*original.argv, *format_args]
    if scope == "structured":
        replacement = replace(original, data={**original.data, "argv": argv})
        plan = replace(
            PLAN,
            commands=tuple(
                replacement if command is original else command
                for command in PLAN.commands
            ),
        )
    elif scope == "always":
        plan = replace(
            PLAN,
            always={**PLAN.always, shlex.join(argv): proof_plan.LANDING_MODES},
        )
    else:
        plan = replace(
            PLAN,
            local_rules=(
                {**PLAN.local_rules[0], "gates": [shlex.join(argv)]},
                *PLAN.local_rules[1:],
            ),
        )
    assert any("Clippy JSON diagnostics bypass" in error for error in plan.validate())


@pytest.mark.parametrize(
    "suffix",
    [
        [],
        ["--message-format=human"],
        ["--message-format", "short"],
        ["--", "-W", "clippy::pedantic"],
    ],
)
def test_clippy_supported_diagnostics_and_other_lint_flags_are_preserved(suffix):
    argv = ("cargo", "clippy", "--config", 'build.warnings="deny"', *suffix)
    assert proof_plan.clippy_diagnostic_format_error(argv) is None


_LEAN_PIN = next(
    policy.data["setup_value"]
    for policy in PLAN.toolchain_policies
    if policy.name == "lean"
)


def _admit_synthetic_python(
    _policies: object, _names: tuple[str, ...], **_admission: object
) -> dict[str, dict[str, str]]:
    """Admit a synthetic command's only toolchain without probing the host."""
    return {"python": {"identity_sha256": "0" * 64}}


def test_execution_authority_covers_its_transitive_python_imports() -> None:
    """Receipt-producing and classifying consumers must invalidate together."""
    root = Path(__file__).resolve().parents[1]
    pending = [
        "tools/proof_plan.py",
        "tools/proof_executor.py",
        "tools/guarded_exec.py",
        "tools/memory_guard.py",
        "tools/gen_proof_plan.py",
        "tools/generator_io.py",
    ]
    seen: set[str] = set()
    while pending:
        relative = pending.pop()
        if relative in seen:
            continue
        seen.add(relative)
        parts = Path(relative).with_suffix("").parts
        if parts[0] == "src":
            parts = parts[1:]
        package = list(parts[:-1])
        for node in ast.walk(ast.parse((root / relative).read_bytes())):
            modules = []
            if isinstance(node, ast.Import):
                modules = [alias.name for alias in node.names]
            elif isinstance(node, ast.ImportFrom):
                base = node.module or ""
                if node.level:
                    base = ".".join(
                        package[: len(package) - node.level + 1]
                        + ([base] if base else [])
                    )
                modules = [base] + [
                    base + "." + alias.name for alias in node.names if alias.name != "*"
                ]
            for module in modules:
                if module != "molt" and not module.startswith(("tools.", "molt.")):
                    continue
                parent = root / "src" if module.startswith("molt") else root
                path = parent.joinpath(*module.split("."))
                for candidate in (path.with_suffix(".py"), path / "__init__.py"):
                    if candidate.is_file():
                        pending.append(candidate.relative_to(root).as_posix())
                        break
    assert seen <= set(PLAN.authority_inputs), sorted(seen - set(PLAN.authority_inputs))
    # Fingerprint selection belongs to core toolchain authorities. Importing a
    # CLI helper executes the facade and pulls the compiler/frontend into proofs.
    assert not any(path.startswith("src/molt/cli/") for path in seen)


def test_python_capture_source_closure_is_proof_authority(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = Path(__file__).resolve().parents[1]
    capture_paths = python_capture_authority_paths()
    monkeypatch.chdir(tmp_path)
    assert python_capture_authority_paths() == capture_paths
    assert len(capture_paths) == len(set(capture_paths))
    assert {
        root / "src/molt/__init__.py",
        root / "src/molt/_version.py",
        root / "src/sitecustomize.py",
        root / "src/molt/pytest_memory_guard_bootstrap.py",
        root / "src/molt/source_root.py",
        root / "src/molt/temporary_artifacts.py",
        root / "src/molt/file_deletion.py",
        root / "src/molt/file_locks.py",
        root / "src/molt/memory_guard_paths.py",
        root / "src/molt/process_spawn.py",
        root / "src/molt/host_process_policy.json",
        root / "pyproject.toml",
    }.issubset(capture_paths)
    for path in capture_paths:
        assert path.is_file()
        assert path.relative_to(root).as_posix() in PLAN.authority_inputs
        if path.suffix != ".py":
            continue
        for node in ast.walk(ast.parse(path.read_bytes(), filename=str(path))):
            modules: list[str] = []
            if isinstance(node, ast.Import):
                modules = [alias.name for alias in node.names]
            elif isinstance(node, ast.ImportFrom):
                module = node.module or ""
                if node.level:
                    assert node.level == 1
                    module = f"molt.{module}".rstrip(".")
                modules = [module]
                if module == "molt":
                    modules.extend(f"molt.{alias.name}" for alias in node.names)
            for module in modules:
                if module == "molt":
                    dependency = root / "src/molt/__init__.py"
                elif module.startswith("molt."):
                    dependency = root / "src" / (module.replace(".", "/") + ".py")
                else:
                    continue
                assert dependency in capture_paths, (path, dependency)


def _sealed_terminal_row(row: dict[str, Any]) -> dict[str, Any]:
    """Construct one completed queue row and seal its matching parent outcome."""
    run_id = row["run_id"]
    context = json.loads(row["receipt_context_json"])
    toolchains = context.get("toolchains")
    if isinstance(toolchains, dict):
        context["toolchain_custody"] = {
            "prelaunch": toolchains,
            "postcompletion": toolchains,
            "identical": True,
        }
    envelope = context.get("command_envelope")
    process_closure = (
        envelope.get("process_closure") if isinstance(envelope, dict) else None
    )
    if (
        sys.platform == "win32"
        and isinstance(process_closure, dict)
        and process_closure.get("descendants") == "declared-toolchains"
    ):
        platform_images = [
            {
                "path": sys.executable,
                "sha256": hashlib.sha256(sys.executable.encode()).hexdigest(),
            }
        ]
        context["platform_process_custody"] = {
            "prelaunch": platform_images,
            "postcompletion_sha256": (
                supervisor_custody._canonical_payload_sha256(platform_images)
            ),
            "identical": True,
        }
    context.update(
        {
            "run_id": run_id,
            "execution_nonce_sha256": "9" * 64,
            "queue_terminal": {
                "schema": supervisor_custody.QUEUE_TERMINAL_SCHEMA,
                "status": row["status"],
                "returncode": row["returncode"],
                "command_returncode": row["returncode"],
                "execution_error": None,
            },
        }
    )
    context["terminal_evidence_sha256"] = supervisor_custody.terminal_evidence_sha256(
        context,
        run_id=run_id,
        returncode=row["returncode"],
    )
    return {
        **row,
        "finished_at": (
            datetime.fromisoformat(row["started_at"])
            + timedelta(seconds=row["elapsed_s"])
        ).isoformat(),
        "receipt_context_json": json.dumps(context),
    }


def _classes(*paths: str) -> dict[str, bool]:
    selected = {family.name for family in PLAN.select(paths).selected}
    return {family.name: family.name in selected for family in PLAN.families}


def test_manifest_is_complete_and_single_authority() -> None:
    assert PLAN.path.name == "proof_plan.toml"
    assert len(PLAN.families) == 15
    manifest = tomllib.loads(PLAN.path.read_text(encoding="utf-8"))
    assert [family.name for family in PLAN.scheduled_families] == [
        family["name"] for family in manifest["scheduled_family"]
    ]
    assert len(PLAN.commands) >= 84
    assert len(PLAN.matrix_cells) >= 17
    assert len(PLAN.toolchain_policies) >= 15
    assert "src/molt/cargo_execution_policy.py" in PLAN.authority_inputs
    assert PLAN.executor_max_workers == 4
    assert PLAN.inventory_hash_workers == 12
    assert {policy.name: policy.max_parallel for policy in PLAN.resource_policies} == {
        "compiler-build-resource": 1,
        "formal-tools": 2,
        "network-audit": 2,
        "python-static": 1,
        "python-tests": 2,
        "repository-policy": 4,
        "repository-tests": 1,
        "scheduled-suite": 4,
        "wasm-runtime": 2,
    }
    assert all("metadata_mode" not in family.data for family in PLAN.families)
    assert all(family.data["required"] for family in PLAN.families)
    assert all(family.data["dependencies"] == [] for family in PLAN.families)
    assert all(
        family.data["admission_workflow"] == ".github/workflows/ci.yml"
        for family in PLAN.families
    )
    farm_cells = {
        command.data["cell"]
        for command in PLAN.commands
        if command.family in PLAN.farm_families()
    }
    assert farm_cells == {
        "linux-x86_64-py312-native-release-output",
        "linux-aarch64-py312-native-dev",
    }
    assert all(
        cell.data["runner"] for cell in PLAN.matrix_cells if cell.id not in farm_cells
    )
    assert len(PLAN.local_rules) >= 30
    assert not (proof_plan.ROOT / "tools" / "molt_dev_gates.toml").exists()
    assert not (proof_plan.ROOT / "tools" / "ci_changed_paths.py").exists()


def test_lean_cache_is_ignored_untracked_build_state() -> None:
    tracked = proof_plan._run_git(["ls-files", "formal/lean/.lake"])
    assert tracked.strip() == ""
    assert "formal/lean/.lake/" in (proof_plan.ROOT / ".gitignore").read_text(
        encoding="utf-8"
    )


def test_local_generator_freshness_has_one_execution_owner() -> None:
    manifest = tomllib.loads(
        (proof_plan.ROOT / "tools/generator_manifest.toml").read_text(encoding="utf-8")
    )
    covered = {
        "python " + row["check_command"]
        for row in manifest["generator"]
        if row.get("check_mode")
        and not row.get("discovery_only")
        and row.get("ci_checkable", True)
    }
    assert "python tools/generators.py check" in PLAN.always
    assert not covered.intersection(PLAN.always)
    duplicates = {
        rule["name"]: sorted(covered.intersection(rule.get("gates", ())))
        for rule in PLAN.local_rules
        if covered.intersection(rule.get("gates", ()))
    }
    assert not duplicates, duplicates


def test_generated_local_dx_projection_has_stable_command_ids() -> None:
    projection = json.loads(gen_proof_plan._json_projection(PLAN))
    assert projection["schema"] == "molt.proof-plan-projection.v8"
    assert projection["receipt_schema"] == "molt.proof-receipt.v4"
    assert projection["authority_inputs"] == list(PLAN.authority_inputs)
    assert "authority_sha256" not in projection
    assert projection["toolchain_policies"] == [
        policy.data for policy in PLAN.toolchain_policies
    ]
    assert projection["pinned_assets"] == list(PLAN.pinned_assets.values())
    assert projection["cargo_execution_policy"]["timeout_seconds_by_class"] == {
        "cold": 1200,
        "cross-check": 240,
        "integration": 600,
        "suite": 1800,
        "shipping": 9000,
        "warm": 300,
    }
    assert projection["cargo_execution_policy"]["measurement_job_id"] == 89_813_773_652
    assert (
        projection["cargo_execution_policy"]["owning_proof_timeout_environment"]
        == PROOF_COMMAND_TIMEOUT_ENV
    )
    assert projection["cargo_environment_policy"] == {
        "wrapper_environment_names": [
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "CARGO_BUILD_RUSTC_WRAPPER",
            "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
        ],
        "incident_run_id": 30_211_145_633,
        "incident_job_id": 89_817_499_999,
        "incident_commit": "20b046b79bd4ca64a8c859f737f6e330377bcc4e",
        "incident_command": "cargo metadata --locked --format-version 1",
    }
    assert projection["executor"]["max_workers"] == 4
    assert projection["executor"]["inventory_hash_workers"] == 12
    assert projection["executor"]["resource_policies"] == [
        {"name": policy.name, "max_parallel": policy.max_parallel}
        for policy in PLAN.resource_policies
    ]
    assert projection["scheduled_families"] == [
        family.data for family in PLAN.scheduled_families
    ]
    timeout_envelopes = projection["executor"]["github_job_timeout_envelopes"]
    scheduled_envelopes = projection["executor"]["scheduled_job_timeout_envelopes"]
    # Projections follow the canonical topology. Exact scheduling arithmetic is
    # covered by the synthetic dependency/resource tests, not a second copy of
    # every production command's aggregate timeout here.
    for families, projected_envelopes in (
        (
            tuple(
                family
                for family in PLAN.families
                if family.data["executor"] == "github-job"
            ),
            timeout_envelopes,
        ),
        (PLAN.scheduled_families, scheduled_envelopes),
    ):
        assert set(projected_envelopes) == {family.name for family in families}
        for family in families:
            envelope = PLAN.timeout_envelope(family.name)
            budget = int(family.data["timeout_minutes"]) * 60
            # A farm family has no GitHub job and so no setup reserve.
            reserve = int(family.data.get("job_reserve_seconds", 0))
            assert projected_envelopes[family.name] == {
                "budget_seconds": budget,
                "projected_makespan_seconds": envelope.projected_makespan_seconds,
                "critical_path_seconds": envelope.critical_path_seconds,
                "resource_capacity_floor_seconds": envelope.resource_capacity_floor_seconds,
                "job_reserve_seconds": reserve,
                "required_job_seconds": envelope.projected_makespan_seconds + reserve,
                "headroom_seconds": budget
                - envelope.projected_makespan_seconds
                - reserve,
            }
    matrix_envelopes = projection["executor"]["github_matrix_timeout_envelopes"]
    matrix_families = tuple(
        family for family in PLAN.families if family.data["executor"] == "github-matrix"
    )
    assert set(matrix_envelopes) == {family.name for family in matrix_families}
    for family in matrix_families:
        budget = int(family.data["timeout_minutes"]) * 60
        assert set(matrix_envelopes[family.name]) == set(PLAN.family_cells(family.name))
        for cell, projected in matrix_envelopes[family.name].items():
            envelope = PLAN.timeout_envelope(family.name, matrix_cell=cell)
            assert projected["budget_seconds"] == budget
            assert (
                projected["projected_makespan_seconds"]
                == envelope.projected_makespan_seconds
            )
            reserve = int(family.data["job_reserve_seconds"])
            assert projected["job_reserve_seconds"] == reserve
            assert projected["required_job_seconds"] == (
                envelope.projected_makespan_seconds + reserve
            )
            assert projected["headroom_seconds"] == (
                budget - envelope.projected_makespan_seconds - reserve
            )
            assert projected["headroom_seconds"] >= 0
    local = projection["local"]
    assert local["commands"]["local.always.0"] == next(iter(PLAN.always))
    first = PLAN.local_rules[0]
    projected = next(rule for rule in local["rules"] if rule["name"] == first["name"])
    assert projected["command_ids"] == [
        f"local.{first['name']}.{index}" for index, _ in enumerate(first["gates"])
    ] + ([f"local.{first['name']}.pytest"] if first.get("pytest") else []) + [
        f"local.{first['name']}.pytest-select-{index}"
        for index, _ in enumerate(first.get("pytest_select", []))
    ]
    # Landing pytest sizes its workers per host (-n auto); no count is projected.
    assert "pytest_workers" not in local


def test_local_gate_binding_keeps_raw_prerequisite_and_projection_identity() -> None:
    from tools import driver_errors, molt_dev, molt_dev_policy

    upstream = "a" * 40
    raw = "echo {integration_upstream_commit}..HEAD"
    cfg = molt_dev_policy.GateConfig.parse(
        "always = " + json.dumps([raw]) + "\n", "selected fixture"
    )
    commands, matched = cfg.select(["feature.rs"])
    bound = proof_plan.bind_local_gate_command(
        commands[0].command, upstream_commit=upstream
    )
    assert bound == f"echo {upstream}..HEAD"
    assert [gate.command for gate in commands] == [raw]
    assert cfg.prerequisites == {
        "local.always.0": proof_plan.LocalGateDeclaration(
            raw, (), proof_plan.CargoTargetAccess.NONE
        )
    }
    selected, _ = cfg.select(["feature.rs"], extra=[raw])
    prepared = cfg.prepare(
        selected,
        baseline={},
        prepare_python=lambda env, needed: molt_dev.prepare_gate_environment(
            cfg.root, env, requires_python=needed
        ),
    )
    assert prepared.fingerprints == {}
    with pytest.raises(
        driver_errors.DriverError, match="lack declared prerequisite custody"
    ):
        cfg.select(["feature.rs"], extra=[bound])
    literal = ("python", "-m", "pytest", "tests/test_proof_plan.py")
    assert (
        proof_plan.bind_local_gate_command(literal, upstream_commit=upstream) is literal
    )
    # A local gate measures from the captured upstream, never a moving ref.
    with pytest.raises(ValueError, match="names a ref"):
        proof_plan.bind_local_gate_command("echo origin/main", upstream_commit=upstream)


@pytest.mark.parametrize(
    "command",
    [
        "echo {integration_upstream_ref}",
        "echo {other_upstream}",
        "echo {proof_source_commit}",
        "echo {integration_upstream_commit",
        "echo {{integration_upstream_commit}}",
        "echo --base={integration_upstream_commit}",
        "echo prefix{integration_upstream_commit}",
        "echo {integration_upstream_commit}..other",
    ],
)
def test_local_gate_binding_has_a_closed_template_contract(command) -> None:
    from tools import driver_errors, molt_dev_policy

    with pytest.raises(ValueError, match="placeholder"):
        proof_plan.local_gate_commands(
            {"always": [command]},
            memory_units=proof_plan.PytestMemoryUnits((), root=proof_plan.ROOT),
        )
    with pytest.raises(driver_errors.DriverError, match="placeholder"):
        molt_dev_policy.GateConfig.parse(
            "always = " + json.dumps([command]), "invalid fixture"
        )


@pytest.mark.parametrize("scope", ["always", "rule"])
def test_proof_plan_validation_rejects_unknown_local_bindings(scope) -> None:
    command = "echo {integration_upstream_ref}"
    plan = (
        replace(PLAN, always={command: proof_plan.LANDING_MODES})
        if scope == "always"
        else replace(
            PLAN,
            local_rules=(
                {**PLAN.local_rules[0], "gates": [command]},
                *PLAN.local_rules[1:],
            ),
        )
    )
    assert any("unknown local gate placeholder" in error for error in plan.validate())


@pytest.mark.parametrize("upstream", ["origin/main", "HEAD", "a997561d", "A" * 40])
def test_local_gate_binding_requires_a_canonical_full_commit(upstream) -> None:
    with pytest.raises(ValueError, match="integration gate upstream must be lowercase"):
        proof_plan.bind_local_gate_command(
            "echo {integration_upstream_commit}", upstream_commit=upstream
        )


@pytest.mark.parametrize(
    "target,message",
    [
        ("-k fast", "must be a tests/ path"),
        ("src/molt/dx.py", "must be a tests/ path"),
        ("tests/../src/molt/dx.py", "must be a tests/ path"),
        ("tests/no_such_test_file.py", "does not exist"),
    ],
)
def test_local_pytest_targets_are_existing_test_paths(target, message) -> None:
    first, *rest = PLAN.local_rules
    invalid = {**first, "pytest": [target]}
    errors = replace(PLAN, local_rules=(invalid, *rest)).validate()
    assert any(message in error and target in error for error in errors), errors


def test_local_pytest_targets_project_one_command_per_rule() -> None:
    rule = next(rule for rule in PLAN.local_rules if rule.get("pytest"))
    commands = proof_plan.local_gate_commands(
        {"rule": [rule]},
        memory_units=proof_plan.PytestMemoryUnits((), root=proof_plan.ROOT),
    )
    declaration = commands[f"local.{rule['name']}.pytest"]
    command, tools = declaration.command, declaration.toolchains
    assert shlex.split(command) == [
        "python",
        "-m",
        "pytest",
        "-q",
        "-n",
        "auto",
        "--molt-worker-memory-gb=2.5",
        *rule["pytest"],
    ]
    assert tools == tuple(rule["toolchains"])


@pytest.mark.parametrize(
    "entry,message",
    [
        ({"k": "a", "m": "b", "targets": ["tests/test_proof_plan.py"]}, "exactly one"),
        ({"x": "a", "targets": ["tests/test_proof_plan.py"]}, "exactly one"),
        ({"k": "a", "n": "4", "targets": ["tests/test_proof_plan.py"]}, "exactly one"),
        (
            {
                "k": "a",
                "targets": ["tests/test_proof_plan.py"],
                "toolchains": ["python"],
                "typo": True,
            },
            "exactly one",
        ),
        (
            {"all": False, "targets": ["tests/test_proof_plan.py"]},
            "literal boolean true",
        ),
        ({"all": 1, "targets": ["tests/test_proof_plan.py"]}, "literal boolean true"),
        (
            {"all": "true", "targets": ["tests/test_proof_plan.py"]},
            "literal boolean true",
        ),
        (
            {"all": None, "targets": ["tests/test_proof_plan.py"]},
            "literal boolean true",
        ),
        (
            {"all": True, "k": "a", "targets": ["tests/test_proof_plan.py"]},
            "exactly one",
        ),
        (
            {"all": True, "m": "slow", "targets": ["tests/test_proof_plan.py"]},
            "exactly one",
        ),
        (
            {"all": True, "typo": True, "targets": ["tests/test_proof_plan.py"]},
            "exactly one",
        ),
        ({"all": True, "targets": []}, "non-empty"),
        ({"k": "selected", "targets": []}, "non-empty"),
        ({"m": "slow", "targets": []}, "non-empty"),
        ({"all": True}, "must be a list of test paths"),
        ({"k": " ", "targets": ["tests/test_proof_plan.py"]}, "non-empty"),
        ({"m": "slow", "targets": ["-n 4"]}, "must be a tests/ path"),
        ({"m": "slow"}, "must be a list of test paths"),
    ],
)
def test_local_pytest_selections_name_one_selection_and_tests(entry, message) -> None:
    first, *rest = PLAN.local_rules
    invalid = {**first, "pytest_select": [entry]}
    errors = replace(PLAN, local_rules=(invalid, *rest)).validate()
    assert any(message in error and "pytest_select[0]" in error for error in errors), (
        errors
    )


def test_local_pytest_selections_size_workers_per_host() -> None:
    rule = next(rule for rule in PLAN.local_rules if rule.get("pytest_select"))
    commands = proof_plan.local_gate_commands(
        {"rule": [rule]},
        memory_units=proof_plan.PytestMemoryUnits((), root=proof_plan.ROOT),
    )
    for index, entry in enumerate(rule["pytest_select"]):
        (key,) = set(entry) - {"targets", "toolchains", "cargo_target_access"}
        selected = [] if key == "all" else [f"-{key}", entry[key]]
        declaration = commands[f"local.{rule['name']}.pytest-select-{index}"]
        command, tools = declaration.command, declaration.toolchains
        assert shlex.split(command) == [
            "python",
            "-m",
            "pytest",
            "-q",
            "-n",
            "auto",
            "--molt-worker-memory-gb=2.5",
            *selected,
            *entry["targets"],
        ]
        assert tools == tuple(entry.get("toolchains", rule["toolchains"]))


@pytest.mark.parametrize(
    "toolchains,message",
    [
        ([], "non-empty list"),
        ("python", "non-empty list"),
        ([""], "non-empty list"),
        ([" "], "non-empty list"),
        (["python", 1], "non-empty list"),
        (["python", "python"], "unique"),
        (["not-a-declared-toolchain"], "unknown toolchains"),
    ],
)
def test_local_pytest_selector_prerequisites_are_closed(toolchains, message) -> None:
    first, *rest = PLAN.local_rules
    invalid = {
        **first,
        "pytest_select": [
            {
                "k": "selected",
                "targets": ["tests/test_proof_plan.py"],
                "toolchains": toolchains,
            }
        ],
    }
    errors = replace(PLAN, local_rules=(invalid, *rest)).validate()
    assert any("pytest_select[0]" in error and message in error for error in errors)


def test_local_selector_projection_preserves_command_and_owned_prerequisites() -> None:
    rule = {
        "name": "fixture",
        "toolchains": ["python", "cargo"],
        "gates": ["cargo check"],
        "pytest_select": [
            {
                "k": "pure",
                "targets": ["tests/test_proof_plan.py"],
                "toolchains": ["python"],
            },
            {"m": "compiled", "targets": ["tests/test_proof_plan.py"]},
        ],
    }
    commands = proof_plan.local_gate_commands(
        {"rule": [rule]},
        memory_units=proof_plan.PytestMemoryUnits((), root=proof_plan.ROOT),
    )
    assert commands["local.fixture.0"] == proof_plan.LocalGateDeclaration(
        "cargo check", ("python", "cargo"), proof_plan.CargoTargetAccess.SHARED
    )
    prefix = "python -m pytest -q -n auto --molt-worker-memory-gb=2.5"
    assert commands["local.fixture.pytest-select-0"] == proof_plan.LocalGateDeclaration(
        prefix + " -k pure tests/test_proof_plan.py",
        ("python",),
        proof_plan.CargoTargetAccess.NONE,
    )
    assert commands["local.fixture.pytest-select-1"] == proof_plan.LocalGateDeclaration(
        prefix + " -m compiled tests/test_proof_plan.py",
        ("python", "cargo"),
        proof_plan.CargoTargetAccess.SHARED,
    )


def _rule_only(config, rule):
    """One local rule's own selection: no always gates, no dependency graph.

    The graph is a separate selection source; tests/tools/
    test_test_dependency_graph.py proves that the full selection keeps every
    test and cohort each rule selects on its own.
    """
    return replace(config, rules=[rule], always={}, dependency_graph=None)


def test_explicit_unfiltered_pytest_cohort_keeps_full_scope_and_cargo_custody():
    from tools import molt_dev_policy

    target = "tests/test_proof_plan.py"
    rule = {
        "name": "unfiltered",
        "globs": [target],
        "gates": [],
        "pytest": [],
        "toolchains": ["python"],
        "pytest_select": [
            {"all": True, "targets": [target], "toolchains": ["python", "uv", "cargo"]}
        ],
    }
    assert (
        proof_plan.local_pytest_select_errors(
            rule["name"],
            rule["pytest_select"],
            toolchain_names={policy.name for policy in PLAN.toolchain_policies},
        )
        == []
    )
    (selection,) = proof_plan.local_pytest_selections(rule)
    assert selection.select == ()
    assert selection.targets == (target,)
    assert selection.toolchains == ("python", "uv", "cargo")
    declaration = proof_plan.local_gate_commands(
        {"rule": [rule]},
        memory_units=proof_plan.PytestMemoryUnits((), root=proof_plan.ROOT),
    )["local.unfiltered.pytest-select-0"]
    command, declared = declaration.command, declaration.toolchains
    assert shlex.split(command) == [
        "python",
        "-m",
        "pytest",
        "-q",
        "-n",
        "auto",
        "--molt-worker-memory-gb=2.5",
        target,
    ]
    assert declared == selection.toolchains
    assert {"python", "uv", "cargo", "rustc", "git"} <= set(
        PLAN.toolchain_closure(declared)
    )
    # The committed driver consumes the same resolved cohort without a new executor.
    gates, _matched = molt_dev_policy.GateConfig.load(PLAN.path).select([target])
    (gate,) = [
        gate
        for gate in gates
        if isinstance(gate.command, tuple) and target in gate.command
    ]
    # A changed test is its own direct reader: its rule cohort runs in the
    # lane's try run (HF-701), with the rule's own unfiltered scope.
    assert gate.pytest and gate.precheck
    assert gate.command[-1] == target
    assert "-k" not in gate.command and "-m" not in gate.command[3:]
    assert gate.toolchains == declared


def test_empty_ordinary_pytest_rule_remains_noop():
    rule = {"name": "no-tests", "gates": [], "pytest": [], "toolchains": ["python"]}
    assert proof_plan.local_pytest_target_errors("no-tests", []) == []
    assert (
        proof_plan.local_gate_commands(
            {"rule": [rule]},
            memory_units=proof_plan.PytestMemoryUnits((), root=proof_plan.ROOT),
        )
        == {}
    )


def test_local_pytest_units_preserve_path_and_node_ownership_boundaries(
    tmp_path, monkeypatch
) -> None:
    (tmp_path / "tests/light").mkdir(parents=True)
    for name in ("nodes.py", "sibling.py", "partial.py", "light/child.py"):
        (tmp_path / "tests" / name).touch()
    nodes = "tests/nodes.py"
    special_case = "tests/nodes.py::test_special[x::y & 'quotes' {value} [nested]]"
    commands = [
        {"pytest": [target], "pytest_worker_memory_gb": unit}
        for target, unit in (
            ("tests/light", 0.5),
            (nodes, 0.75),
            (f"{nodes}::Case::test_heavy", 6.25),
            (special_case, 4.0),
            ("tests/sibling.py", 1.0),
            ("tests/sibling.py", 0.5),
            ("tests/partial.py::test_one", 0.5),
        )
    ]
    units = proof_plan.PytestMemoryUnits(iter(commands), root=tmp_path)
    cases = [
        (["tests/light/child.py::test_one"], 0.5),
        (["tests/lightly/child.py"], 2.5),
        (["tests/nodes.py::Case::test_heavy[param::with brackets[]]"], 6.25),
        (["tests/nodes.py::Case::test_heavy_sibling"], 0.75),
        (["tests/nodes.py::test_special[x::y & 'quotes' {value} [nested]]"], 4),
        (["tests/nodes.py::test_special[another]"], 0.75),
        (["tests/nodes.py"], 6.25),
        (["tests/nodes.py::Case"], 6.25),
        (["tests/nodes.py::case::test_heavy"], 0.75),
        (["tests/NODES.py::Case::test_heavy"], 2.5),
        (["tests/sibling.py"], 1),
        (["tests/sibling.py.extra"], 2.5),
        (["tests/partial.py::test_one"], 0.5),
        (["tests/partial.py"], 2.5),
        (["tests/light", "tests/unowned.py"], 2.5),
        (["tests"], 6.25),
    ]
    # The index owns its derived observation; queries never rescan the rows.
    commands.clear()

    def unexpected_probe(*_args, **_kwargs):
        pytest.fail("an indexed memory/overlap query probed the filesystem")

    light = "tests/light/child.py::test_one"
    child = "tests/nodes.py::Case::test_light"
    parameter = "tests/nodes.py::test_special[x::y / & 'quotes' {value} [nested]]"
    with monkeypatch.context() as patch:
        patch.setattr(proof_plan.os, "listdir", unexpected_probe)
        patch.setattr(Path, "stat", unexpected_probe)
        patch.setattr(Path, "lstat", unexpected_probe)
        for targets, expected in cases:
            assert units.memory_gb(iter(targets)) == expected
        heavy = "--molt-skip-selection=tests/nodes.py::Case::test_heavy"
        special = "--molt-skip-selection=tests/nodes.py::test_special"
        for select, expected in (
            ((heavy,), 4.0),
            ((heavy, special), 0.75),
            ((heavy + "[one]",), 6.25),
            ((heavy.replace("tests/", "./tests/"),), 6.25),
            (("-k", "not test_heavy"), 6.25),
        ):
            argv = proof_plan.local_pytest_argv([nodes], select, memory_units=units)
            assert argv[6:] == (f"--molt-worker-memory-gb={expected}", *select, nodes)
        # Ancestor requests keep all overlapping literal children in the same
        # collection, even when the ancestor appears after a requested child.
        for requests, expected in (
            ((light, child), ((light,), (child,))),
            (
                (child, "tests/nodes.py", light, parameter),
                ((child, "tests/nodes.py", parameter), (light,)),
            ),
            (("tests", child, light, parameter), (("tests", child, light, parameter),)),
            ((child, parameter), ((child,), (parameter,))),
            ((), ()),
        ):
            assert units.overlapping_requests(iter(requests)) == expected


def test_pytest_memory_units_read_the_declared_unit_and_targets(tmp_path) -> None:
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/heavy.py").touch()
    (tmp_path / "tests/build.py").touch()
    # A row declares its worker unit and targets as data (HF-179), so neither a
    # spelled option nor a separate option value can become a target: the
    # review's `--molt-worker-memory-gb 3 tests/x.py` grew a `3` node.
    units = proof_plan.PytestMemoryUnits(
        [
            {
                "argv": ["python", "-m", "pytest", "--deselect", "tests/light.py::t"],
                "pytest": ["tests/heavy.py"],
                "pytest_worker_memory_gb": 6.0,
                "toolchains": ["python"],
            },
            {
                "argv": ["python", "-m", "pytest"],
                "pytest": ["tests/build.py"],
                "toolchains": ["python", "cargo"],
                "pytest_worker_memory_gb": 1.75,
            },
        ],
        root=tmp_path,
    )
    assert units.memory_gb(["tests/build.py"], build_floor_gb=8) == 8
    default = proof_plan.host_capacity.DEFAULT_PYTEST_WORKER_MEMORY_GB
    assert default not in {3, 6}
    assert units.memory_gb(["tests/heavy.py"]) == 6
    assert units.memory_gb(["tests/heavy.py::test_one"], build_floor_gb=8) == 6
    assert units.memory_gb(["tests/unowned.py"], build_floor_gb=8) == 8
    assert units.memory_gb(["tests"], build_floor_gb=8) == 8
    for target in ("tests/light.py::t", "3"):
        assert units.memory_gb([target]) == default, target


@pytest.mark.parametrize(
    "data,message",
    [
        (
            {"argv": ["python", "-m", "pytest", "--molt-worker-memory-gb", "3"]},
            "declare the worker unit as pytest_worker_memory_gb",
        ),
        (
            {"argv": ["python", "-m", "pytest", "--molt-worker-memory-gb=3"]},
            "declare the worker unit as pytest_worker_memory_gb",
        ),
        (
            {"argv": ["python", "-m", "pytest"], "pytest_worker_memory_gb": 1.0},
            "requires pytest targets",
        ),
        (
            {
                "argv": ["python", "-m", "pytest"],
                "pytest": ["tests/test_proof_plan.py"],
                "pytest_worker_memory_gb": True,
            },
            "positive finite byte count",
        ),
        (
            {"argv": ["python", "-m", "pytest"], "pytest": ["tests/no_such_test.py"]},
            "pytest target does not exist",
        ),
        (
            {"argv": ["python", "-m", "pytest"], "pytest": ["tests/tools::test_x"]},
            "node id must name a file",
        ),
        (
            {"argv": ["python", "-m", "pytest"], "pytest": ["@tests/args.txt"]},
            "non-empty list of test paths",
        ),
        (
            {
                "argv": ["python", "-m", "pytest"],
                "pytest": ["tests/test_proof_plan.py"],
                "pytest_observed_inputs": 1,
            },
            "pytest_observed_inputs requires a boolean and whole Python test files",
        ),
        (
            {
                "argv": ["python", "-m", "pytest"],
                "pytest": ["tests/test_proof_plan.py::test_one"],
                "pytest_observed_inputs": True,
            },
            "pytest_observed_inputs requires a boolean and whole Python test files",
        ),
        (
            {
                "argv": ["python", "-m", "pytest"],
                "pytest": ["tests/test_proof_plan.py", "tests/test_proof_plan.py"],
            },
            "targets must be unique",
        ),
    ],
)
def test_pytest_declarations_are_checked_without_pytest(data, message) -> None:
    errors = proof_plan.pytest_declaration_errors("row", data, root=proof_plan.ROOT)
    assert any(message in error for error in errors), errors
    with pytest.raises(ValueError, match=re.escape(message)):
        proof_plan.PytestMemoryUnits([data], root=proof_plan.ROOT)


@pytest.mark.parametrize(
    "spelling,names",
    [
        ("tests//test_x.py", "tests/test_x.py"),
        ("./tests/test_x.py", None),
        ("tests/./test_x.py", "tests/test_x.py"),
        ("tests/sub/../test_x.py", "tests/test_x.py"),
        ("tests/sub/", None),
        ("TESTS/test_x.py", "tests/test_x.py"),
        ("tests/TEST_X.py", "tests/test_x.py"),
        ("tests\\test_x.py", None),
        ("tests/test_x.py::", None),
    ],
)
def test_pytest_targets_have_one_canonical_spelling(
    tmp_path, spelling: str, names: str | None
) -> None:
    # Review v4, finding 2. CI selection, focused admission and the ownership
    # gate compare declared targets as text. The oracle is CI selection: each
    # canonical target selects its owner when the test it names changes, and
    # most other spellings of that test (a case-insensitive file system accepts
    # another case too) select nothing. CI selection forgives `./` and a
    # trailing slash, but admission and the ownership gate do not, so
    # validation refuses every other spelling, on every host.
    (tmp_path / "tests" / "sub").mkdir(parents=True)
    (tmp_path / "tests" / "test_x.py").write_text(
        "def test_x():\n    pass\n", encoding="utf-8"
    )
    (tmp_path / "tests" / "sub" / "test_y.py").write_text(
        "def test_y():\n    pass\n", encoding="utf-8"
    )

    def selects(target: str, changed: str) -> bool:
        family = proof_plan.ProofFamily("owner", {"inputs": [], "dependencies": []})
        row = proof_plan.ProofCommand(
            "row",
            {"family": "owner", "argv": ["python", "-m", "pytest"], "pytest": [target]},
        )
        proof_plan._resolve_ci_command_test_inputs((family,), (row,))
        return any(proof_plan._matches(changed, pattern) for pattern in family.inputs)

    canonical = {
        "tests/test_x.py": "tests/test_x.py",
        "tests/sub": "tests/sub/test_y.py",
        "tests/test_x.py::test_x": "tests/test_x.py",
    }
    for target, changed in canonical.items():
        data = {"pytest": [target]}
        assert proof_plan.pytest_declaration_errors("row", data, root=tmp_path) == []
        assert selects(target, changed), target
    assert (
        proof_plan.local_pytest_target_errors(
            "rule", ["tests/test_x.py", "tests/test_x.py::test_x"], root=tmp_path
        )
        == []
    )
    if names is not None:
        assert not selects(spelling, names)
    errors = proof_plan.pytest_declaration_errors(
        "row", {"pytest": [spelling]}, root=tmp_path
    )
    assert errors, spelling
    with pytest.raises(ValueError, match="pytest target"):
        proof_plan.PytestMemoryUnits(
            [{"pytest": [spelling], "pytest_worker_memory_gb": 0.5}], root=tmp_path
        )
    if not spelling.endswith("/") and spelling.startswith("tests/"):
        assert proof_plan.local_pytest_target_errors(
            "rule", [spelling], root=tmp_path
        ), spelling


@pytest.mark.parametrize("directory", [False, True])
def test_pytest_admission_rejects_linked_source_entries(tmp_path, directory) -> None:
    root = tmp_path / "source"
    (root / "tests").mkdir(parents=True)
    source = root / "tests" / ("real" if directory else "real.py")
    if directory:
        source.mkdir()
        (source / "test_one.py").touch()
    else:
        source.touch()
    link = root / "tests" / ("alias" if directory else "alias.py")
    checkout = tmp_path / "checkout"
    try:
        link.symlink_to(source, target_is_directory=directory)
        checkout.symlink_to(root, target_is_directory=True)
    except OSError as error:
        pytest.skip(f"host cannot create the required symlink witness: {error}")
    target = "tests/alias/test_one.py::test_one" if directory else "tests/alias.py"
    data = {"pytest": [target], "pytest_worker_memory_gb": 0.5}
    real = "tests/real/test_one.py::test_one" if directory else "tests/real.py"
    valid = {"pytest": [real], "pytest_worker_memory_gb": 0.5}
    for selected_root in (root, checkout):
        # A symlink above the repository boundary is a valid way to reach it;
        # aliases inside that boundary must still be refused.
        assert not proof_plan.pytest_declaration_errors(
            "row", valid, root=selected_root
        )
        assert not proof_plan.local_pytest_target_errors(
            "rule", [real], root=selected_root
        )
        assert (
            proof_plan.PytestMemoryUnits([valid], root=selected_root).memory_gb([real])
            == 0.5
        )
        assert proof_plan.pytest_declaration_errors("row", data, root=selected_root)
        assert proof_plan.local_pytest_target_errors(
            "rule", [target], root=selected_root
        )
        with pytest.raises(ValueError, match="pytest target"):
            proof_plan.PytestMemoryUnits([data], root=selected_root)


def test_a_plan_pytest_row_executes_its_declared_targets() -> None:
    row = proof_plan.ProofCommand(
        "row",
        {
            "argv": ["python", "-m", "pytest", "-q"],
            "pytest": ["tests/a.py", "tests/b.py::test_x"],
            "pytest_worker_memory_gb": 0.75,
        },
    )
    assert row.argv == (
        "python",
        "-m",
        "pytest",
        "-q",
        "--molt-worker-memory-gb=0.75",
        "tests/a.py",
        "tests/b.py::test_x",
    )
    assert row.pytest_targets == ("tests/a.py", "tests/b.py::test_x")


def test_local_pytest_cohort_keeps_literal_selection_and_parameter_argv(
    tmp_path,
) -> None:
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/nodes.py").touch()
    target = "tests/nodes.py::test_literal[x::y & 'quotes' {value} [nested]]"
    units = proof_plan.PytestMemoryUnits(
        [{"pytest": ["tests/nodes.py"], "pytest_worker_memory_gb": 4.0}],
        root=tmp_path,
    )
    argv = proof_plan.local_pytest_argv(
        iter([target]), ("-k", "literal or 'other'"), memory_units=units
    )
    assert argv == (
        "python",
        "-m",
        "pytest",
        "-q",
        "-n",
        "auto",
        "--molt-worker-memory-gb=4.0",
        "-k",
        "literal or 'other'",
        target,
    )
    projected = proof_plan.local_gate_commands(
        {"rule": [{"name": "literal", "gates": [], "pytest": [target]}]},
        memory_units=units,
    )
    assert shlex.split(projected["local.literal.pytest"].command)[-1] == target
    assert proof_plan.bind_local_gate_command(argv, upstream_commit="a" * 40) is argv


def test_local_pytest_unit_projection_does_not_round_down_its_envelope(
    tmp_path,
) -> None:
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/precise.py").touch()
    units = proof_plan.PytestMemoryUnits(
        [{"pytest": ["tests/precise.py"], "pytest_worker_memory_gb": 1.0000004}],
        root=tmp_path,
    )
    argv = proof_plan.local_pytest_argv(["tests/precise.py"], memory_units=units)
    assert "--molt-worker-memory-gb=1.0000004" in argv


@pytest.mark.parametrize(
    "field,value",
    [
        ("require_fresh_toolchain", True),
        ("toolchians", ["cargo"]),
        ("gate", ["cargo test"]),
    ],
)
def test_local_rule_schema_rejects_unconsumed_fields(field, value) -> None:
    from tools import driver_errors, molt_dev_policy

    first, *rest = PLAN.local_rules
    invalid = {**first, field: value}
    errors = replace(PLAN, local_rules=(invalid, *rest)).validate()
    assert any(
        "unknown local rule fields" in error and field in error for error in errors
    )
    source = (
        '[[rule]]\nname="native"\nglobs=["*.rs"]\ngates=["cargo test"]\ntoolchains=["cargo"]\n'
        + field
        + " = "
        + json.dumps(value)
        + "\n"
    )
    with pytest.raises(
        driver_errors.DriverError, match="unknown local rule fields.*" + field
    ):
        molt_dev_policy.GateConfig.parse(source, "unconsumed policy fixture")


def test_every_cargo_fuzz_workspace_has_a_build_check() -> None:
    """No other command compiles a fuzz workspace, so its targets broke unseen (HF-319)."""
    fuzz_workspaces = set()
    for directory in cargo_workspace_dirs(proof_plan.ROOT):
        manifest = tomllib.loads(
            (proof_plan.ROOT / directory / "Cargo.toml").read_text(encoding="utf-8")
        )
        if manifest.get("package", {}).get("metadata", {}).get("cargo-fuzz") is True:
            fuzz_workspaces.add(directory.as_posix())
    assert {"fuzz", "runtime/molt-backend/fuzz", "runtime/molt-runtime/fuzz"} <= (
        fuzz_workspaces
    )
    checks = {
        command.argv[5].removesuffix("/Cargo.toml"): command
        for command in PLAN.commands
        if command.argv[:5]
        == ("cargo", "check", "--locked", "--bins", "--manifest-path")
    }
    assert set(checks) == fuzz_workspaces
    for workspace, command in checks.items():
        assert command.family == "rust"
        assert "pre-push" in command.data["tiers"]
        assert "c++" in proof_plan.cargo_native_units(command.data)["target"]
        changed = PLAN.select([f"{workspace}/fuzz_targets/new_target.rs"])
        assert "rust" in {family.name for family in changed.selected}, workspace


def test_compiler_runtime_partition_preserves_disjoint_test_and_tool_ownership() -> (
    None
):
    commands = {command.id: command for command in PLAN.commands}
    core = commands["rust.test.ir-wasm-runtime-authorities"]
    complement = commands["rust.test.compiler-authorities"]
    assert "memory_budget::" in core.argv[core.argv.index("--") + 1 :]

    def test_packages(command: proof_plan.ProofCommand) -> set[str]:
        argv = command.argv
        return {argv[index + 1] for index, arg in enumerate(argv[:-1]) if arg == "-p"}

    assert test_packages(core)
    assert not test_packages(core) & test_packages(complement)
    assert "molt-wasm-facts" in test_packages(complement)
    assert "molt-host-process" in test_packages(complement)
    assert "molt-wasm-facts/host-tool" in complement.argv[
        complement.argv.index("--features") + 1
    ].split(",")
    assert core.dependencies == complement.dependencies == ()
    # Text storage moved to the object-model crate. Its whole library is owned
    # by the compiler cohort; a runtime-cohort filter would select no test.
    assert "molt-lang-obj-model" in test_packages(complement)
    assert "--lib" in complement.argv
    assert "regex::" in core.argv[core.argv.index("--") + 1 :]
    assert "text_storage::" not in core.argv[core.argv.index("--") + 1 :]
    assert set(core.toolchains) == {"rustc", "cargo", "node", "wasm-ld"}
    assert proof_plan.cargo_native_units(core.data) == {"target": ["c"]}
    assert "seq_snapshot_bridge::" in core.argv[core.argv.index("--") + 1 :]
    assert "--lib" in core.argv
    assert [
        core.argv[index + 1]
        for index, arg in enumerate(core.argv[:-1])
        if arg == "--test"
    ] == ["ownership_memory_contracts", "test_builtins"]
    assert "--bins" not in core.argv
    assert "--include-ignored" not in core.argv
    assert {
        complement.argv[index + 1]
        for index, arg in enumerate(complement.argv[:-1])
        if arg == "--test"
    } == {
        "generated_artifact_custody",
        "image_program",
        "ir_contract_validation",
        "generated_object_abi_link",
        "native_artifact_facts",
        "native_batch_worker_spawn",
        "daemon_server",
        "integration",
        "basic",
        "native_extern_linkage",
        "wasm_link_facts_cli",
        "host_diagnostics",
        # The cpython-abi loader target (HF-565), whose feature this cell
        # already enables.
        "cext_integration",
    }
    for command in (core, complement):
        assert command.argv[:2] == ("cargo", "test")
        assert "--no-run" not in command.argv[: command.argv.index("--")]
        assert "--nocapture" in command.argv[command.argv.index("--") + 1 :]
    assert "profile.dev-fast.package.molt-runtime.opt-level=0" in core.argv
    features = set(core.argv[core.argv.index("--features") + 1].split(","))
    assert "--no-default-features" in core.argv
    # The Linux cell and micro/net providers enable physical-file, resolver,
    # wait and TLS resolver tests; matching filters alone can select zero tests.
    assert core.data["cell"] == "linux-x86_64-rust-native-dev"
    assert {"molt-runtime/stdlib_micro", "molt-runtime/stdlib_net"} <= features
    filters = core.argv[core.argv.index("--") + 1 :]
    # HF-487 removes the disabled-feature stub producer, including its tests.
    # A stale filter silently selects no test and cannot qualify that boundary.
    assert "async_rt::net_stubs::" not in filters
    assert {
        "errno_build_tests::",
        "socket_constants::tests::",
        "libc_compat::tests::synthetic_errno_",
        "synthetic_errno::",
        "async_rt::sockets::wait::tests::",
        "async_rt::sockets_net::tests::",
        "builtins::io::tests::physical_write_blocking_errno_preserves_target_public_domain",
        "builtins::io::tests::tell_adopts_real_file_seek_error_without_treating_bad_fd_as_pipe",
        "builtins::io::tests::append_seek_failure_preserves_caller_fd_but_retires_opener_fd_and_accepts_pipe",
        "wasm_abi::",
        "async_rt::channels::",
        "concurrency::gil::tests::",
        "numeric_ratio::",
        "math::statistics_reduction_tests::",
        "intrinsics::registry::",
    } <= set(filters)
    assert {
        "tir::",
        "wasm::",
        "wasm_binary::reloc::tests::",
        "call::",
        "object::",
        "arena::",
        "builtins::attr::",
        "builtins::classes::",
    }.issubset(filters)


def test_compression_export_proofs_select_both_feature_coordinates() -> None:
    from tools import run_cargo_test_truth

    commands = {command.id: command for command in PLAN.commands}
    truth = commands["rust.test.default-truth"]
    assert truth.argv == (
        "uv",
        "run",
        "--frozen",
        "python3",
        "tools/run_cargo_test_truth.py",
    )
    # The canonical workspace test command includes test_builtins with default
    # features and wasm_cdylib_exports, whose existing artifact owner tests the
    # compression-disabled/enabled WASM pair. A --lib-only rewrite loses both.
    assert run_cargo_test_truth.CANONICAL_COMMAND == (
        "cargo",
        "test",
        "--locked",
        "--workspace",
        "--tests",
        "--no-fail-fast",
    )
    micro = commands["rust.test.ir-wasm-runtime-authorities"]
    cargo = micro.argv[: micro.argv.index("--")]
    filters = micro.argv[micro.argv.index("--") + 1 :]
    assert "--no-default-features" in cargo and "--no-run" not in cargo
    assert cargo[cargo.index("--features") + 1].split(",") == [
        "molt-passes/native-backend",
        "molt-passes/test-util",
        "molt-runtime/stdlib_micro",
        "molt-runtime/stdlib_net",
        "molt-runtime/stdlib_math",
        "molt-runtime/builtin_complex",
        "molt-runtime/builtin_set",
        "molt-runtime/molt_gpu_primitives",
        "molt-runtime/molt_gpu_webgpu",
        "zlib-rs/std",
        "zlib-rs/rust-allocator",
        "zlib-rs/ZLIB_DEBUG",
    ]
    assert "test_builtins" in [
        cargo[index + 1] for index, arg in enumerate(cargo[:-1]) if arg == "--test"
    ]
    # The feature-off runtime has no compression symbol to witness.
    assert "test_raw_compression_c_exports_are_linkable" not in filters


def test_extension_admission_proof_executes_required_public_resolver_witness() -> None:
    import tomllib

    command = next(
        item
        for item in PLAN.commands
        if item.id == "rust.test.runtime-extension-admission"
    )
    cargo, libtest = (
        command.argv[: command.argv.index("--")],
        command.argv[command.argv.index("--") + 1 :],
    )
    assert cargo[:2] == ("cargo", "test")
    assert cargo[cargo.index("-p") + 1] == "molt-runtime"
    assert cargo.count("-p") == 1 and cargo.count("--lib") == 1
    assert "--no-default-features" not in cargo and "--no-run" not in cargo
    assert cargo[cargo.index("--features") + 1] == "cext_loader"
    target = cargo[cargo.index("--target") + 1]
    assert target == "x86_64-unknown-linux-gnu"
    assert libtest == ("builtins::platform::tests::", "--nocapture", "--test-threads=1")
    config = {}
    for index, argument in enumerate(cargo[:-1]):
        if argument == "--config":
            config.update(tomllib.loads(cargo[index + 1]))
    runner = config["target"][target]["runner"]
    assert runner[:4] == [
        "uv",
        "run",
        "--frozen",
        "python3",
    ]
    root = Path(__file__).resolve().parents[1]
    package_root = root / "runtime/molt-runtime"
    assert (
        package_root / runner[4]
    ).resolve() == root / "tools/cargo_test_binary_runner.py"
    receipt_root = (package_root / runner[runner.index("--receipt-dir") + 1]).resolve()
    assert runner[-1] == "--"
    assert [
        runner[index + 1]
        for index, argument in enumerate(runner[:-1])
        if argument == "--require-passed-test"
    ] == [
        "builtins::platform::tests::resolver_admission_tests::"
        "public_import_resolver_miss_and_error_do_not_load_extension_candidates"
    ]
    assert command.data["cell"] == "linux-x86_64-rust-native-dev"
    assert command.dependencies == ()
    assert command.data["evidence_outputs"] == [
        receipt_root.relative_to(root).as_posix()
    ]
    job = proof_plan._workflow_job_block(
        (root / ".github/workflows/ci.yml").read_text(encoding="utf-8"),
        "rust-build-unit-smoke",
    )
    assert job is not None
    assert command.data["evidence_outputs"][0] + "/" in job
    assert proof_plan.cargo_native_units(command.data) == {"target": ["c", "c++"]}
    assert {"python", "uv", "rustc", "cargo"} <= set(PLAN.required_toolchains(command))


def test_shipping_runtime_gate_requires_full_parallel_and_fresh_child_accounting() -> (
    None
):
    from tools import runtime_test_gate_plan

    commands = {command.id: command for command in PLAN.commands}
    core = commands["rust.test.ir-wasm-runtime-authorities"]
    shipping = commands["rust.test.runtime-cold-lifecycle"]
    assert shipping.family == core.family
    assert shipping.data["cell"] == "linux-x86_64-rust-native-release-output"
    assert shipping.data["tiers"] == core.data["tiers"]
    assert shipping.dependencies == ()
    assert shipping.data["timeout_budget"] == "shipping"
    assert shipping.data["timeout_seconds"] == 9000
    assert shipping.data["resource_class"] == core.data["resource_class"]
    assert {"python", "uv", "cargo", "rustc", "git"} <= set(
        PLAN.required_toolchains(shipping)
    )
    assert shipping.argv == (
        "uv",
        "run",
        "--active",
        "--project",
        ".",
        "--python",
        "3.12",
        "--no-sync",
        "--no-config",
        "python",
        "tools/run_runtime_test_gate.py",
        "--profile",
        "release-output",
        "--build-timeout-seconds",
        "6300",
        "--child-timeout-seconds",
        "120",
        "--parallel-threads",
        "8",
    )
    # Local iteration reuses the registered dev-fast semantic gate. Shipping
    # CI retains assertion-off qualification; both keep the same child policy.
    development = commands["portability.rust.macos.runtime-gate"]
    local = next(rule for rule in PLAN.local_rules if rule["name"] == "runtime-lib")
    assert len(local["gates"]) == 1
    local_argv = shlex.split(local["gates"][0])
    assert local_argv == list(development.argv[9:])
    assert local_argv[:2] == ["python", "tools/run_runtime_test_gate.py"]
    assert local_argv[local_argv.index("--profile") + 1] == "dev-fast"
    assert "release-output" not in local_argv
    assert "--parallel-threads" not in local_argv
    local_args = runtime_test_gate_plan.parse_arguments(local_argv[2:])
    shipping_args = runtime_test_gate_plan.parse_arguments(shipping.argv[11:])
    assert 2 <= local_args.parallel_threads <= 8
    assert shipping_args.parallel_threads == 8
    for args in (local_args, shipping_args):
        assert args.policy == "semantic"
        assert args.build_timeout_seconds == 6300
        assert args.child_timeout_seconds == 120
    for command, argv in (
        (development, (*development.argv[:9], *local_argv)),
        (shipping, shipping.argv),
    ):
        envelope = command_admission.envelope_for_command(argv)
        assert envelope["proof_plan_command_ids"] == [command.id]
        assert command_admission.cargo_cache_domain(envelope) == "cargo-workspace"
        assert envelope["cargo_native_units"] == {"target": ["c", "c++"]}
    # Satellite-only edits must reach the same local owning gate. Their libtest
    # bodies are not compiled by depending on the ordinary satellite rlibs.
    for path in (
        "runtime/molt-runtime-core/src/numeric_ratio.rs",
        "runtime/molt-runtime-math/src/math.rs",
    ):
        assert any(proof_plan._matches(path, pattern) for pattern in local["globs"])
        assert _classes(path)["rust"] is True
    for path in (
        "tools/run_runtime_test_gate.py",
        "tests/tools/test_runtime_test_gate.py",
        "tests/tools/test_cargo_test_binary_discovery.py",
    ):
        assert path in PLAN.authority_inputs
        assert _classes(path)["rust"] is True


@pytest.mark.parametrize(
    "command_id",
    ["rust.test.runtime-cold-lifecycle", "portability.rust.macos.runtime-gate"],
)
def test_runtime_proof_transport_preserves_registered_native_build_closure(command_id):
    from tools.proof_queue_pkg import policy

    command = next(row for row in PLAN.commands if row.id == command_id)
    # The exact dispatch must satisfy queue admission and carry the real Cargo
    # producer closure; altering UV transport must never be needed at launch.
    assert policy._proof_command_policy_error(list(command.argv)) is None
    envelope = command_admission.envelope_for_command(command.argv)
    assert envelope["proof_plan_command_ids"] == [command_id]
    assert envelope["process_closure"]["kind"] == "proof-plan"
    assert envelope["process_closure"]["descendants"] == "declared-toolchains"
    assert {"python", "uv", "rustc", "cargo"} <= set(envelope["toolchains"])
    assert envelope["cargo_native_units"] == {"target": ["c", "c++"]}


@pytest.mark.parametrize("kind", ["command", "named_lane"])
@pytest.mark.parametrize(
    ("field", "value"),
    [
        ("cargo_build_python", True),
        ("cargo_build_python", 0),
        ("unregistered_input", None),
    ],
)
def test_proof_rows_reject_unknown_or_retired_command_fields(kind, field, value):
    rows = PLAN.commands if kind == "command" else PLAN.named_lanes
    selected = next(row for row in rows if "cargo" in row.toolchains)
    changed = tuple(
        replace(row, data={**row.data, field: value}) if row.id == selected.id else row
        for row in rows
    )
    plan = replace(
        PLAN, **{"commands" if kind == "command" else "named_lanes": changed}
    )
    expected = (
        "unknown command fields" if kind == "command" else "unknown named lane fields"
    )
    assert any(
        selected.id in error and expected in error and field in error
        for error in plan.validate()
    )


def test_actual_python_custody_and_source_unicode_controls_keep_real_owners():
    assert PLAN.validate() == []
    probe = "tests/cli/test_runtime_build_identity.py::test_python_identity_live_content_probe"
    native = next(
        row for row in PLAN.commands if row.id == "native.integration.python-custody"
    )
    assert (
        probe in native.argv
        and "-m" not in native.argv[native.argv.index("pytest") + 1 :]
    )
    assert "tests/test_runtime_build_python.py" not in native.argv
    generator = next(
        row for row in PLAN.commands if row.id == "repository.tooling-tests"
    )
    assert "tests/tools/test_gen_token_metadata.py" in generator.argv
    assert "tests/test_runtime_build_python.py" in generator.argv
    assert generator.family == "repository_tests"


def test_runtime_descendant_authority_is_hashed_and_its_tests_execute() -> None:
    for path in (
        "tools/runtime_descendant_receipts.py",
        "tests/tools/test_runtime_descendant_receipts.py",
        "tests/runtime_descendant_test_support.py",
    ):
        assert path in PLAN.authority_inputs
        assert _classes(path)["rust"] is True
    # The Rust producer is test source of the runtime family it records.
    assert _classes("runtime/test_support/captured_runtime_children.rs")["rust"] is True
    executed = {part for command in PLAN.commands for part in command.argv}
    for path in (
        "tests/tools/test_runtime_descendant_receipts.py",
        "tests/tools/test_runtime_test_gate.py",
        "tests/tools/test_cargo_test_truth.py",
    ):
        assert path in executed


def test_libtest_accounting_is_hashed_and_selects_rust_consumers() -> None:
    path = "tools/libtest_results.py"
    assert path in PLAN.authority_inputs
    assert _classes(path)["rust"] is True


@pytest.mark.parametrize(
    "path", ["Cargo.toml", ".cargo/config.toml", "runtime/molt-wasm-host/Cargo.toml"]
)
def test_cargo_profile_authority_selects_its_complete_contract_tests(path: str) -> None:
    assert _classes(path)["python_unit"] is True
    command = next(
        command
        for command in PLAN.commands
        if command.id == "python.unit.runtime-artifacts"
    )
    for test_path in (
        "tests/cli/test_backend_manifest_contract.py",
        "tests/cli/test_runtime_build_identity.py",
        "tests/cli/test_runtime_family_authority.py",
        "tests/test_cargo_workspace.py",
        "tests/test_cli_build_profile_policy.py",
    ):
        assert command.argv.count(test_path) == 1


def test_docs_only_change_skips_compiler_proofs() -> None:
    classes = _classes("docs/agent/INDEX.md")
    repository = {"repository_policy", "repository_tests", "repository_dev_tests"}
    assert all(classes[name] for name in repository)
    assert not any(
        selected for name, selected in classes.items() if name not in repository
    )


def test_llvm_proofs_select_implementation_libtests_and_driver_link_consumer() -> None:
    commands = {command.id: command for command in PLAN.commands}
    owners = {
        "llvm.test.lowering": {"molt-backend-native", "molt-backend"},
        "llvm.clippy.backend": {"molt-backend", "molt-backend-native"},
        "linker.test.generated-object-admission": {"molt-backend"},
    }
    for command_id, expected_packages in owners.items():
        argv = commands[command_id].argv
        packages = {
            argv[index + 1] for index, arg in enumerate(argv[:-1]) if arg == "-p"
        }
        assert packages == expected_packages, command_id
    lowering = commands["llvm.test.lowering"].argv
    assert "--lib" in lowering
    assert "--" not in lowering  # Every implementation libtest is exercised.
    assert lowering[lowering.index("--profile") + 1] == "release-fast"
    assert lowering[lowering.index("--test") + 1] == "ir_contract_validation"
    assert "molt-backend/llvm" in lowering[lowering.index("--features") + 1].split(",")
    for command_id in (*owners, "llvm.build.backend"):
        argv = commands[command_id].argv
        assert argv[argv.index("--profile") + 1] == "release-fast", command_id
    local = next(rule for rule in PLAN.local_rules if rule["name"] == "backend-llvm")
    assert tuple(shlex.split(local["gates"][0])) == lowering
    assert "llvm-profdata" not in commands["llvm.test.lowering"].toolchains
    assert "llvm-profdata" not in local["toolchains"]
    for command_id in (
        "llvm.build.backend",
        "llvm.clippy.backend",
        "linker.test.generated-object-admission",
    ):
        assert "llvm-profdata" not in commands[command_id].toolchains
    linkage = commands["linker.test.generated-object-admission"].argv
    assert linkage[linkage.index("--test") + 1] == "llvm_generated_object_linkage"


def test_ir_input_receivers_share_the_daemon_test_image() -> None:
    compiler = next(
        row for row in PLAN.commands if row.id == "rust.test.compiler-authorities"
    )
    assert "--bins" in compiler.argv

    local = next(rule for rule in PLAN.local_rules if rule["name"] == "backend-native")
    tests = [shlex.split(gate) for gate in local["gates"] if "cargo test " in gate]
    assert tests
    assert all("--bins" in argv for argv in tests)
    enabled = next(
        rule for rule in PLAN.local_rules if rule["name"] == "backend-ir-framing"
    )
    assert enabled["globs"]
    for gate in enabled["gates"]:
        argv = shlex.split(gate)
        assert argv[argv.index("--bin") + 1] == "molt-backend"
        assert "backend_process::input::tests" in argv
        daemon = next(
            rule for rule in PLAN.local_rules if rule["name"] == "backend-daemon-cache"
        )
        assert gate == daemon["gates"][0]  # Reuse one selected host test image.


def test_daemon_cache_runs_actual_native_and_wasm_binary_receivers() -> None:
    from tools import molt_dev_policy

    local = next(
        rule for rule in PLAN.local_rules if rule["name"] == "backend-daemon-cache"
    )
    assert "runtime/molt-backend/src/backend_process/daemon/**/*.rs" in local["globs"]
    assert "runtime/molt-backend/src/main_tests/daemon*.rs" in local["globs"]
    compiler = next(
        row for row in PLAN.commands if row.id == "rust.test.compiler-authorities"
    )
    compiler_features = set(
        compiler.argv[compiler.argv.index("--features") + 1].split(",")
    )
    argv = shlex.split(local["gates"][0])
    assert argv[argv.index("--bin") + 1] == "molt-backend"
    assert argv[argv.index("--profile") + 1] == "dev-fast"
    assert "--no-default-features" in argv
    features = set(argv[argv.index("--features") + 1].split(","))
    assert "molt-backend/native-backend" in features
    # The combined compiler cell also builds the independent facts executable
    # and runs the cpython-abi loader target; daemon-only admission must not
    # enable either unrelated product.
    assert compiler_features == features | {
        "molt-wasm-facts/host-tool",
        "molt-lang-cpython-abi/extension-loader",
    }
    assert argv[argv.index("--bin") + 2 :] == [
        "--",
        "daemon",
        "backend_process::input::tests",
        "backend_process::cli_args::parse::tests",
        "--test-threads=1",
    ]
    assert "runtime/molt-backend/tests/daemon_server.rs" in local["globs"]
    server = shlex.split(local["gates"][1])
    assert {server[i + 1] for i, arg in enumerate(server[:-1]) if arg == "--test"} == {
        "daemon_server",
        "native_batch_worker_spawn",
    }
    assert {server[i + 1] for i, arg in enumerate(server[:-1]) if arg == "-p"} == {
        "molt-backend",
    }
    assert "--no-fail-fast" in server
    assert server[server.index("--features") + 1] == argv[argv.index("--features") + 1]
    assert server[server.index("--profile") + 1] == "dev-fast"

    policy = molt_dev_policy.GateConfig.load(proof_plan.DEFAULT_MANIFEST)
    for path in (
        "runtime/molt-backend/src/backend_process/input/msgpack.rs",
        "runtime/molt-backend/src/backend_process/native_batch.rs",
        "runtime/molt-backend/src/backend_process/native_batch/worker/spawn.rs",
        "runtime/molt-backend/src/backend_process/shared_stdlib_cache.rs",
        "runtime/molt-backend/src/backend_process/shared_stdlib_cache/compile/batched.rs",
        "runtime/molt-backend/tests/native_batch_worker_spawn.rs",
    ):
        # Gate yield moved backend-daemon-cache to postsubmit.
        selected, _ = policy.select([path], mode=molt_dev_policy.LandingMode.POSTSUBMIT)
        assert [gate.command for gate in selected].count(local["gates"][1]) == 1, path


def test_cpython_abi_owner_reuses_the_compiler_graph_and_registered_local_lane() -> (
    None
):
    command = next(
        row for row in PLAN.commands if row.id == "rust.test.compiler-authorities"
    )
    argv = command.argv
    packages = {argv[i + 1] for i, arg in enumerate(argv[:-1]) if arg == "-p"}
    assert "molt-lang-cpython-abi" in packages
    assert "molt-runtime" not in packages  # Keep the standalone feature image.
    assert "--lib" in argv
    assert proof_plan.cargo_native_units(command.data) == {"target": ["c"]}
    assert all(row.id != "rust.test.cpython-abi-authorities" for row in PLAN.commands)
    local = next(
        rule for rule in PLAN.local_rules if rule["name"] == "cpython-abi-authorities"
    )
    lane = next(
        row for row in PLAN.named_lanes if row.id == "runtime.abi-fixture-authorities"
    )
    assert tuple(shlex.split(local["gates"][0])) == lane.argv
    assert "--tests" in lane.argv  # Includes the standalone library unit image.
    assert proof_plan.cargo_native_units(lane.data) == {"target": ["c"]}
    assert {
        "runtime/molt-cpython-abi/**",
        "runtime/molt-cpython-abi-test-support/**",
    } <= set(local["globs"])


def test_python_source_change_selects_split_proof_topology() -> None:
    classes = _classes("src/molt/cli/runtime_wasm_generation.py")
    assert classes["repository_policy"] is True
    assert classes["python_static"] is True
    assert classes["python_unit"] is True
    assert classes["native_integration"] is True
    assert classes["wasm"] is True
    assert classes["rust"] is False
    assert classes["python_security"] is False
    assert classes["rust_security"] is False
    assert classes["formal"] is False


@pytest.mark.parametrize(
    "path",
    [
        "tests/tools/test_proof_queue_native_receipts.py",
        "tests/proof_queue_custody_test_support.py",
        "tests/python_environment_test_support.py",
        "tools/proof_queue_pkg/runner.py",
        "tools/proof_supervisor/src/main.rs",
    ],
)
def test_native_receipt_contract_selects_existing_integration_batch(path: str) -> None:
    assert _classes(path)["native_integration"] is True
    selector = "tests/tools/test_proof_queue_native_receipts.py"
    owners = [command for command in PLAN.commands if selector in command.argv]
    assert len(owners) == 1
    command = owners[0]
    assert command.family == "native_integration"
    assert command.data["resource_class"] == "compiler-build-resource"
    # It is the first compiler build on the PR tier, where bench-cli does not run.
    assert command.data["timeout_budget"] == "cold"


@pytest.mark.parametrize(
    "changed",
    [
        "runtime/molt-text-storage/src/lib.rs",
        "tests/differential/basic/unicode_surrogate_handling.py",
    ],
)
def test_shared_string_storage_exercises_both_real_backends(changed: str) -> None:
    from tools import molt_dev_policy

    gates, _ = molt_dev_policy.GateConfig.load(PLAN.path).select([changed])
    differential = [
        shlex.split(gate.command)
        for gate in gates
        if isinstance(gate.command, str)
        and "tests/molt_diff.py" in shlex.split(gate.command)
    ]
    assert len(differential) == 1
    argv = differential[0]
    assert argv[argv.index("--target") + 1] == "native,wasm"
    assert argv[argv.index("--build-profile") + 1] == "dev"
    from tools.compat.test_policy import collect_test_files

    root = PLAN.path.parent.parent
    selectors = [arg for arg in argv if arg.startswith("tests/differential/")]
    selected = {
        path.relative_to(root).as_posix()
        for path in collect_test_files(selectors, repo_root=root)
    }
    # Check the actual closure against the independently enumerated carrier
    # family. Future regex cases must join without editing this oracle.
    expected = {
        "tests/differential/basic/unicode_surrogate_handling.py",
        "tests/differential/stdlib/codecs_error_handlers_basic.py",
    }
    expected.update(
        path.relative_to(root).as_posix()
        for path in (root / "tests/differential/stdlib").iterdir()
        if path.is_file() and path.name.startswith("re_") and path.suffix == ".py"
    )
    assert selected == expected
    assert "tests/differential/stdlib/re_parity.py" in selected
    assert "tests/differential/stdlib/re_*.py" in selectors


@pytest.mark.parametrize(
    "changed,consumer",
    [
        (
            "src/molt/cli/backend_daemon_logs.py",
            "tests/cli/test_cli_import_collection.py",
        ),
        ("tests/conftest.py", "tests/test_backend_daemon_suite_custody.py"),
        ("tools/harness_memory_guard.py", "tests/test_backend_daemon_suite_custody.py"),
    ],
)
def test_daemon_lifetime_and_diagnostics_select_their_consumers(
    changed: str, consumer: str
) -> None:
    from tools import molt_dev_policy

    gates, _ = molt_dev_policy.GateConfig.load(PLAN.path).select([changed])
    assert any(
        consumer
        in (
            shlex.split(gate.command) if isinstance(gate.command, str) else gate.command
        )
        for gate in gates
    )


def test_runtime_leaf_change_runs_rust_without_llvm_or_formal() -> None:
    classes = _classes("runtime/molt-stdlib-text/src/tokenize.rs")
    assert classes["rust"] is True
    assert classes["llvm"] is False
    assert classes["formal"] is False


@pytest.mark.parametrize(
    "changed",
    [
        "src/molt/compiler_distribution.py",
        "src/molt/host_tool_products.py",
        "src/molt/cli/wasm_facts_tool.py",
        "tools/release/build_compiler.py",
        "tools/release/native_build.py",
        "tools/release/compiler_payload.py",
        "tools/release/build_bundle.py",
        "tools/release/platform_wheel.py",
        "tools/release/release_authority.py",
        "tools/release/verify_consumer.py",
    ],
)
def test_installed_product_changes_select_complete_distribution_consumers(changed):
    from tools import molt_dev_policy

    config = molt_dev_policy.GateConfig.load(PLAN.path)
    rule = next(r for r in config.rules if r.name == "installed-compiler-distribution")
    gates, matched = _rule_only(config, rule).select([changed])
    assert [r.name for r in matched] == [rule.name]
    assert gates and all(gate.pytest for gate in gates)
    targets = [
        arg for gate in gates for arg in gate.command if arg.startswith("tests/")
    ]
    assert len(targets) == len(set(targets))
    assert set(targets) == {
        "tests/cli/test_installed_compiler.py",
        "tests/cli/test_installed_runtime.py",
        "tests/cli/test_installed_toolchain_rules.py",
        "tests/tools/test_release_installed_distribution.py",
        "tests/tools/test_release_native_build.py",
        "tests/tools/test_release_supply_chain.py",
    }
    assert all(gate.toolchains == ("python",) for gate in gates)
    assert _rule_only(config, rule).select(["runtime/molt-wasm-facts/src/main.rs"]) == (
        [],
        [],
    )


@pytest.mark.parametrize(
    "changed",
    [
        "src/molt/backend_executable_names.py",
        "src/molt/host_tool_products.py",
        "config/perf_methodology.toml",
        "tools/perf_methodology.py",
    ],
)
def test_host_tool_identity_changes_select_measurement_consumers(changed) -> None:
    from tools import molt_dev_policy

    config = molt_dev_policy.GateConfig.load(PLAN.path)
    rule = next(r for r in config.rules if r.name == "performance-measurement")
    gates, matched = _rule_only(config, rule).select([changed])
    assert [r.name for r in matched] == [rule.name]
    # The lock check is an always gate: the lane that edits any locked file,
    # which no rule's globs name, runs it.
    assert "python tools/perf_methodology.py --check" in config.always
    assert len(gates) == 1
    command = gates[0].command
    argv = shlex.split(command) if isinstance(command, str) else command
    assert {
        "tests/tools/test_perf_scoreboard.py",
        "tests/tools/test_perf_methodology.py",
    } <= set(argv)
    ci_check = next(c for c in PLAN.commands if c.id == "repository.perf-methodology")
    assert ci_check.argv[-2:] == ("tools/perf_methodology.py", "--check")
    assert set(ci_check.data["tiers"]) == {"pre-push", "pr", "main"}
    # The tests run on their own runner (repository_tests); the check stays a
    # policy command, so neither waits on the other.
    ci_tests = next(c for c in PLAN.commands if c.id == "repository.docs-tests")
    assert (
        ci_tests.family == "repository_tests" and ci_check.family == "repository_policy"
    )


def test_docs_architecture_local_gate_uses_project_python() -> None:
    from tools import molt_dev_policy

    gates, matched = molt_dev_policy.GateConfig.load(PLAN.path).select(
        ["docs/spec/STATUS.md"]
    )
    assert any(rule.name == "docs-architecture" for rule in matched)
    # The driver activates the project environment for every local gate. The
    # Markdown parser is a project dependency; this needs no per-gate wrapper.
    assert [
        gate.command.split()
        for gate in gates
        if isinstance(gate.command, str)
        and "tools/check_docs_architecture.py" in gate.command.split()
    ] == [
        [
            "python",
            "tools/check_docs_architecture.py",
        ]
    ]


@pytest.mark.parametrize(
    "path",
    [
        "vendor/rust/object/src/write/coff/object.rs",
        "vendor/rust/cranelift-object/src/backend.rs",
        "vendor/rust/cranelift-object/tests/basic.rs",
    ],
)
def test_maintained_object_sources_select_owning_and_actual_consumers(path):
    from tools import molt_dev_policy

    classes = _classes(path)
    assert classes["rust"] is True
    assert classes["native_integration"] is True
    assert classes["wasm"] is False
    assert classes["llvm"] is False
    # The gates must test exactly the maintained (path-sourced) versions the
    # workspace lock selects, not a version this test restates.
    lock = tomllib.loads(
        (Path(__file__).resolve().parents[1] / "Cargo.lock").read_text(encoding="utf-8")
    )
    maintained = {
        f"{package['name']}@{package['version']}"
        for package in lock["package"]
        if package["name"] in {"object", "cranelift-object"} and "source" not in package
    }
    assert {spec.split("@")[0] for spec in maintained} == {"object", "cranelift-object"}
    gates, matched = molt_dev_policy.GateConfig.load(PLAN.path).select([path])
    rule = next(r for r in matched if r.name == "native-object-emission")
    assert set(rule.gates) <= {gate.command for gate in gates}
    for argv in (
        next(c.argv for c in PLAN.commands if c.id == "rust.test.compiler-authorities"),
        tuple(rule.gates[0].split()),
    ):
        packages = {argv[i + 1] for i, arg in enumerate(argv[:-1]) if arg == "-p"}
        targets = {argv[i + 1] for i, arg in enumerate(argv[:-1]) if arg == "--test"}
        assert maintained | {"molt-backend"} <= packages
        assert {"integration", "basic", "native_extern_linkage"} <= targets
        assert "--locked" in argv


@pytest.mark.parametrize(
    "path",
    [
        "vendor/rust/zlib-rs/src/inflate.rs",
        "runtime/molt-runtime-compression/src/zlib.rs",
        "runtime/molt-runtime/fuzz/Cargo.lock",
        "Cargo.toml",
    ],
)
def test_maintained_zlib_changes_prove_real_provider_and_consumer_custody(
    path: str,
) -> None:
    from tools import molt_dev_policy

    gates, matched = molt_dev_policy.GateConfig.load(PLAN.path).select([path])
    rule = next(rule for rule in matched if rule.name == "maintained-zlib-counters")
    assert _classes(path)["rust"] is True
    assert set(rule.gates) <= {gate.command for gate in gates}
    assert "tests/cli/test_runtime_source_closure.py" in rule.pytest
    assert (
        sum(
            gate.pytest and "tests/cli/test_runtime_source_closure.py" in gate.command
            for gate in gates
        )
        == 1
    )
    local = tuple(next(g for g in rule.gates if g.startswith("cargo test")).split())
    ci = next(
        command.argv
        for command in PLAN.commands
        if command.id == "rust.test.ir-wasm-runtime-authorities"
    )
    for argv in (local, ci):
        packages = {
            argv[index + 1] for index, value in enumerate(argv[:-1]) if value == "-p"
        }
        assert "zlib-rs@0.6.8" in packages
        assert "--locked" in argv and "--lib" in argv
        assert argv[argv.index("--profile") + 1] == "dev-fast"
        assert "counter_wrap" in argv[argv.index("--") + 1 :]
        features = set(argv[argv.index("--features") + 1].split(","))
        assert {feature.split("/")[-1] for feature in features} >= {
            "std",
            "rust-allocator",
        }
        assert {feature.split("/")[-1] for feature in features} >= {"ZLIB_DEBUG"}
        # This explicit provider test is the sole debug feature owner. The
        # micro-runtime still excludes compression and archive product code.
        assert "molt-runtime/stdlib_compression" not in features
        assert "molt-runtime/stdlib_archive" not in features

    wasi = next(
        command
        for command in PLAN.commands
        if command.id == "rust.test.zlib-wasi-counters"
    )
    assert wasi.family == "rust" and wasi.data["cell"] == "linux-x86_64-rust-wasi-dev"
    assert {"node", "rustc", "cargo"} <= set(wasi.toolchains)
    assert not proof_plan.cargo_native_units(wasi.data)
    local_wasi = next(g for g in rule.gates if "run_runtime_test_gate.py" in g)
    for argv in (wasi.argv, tuple(local_wasi.split())):
        assert "tools/run_runtime_test_gate.py" in argv
        assert argv[argv.index("--policy") + 1] == "zlib-wasi"
        assert argv[argv.index("--profile") + 1] == "dev-fast"
    local_policy = next(row for row in PLAN.local_rules if row["name"] == rule.name)
    assert "node" in local_policy["toolchains"]

    # A separate target build contributes its whole existing command deadline;
    # a warm four-case run cannot erase the cold build and receipt allowances.
    assert (wasi.data["timeout_budget"], wasi.data["timeout_seconds"]) == (
        "integration",
        600,
    )
    envelope = PLAN.timeout_envelope("rust")
    without_provider = replace(
        PLAN, commands=tuple(row for row in PLAN.commands if row.id != wasi.id)
    ).timeout_envelope("rust")
    assert envelope.projected_makespan_seconds == (
        without_provider.projected_makespan_seconds + wasi.data["timeout_seconds"]
    )
    family = next(row for row in PLAN.families if row.name == "rust")
    required_seconds = envelope.projected_makespan_seconds + int(
        family.data["job_reserve_seconds"]
    )
    # The job backstop is the smallest whole-minute bound that retains every
    # command deadline and the independent operational reserve.
    assert int(family.data["timeout_minutes"]) == (required_seconds + 59) // 60


def test_midend_change_runs_complete_rust_llvm_formal_family() -> None:
    classes = _classes("runtime/molt-passes/src/tir/value_range.rs")
    assert classes["rust"] is True
    assert classes["llvm"] is True
    assert classes["formal"] is True


def test_llvm_control_plane_changes_run_llvm_stack() -> None:
    for path in (
        "src/molt/llvm_toolchain.py",
        "src/molt/llvm_link_plan.py",
        "runtime/molt-llvm-link/build.rs",
        "runtime/molt-llvm-link/src/lib.rs",
        "config/llvm_toolchain_arches.toml",
        ".github/actions/setup-llvm/action.yml",
        "tools/bootstrap_llvm.py",
        "config/release_acceptance_matrix.toml",
        "src/molt/release_lanes.py",
        "src/molt/cli/compiler_identity.py",
        "src/molt/cli/installed_runtime.py",
        "tools/release/native_build.py",
        "vendor/llvm/LICENSE.TXT",
    ):
        assert _classes(path)["llvm"] is True, path
    rule = next(row for row in PLAN.local_rules if row["name"] == "backend-llvm")
    for path in (
        "runtime/molt-llvm-link/build.rs",
        "runtime/molt-llvm-link/src/lib.rs",
    ):
        assert any(fnmatch.fnmatchcase(path, glob) for glob in rule["globs"]), path


def test_release_lane_changes_exercise_installed_and_source_consumers() -> None:
    commands = {command.id: command for command in PLAN.commands}
    for path in ("src/molt/release_lanes.py", "tools/release/native_build.py"):
        classes = _classes(path)
        assert classes["repository_policy"] and classes["python_unit"]
    for selector in (
        "tests/test_release_lanes.py",
        "tests/tools/test_release_native_build.py",
        "tests/tools/test_release_installed_distribution.py",
        "tests/tools/test_release_exit_gate.py",
    ):
        assert commands["repository.release-supply-chain"].argv.count(selector) == 1
    for suffix in ("", ".macos"):
        argv = commands[f"python.unit.runtime-artifacts{suffix}"].argv
        for selector in (
            "tests/test_llvm_toolchain.py",
            "tests/cli/test_compiler_identity.py",
            "tests/cli/test_installed_compiler.py",
            "tests/cli/test_installed_runtime.py",
            "tests/cli/test_cli_backend_output_pipeline_authority.py",
            "tests/cli/test_native_object_publication.py::test_native_object_publication_is_one_admitted_transaction",
        ):
            assert argv.count(selector) == 1


def test_selected_family_does_not_pull_unrelated_proof_families() -> None:
    selection = PLAN.select([".github/workflows/perf-gate.yml"])
    assert [family.name for family in selection.selected] == [
        "repository_policy",
        "repository_tests",
        "repository_dev_tests",
        "llvm",
    ]
    assert selection.reasons["llvm"] == (".github/workflows/perf-gate.yml",)
    assert "rust" not in selection.reasons


def test_dependency_cycles_are_rejected() -> None:
    families = tuple(
        replace(
            family,
            data={
                **family.data,
                "dependencies": (
                    ["llvm"]
                    if family.name == "rust"
                    else ["rust"]
                    if family.name == "llvm"
                    else family.data["dependencies"]
                ),
            },
        )
        for family in PLAN.families
    )
    errors = replace(PLAN, families=families).validate()
    assert "dependency cycle: rust -> llvm -> rust" in errors


def test_matrix_command_dependencies_cannot_cross_runner_cells() -> None:
    commands = tuple(
        replace(
            command,
            data={
                **command.data,
                "dependencies": ["portability.queue.linux"],
            },
        )
        if command.id == "portability.queue.macos"
        else command
        for command in PLAN.commands
    )

    errors = replace(PLAN, commands=commands).validate()
    assert (
        "portability.queue.macos: matrix command dependency "
        "'portability.queue.linux' crosses runner cells"
    ) in errors


def test_python_unit_runs_the_same_partitions_on_linux_and_macos() -> None:
    family = next(family for family in PLAN.families if family.name == "python_unit")
    assert family.data["executor"] == "github-matrix"
    cells = {cell.id: cell for cell in PLAN.matrix_cells}
    by_cell: dict[str, list[proof_plan.ProofCommand]] = {}
    for command in PLAN.commands:
        if command.family == "python_unit":
            by_cell.setdefault(command.data["cell"], []).append(command)
    assert {
        cell: (cells[cell].data["os"], cells[cell].data["runner"]) for cell in by_cell
    } == {
        "linux-x86_64-py312-unit": ("linux", "ubuntu-latest"),
        "macos-arm64-py312-unit": ("macos", "xcode-27"),
        "macos-arm64-py312-compiled": ("macos", "xcode-27"),
    }
    linux = by_cell["linux-x86_64-py312-unit"]
    macos = by_cell["macos-arm64-py312-unit"]
    native_ids = {
        "python.unit.compiled-contracts.prepare.macos",
        "python.unit.compiled-contracts.macos",
    }
    # Compiled preparation and execution share a dedicated runner cell;
    # ordinary unit partitions remain twins of Linux tooling partitions.
    assert {
        command.id for command in by_cell["macos-arm64-py312-compiled"]
    } == native_ids
    assert not any(command.id in native_ids for command in macos)

    def contract(command: proof_plan.ProofCommand) -> dict[str, object]:
        return {
            key: value
            for key, value in command.data.items()
            if key not in {"id", "cell"}
        }

    # One macOS twin per Linux partition, identical apart from identity.
    assert [command.id + ".macos" for command in linux] == [
        command.id for command in macos
    ]
    assert [contract(command) for command in linux] == [
        contract(command) for command in macos
    ]


def test_each_matrix_family_receives_only_its_own_runner_cells() -> None:
    # tools/** selects both matrix families at once.
    outputs = proof_plan.family_outputs(PLAN, PLAN.select(["tools/proof_queue.py"]))
    assert "matrix" not in outputs
    unit = json.loads(outputs["python_unit_matrix"])["include"]
    assert [(entry["cell"], entry["runner"]) for entry in unit] == [
        ("linux-x86_64-py312-unit", "ubuntu-latest"),
        ("macos-arm64-py312-unit", "xcode-27"),
        ("macos-arm64-py312-compiled", "xcode-27"),
    ]
    for entry in unit:
        assert entry["family"] == "python_unit"
        commands = proof_plan._topological_commands(
            PLAN, family="python_unit", matrix_cell=entry["cell"]
        )
        assert [command.id for command in commands] == entry["command_ids"]
    portability = json.loads(outputs["platform_portability_matrix"])["include"]
    assert portability
    assert all(entry["family"] == "platform_portability" for entry in portability)


def test_local_matrix_family_requires_explicit_cell_when_host_has_two_jobs(
    monkeypatch,
) -> None:
    monkeypatch.setattr(proof_plan, "_normalized_os", lambda: "macos")
    monkeypatch.setattr(proof_plan, "_normalized_arch", lambda: "aarch64")
    with pytest.raises(ValueError) as error:
        proof_plan.host_matrix_cell(PLAN, "python_unit")
    assert str(error.value) == (
        "python_unit runs one job per matrix cell and no unique cell matches host "
        "macos/aarch64; pass --matrix-cell with one of: "
        "linux-x86_64-py312-unit (linux/x86_64), macos-arm64-py312-unit (macos/aarch64), "
        "macos-arm64-py312-compiled (macos/aarch64)"
    )
    monkeypatch.setattr(proof_plan, "_normalized_os", lambda: "linux")
    monkeypatch.setattr(proof_plan, "_normalized_arch", lambda: "x86_64")
    assert proof_plan.host_matrix_cell(PLAN, "python_unit") == "linux-x86_64-py312-unit"


@pytest.mark.parametrize("cpu_grant", [None, 4])
def test_ambiguous_local_family_refuses_before_execution_and_explicit_cell_runs(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    cpu_grant: int | None,
) -> None:
    executed: list[str] = []

    def record(
        _plan: proof_plan.ProofPlan,
        commands: Iterable[proof_plan.ProofCommand],
        _receipt: Path,
        *,
        granted_cpus: int | None,
    ) -> int:
        assert granted_cpus == cpu_grant
        executed.extend(command.id for command in commands)
        return 0

    monkeypatch.setattr(proof_plan, "execute_commands", record)
    monkeypatch.setattr(proof_plan, "_normalized_os", lambda: "macos")
    monkeypatch.setattr(proof_plan, "_normalized_arch", lambda: "aarch64")
    receipt = tmp_path / "receipt.json"
    args = ["--run-family", "python_unit", "--receipt", str(receipt)]
    if cpu_grant is not None:
        args.extend(("--cpu-grant", str(cpu_grant)))
    assert proof_plan.main(args) != 0
    assert not executed
    assert "pass --matrix-cell" in capsys.readouterr().err
    assert proof_plan.main([*args, "--matrix-cell", "macos-arm64-py312-compiled"]) == 0
    assert executed == [
        "python.unit.compiled-contracts.prepare.macos",
        "python.unit.compiled-contracts.macos",
    ]


def test_github_job_family_cannot_span_runners() -> None:
    families = tuple(
        replace(family, data={**family.data, "executor": "github-job"})
        if family.name == "python_unit"
        else family
        for family in PLAN.families
    )
    errors = replace(PLAN, families=families).validate()
    assert (
        "python_unit: a github-job runs every command on one runner, but its "
        "cells name ['ubuntu-latest', 'xcode-27']; use executor github-matrix"
    ) in errors


def test_matrix_job_must_consume_its_own_family_matrix(tmp_path) -> None:
    workflow = tmp_path / "ci.yml"
    workflow.write_text(
        (proof_plan.ROOT / ".github/workflows/ci.yml")
        .read_text(encoding="utf-8")
        .replace(
            "outputs.python_unit_matrix) }}", "outputs.platform_portability_matrix) }}"
        ),
        encoding="utf-8",
    )
    families = tuple(
        replace(family, data={**family.data, "workflow": str(workflow)})
        if family.name == "python_unit"
        else family
        for family in PLAN.families
    )
    errors = replace(PLAN, families=families).validate()
    assert (
        "python_unit: matrix workflow job does not contain 'matrix: "
        "${{ fromJSON(needs.classify-changes.outputs.python_unit_matrix) }}'"
    ) in errors


def test_matrix_family_budget_binds_each_cell() -> None:
    commands = tuple(
        replace(command, data={**command.data, "timeout_seconds": 2401})
        if command.id == "python.unit.harness.macos"
        else command
        for command in PLAN.commands
    )
    errors = replace(PLAN, commands=commands).validate()
    # Harness holds one Python slot until 2401 s; custody, binding,
    # frontend, CLI and surface fill the other until 2700 s. Runtime artifacts
    # then run on the first slot until 3001 s and linked-WASM smoke (120 s)
    # after them until 3121 s; the 120 s boundary ends at 2820 s on the
    # second. The dedicated compiled cell has its own 1800 s dependency
    # chain. Only ordinary Mac tooling exceeds its fixed cap.
    assert [error for error in errors if "timeout envelope" in error] == [
        "python_unit: projected resource-aware timeout envelope 3121s in matrix "
        "cell macos-arm64-py312-unit plus job reserve 60s exceeds GitHub job budget 2580s"
    ]


@pytest.mark.parametrize(
    ("family_name", "reserve"),
    [
        ("wasm", None),
        ("wasm", True),
        ("python_unit", 0),
        ("python_unit", -1),
        ("nightly_determinism", 1.5),
        ("nightly_determinism", "60"),
    ],
)
def test_job_reserve_requires_an_explicit_positive_integer(
    family_name, reserve
) -> None:
    def alter(family):
        if family.name != family_name:
            return family
        data = dict(family.data)
        if reserve is None:
            del data["job_reserve_seconds"]
        else:
            data["job_reserve_seconds"] = reserve
        return replace(family, data=data)

    plan = replace(
        PLAN,
        families=tuple(alter(family) for family in PLAN.families),
        scheduled_families=tuple(alter(family) for family in PLAN.scheduled_families),
    )
    assert (
        f"{family_name}: job_reserve_seconds must be a positive integer"
        in plan.validate()
    )


def test_job_reserve_is_not_a_workflow_wide_budget() -> None:
    families = tuple(
        replace(family, data={**family.data, "job_reserve_seconds": 60})
        if family.name == "formal"
        else family
        for family in PLAN.families
    )
    assert (
        "formal: job_reserve_seconds requires a modeled job"
        in replace(PLAN, families=families).validate()
    )


@pytest.mark.parametrize(
    ("command_id", "deadline", "expected_error"),
    [
        (
            "python.static.ty",
            300,
            "python_static: projected resource-aware timeout envelope 901s "
            "plus job reserve 60s exceeds GitHub job budget 960s",
        ),
        (
            "nightly.shards.profile-feedback",
            300,
            "nightly_shard_profile_feedback: projected resource-aware timeout "
            "envelope 301s plus job reserve 300s exceeds scheduled job budget 600s",
        ),
    ],
)
def test_command_schedule_cannot_consume_the_job_reserve(
    command_id, deadline, expected_error
) -> None:
    def at_deadline(value):
        return replace(
            PLAN,
            commands=tuple(
                replace(command, data={**command.data, "timeout_seconds": value})
                if command.id == command_id
                else command
                for command in PLAN.commands
            ),
        )

    # The selected command, existing sibling work and reserve fill the workflow cap.
    # One more second of command work consumes the reserved time.
    assert at_deadline(deadline).validate() == []
    assert at_deadline(deadline + 1).validate() == [expected_error]


def test_a_farm_family_names_no_github_job_and_its_cell_no_runner() -> None:
    family = next(f for f in PLAN.scheduled_families if f.name == "instruction_signal")
    cell = next(
        c
        for c in PLAN.matrix_cells
        if c.id == "linux-x86_64-py312-native-release-output"
    )
    assert family.data["executor"] == proof_plan.FARM_EXECUTOR
    assert "runner" not in cell.data

    def scheduled(name: str, **fields: object) -> proof_plan.ProofPlan:
        return replace(
            PLAN,
            scheduled_families=tuple(
                replace(f, data={**f.data, **fields}) if f.name == name else f
                for f in PLAN.scheduled_families
            ),
        )

    def cell_data(
        cell_id: str, update: Callable[[dict[str, str]], dict[str, str]]
    ) -> proof_plan.ProofPlan:
        return replace(
            PLAN,
            matrix_cells=tuple(
                replace(c, data=update(dict(c.data))) if c.id == cell_id else c
                for c in PLAN.matrix_cells
            ),
        )

    for field, value in (
        ("workflow", ".github/workflows/nightly.yml"),
        ("job", "nightly-prepare"),
        ("job_reserve_seconds", 60),
    ):
        assert (
            f"instruction_signal: a farm family has no GitHub {field}"
            in scheduled("instruction_signal", **{field: value}).validate()
        )
    assert any(
        "scheduled executor 'cloud'" in error
        for error in scheduled("instruction_signal", executor="cloud").validate()
    )
    # A GitHub scheduled family still names its workflow job.
    github = next(f for f in PLAN.scheduled_families if f.name == "nightly_determinism")
    without_job = replace(
        PLAN,
        scheduled_families=tuple(
            replace(f, data={k: v for k, v in f.data.items() if k != "job"})
            if f is github
            else f
            for f in PLAN.scheduled_families
        ),
    )
    assert "nightly_determinism: missing job" in without_job.validate()
    # A farm-only cell names no runner; every other cell names one.
    assert (
        "linux-x86_64-py312-native-release-output: a farm-only matrix cell names no runner"
        in cell_data(
            cell.id, lambda data: {**data, "runner": "ubuntu-latest"}
        ).validate()
    )
    assert (
        "linux-x86_64-py312-repository-policy: matrix cell missing non-empty runner"
        in cell_data(
            "linux-x86_64-py312-repository-policy",
            lambda data: {k: v for k, v in data.items() if k != "runner"},
        ).validate()
    )


def test_github_job_timeout_covers_resource_aware_dag_envelope() -> None:
    for family in PLAN.families:
        if family.data["executor"] != "github-job":
            continue
        envelope = PLAN.timeout_envelope(family.name)
        budget = int(family.data["timeout_minutes"]) * 60
        assert (
            envelope.projected_makespan_seconds
            + int(family.data["job_reserve_seconds"])
            <= budget
        )
        assert envelope.critical_path_seconds <= envelope.projected_makespan_seconds
        assert max(envelope.resource_capacity_floor_seconds.values()) <= (
            envelope.projected_makespan_seconds
        )

    # Both first-build fixtures may compile from an empty dependency cache.
    # On main they serialize under the same compiler resource; the unrelated
    # Python custody row runs beside them and cannot make either build warm.
    native_builds = [
        command
        for command in PLAN.commands
        if command.id
        in {
            "native.integration.bench-cli",
            "native.integration.capability-manifest",
            "native.integration.cli-smoke",
            "native.integration.metamorphic",
        }
    ]
    native_build_seconds = sum(
        int(command.data["timeout_seconds"]) for command in native_builds
    )
    native_envelope = PLAN.timeout_envelope("native_integration")
    assert native_envelope.projected_makespan_seconds == native_build_seconds
    assert (
        native_envelope.resource_capacity_floor_seconds["compiler-build-resource"]
        == native_build_seconds
    )

    repository_declared = sum(
        int(command.data["timeout_seconds"])
        for command in PLAN.commands
        if command.family == "repository_policy"
    )
    repository_budget = next(
        int(family.data["timeout_minutes"]) * 60
        for family in PLAN.families
        if family.name == "repository_policy"
    )
    assert repository_declared > repository_budget
    assert (
        PLAN.timeout_envelope("repository_policy").projected_makespan_seconds
        < repository_budget
    )

    families = tuple(
        replace(
            family,
            data={**family.data, "timeout_minutes": 1},
        )
        if family.name == "repository_policy"
        else family
        for family in PLAN.families
    )
    errors = replace(PLAN, families=families).validate()
    assert any(
        "repository_policy: projected resource-aware timeout envelope" in error
        for error in errors
    )


def test_toolchain_setup_projection_drift_is_rejected() -> None:
    policies = tuple(
        replace(
            policy,
            data={
                **policy.data,
                "setup_evidence": [
                    '.github/workflows/ci.yml::version: "not-the-uv-contract"'
                ],
            },
        )
        if policy.name == "uv"
        else policy
        for policy in PLAN.toolchain_policies
    )
    errors = replace(PLAN, toolchain_policies=policies).validate()
    assert any("uv: setup evidence token missing" in error for error in errors)


def test_toolchain_projection_names_one_closed_provider() -> None:
    def with_projection(name: str, projection: str) -> list[str]:
        policies = tuple(
            replace(policy, data={**policy.data, "projection": projection})
            if policy.name == name
            else policy
            for policy in PLAN.toolchain_policies
        )
        return replace(PLAN, toolchain_policies=policies).validate()

    assert not [error for error in PLAN.validate() if "projection" in error]
    assert any(
        "ld.lld: projection must be one of" in error
        for error in with_projection("ld.lld", "homebrew")
    )
    # A tool-release projection must name a release that tool_releases owns.
    assert any(
        "git: a tool-release projection needs its executable" in error
        for error in with_projection("git", "tool-release")
    )
    # The projection names the kind of release: npm runs on Node, Node is native.
    assert any(
        "npm: a tool-release projection needs its executable" in error
        and "as a native tool" in error
        for error in with_projection("npm", "tool-release")
    )
    assert any(
        "node: a runtime-tool-release projection needs its executable" in error
        and "as a runtime tool" in error
        for error in with_projection("node", "runtime-tool-release")
    )


def test_linker_process_helper_policy_requires_unique_basenames() -> None:
    policies = tuple(
        replace(
            policy,
            data={
                **policy.data,
                "linker_process_helpers": {"nested/link.exe": ["../vctip.exe"]},
            },
        )
        if policy.name == "rustc"
        else policy
        for policy in PLAN.toolchain_policies
    )
    errors = replace(PLAN, toolchain_policies=policies).validate()
    assert any("linker helper key must be a basename" in error for error in errors)


def test_linker_build_tool_policy_requires_typed_unique_basenames() -> None:
    policies = tuple(
        replace(
            policy,
            data={
                **policy.data,
                "linker_build_tools": {
                    "link.exe": {"nested/cl.exe": "compiler", "cl.exe": "compiler"}
                },
            },
        )
        if policy.name == "rustc"
        else policy
        for policy in PLAN.toolchain_policies
    )
    errors = replace(PLAN, toolchain_policies=policies).validate()
    assert any("must map unique basenames" in error for error in errors)


def test_cargo_toolchain_declares_complete_process_dependency_closure() -> None:
    cargo = next(policy for policy in PLAN.toolchain_policies if policy.name == "cargo")

    assert cargo.data["dependencies"] == ["rustc", "git", "kache"]
    assert PLAN.toolchain_closure(["cargo"]) == ("cargo", "rustc", "git", "kache")
    cargo_command = next(
        command for command in PLAN.commands if command.argv[:2] == ("cargo", "build")
    )
    required = PLAN.required_toolchains(cargo_command)
    assert set(required) == {*cargo_command.toolchains, "git", "kache"}
    assert len(required) == len(set(required))
    assert required.index("git") > required.index("cargo")
    rustc = next(policy for policy in PLAN.toolchain_policies if policy.name == "rustc")
    assert rustc.data["linker_build_tools"] == {
        "link.exe": {
            "cl.exe": "rust-build-c-compiler",
            "lib.exe": "rust-build-archiver",
        }
    }


@pytest.mark.parametrize(
    "consumer_id",
    ["wasm.compile.hello", "wasm.compile.comprehension", "wasm.compile.sieve"],
)
def test_wasm_backend_prewarm_admits_the_consumer_compiler(
    consumer_id: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    by_id = {command.id: command for command in PLAN.commands}
    prewarm = by_id["wasm.build.backend"]
    consumer = by_id[consumer_id]
    # Guest dev output does not select the host compiler's profile. The CLI
    # admission command owns that selection and its content/probe receipts;
    # bare Cargo output, even with matching features, cannot prewarm it.
    assert prewarm.argv[:5] == consumer.argv[:5]
    assert prewarm.argv[5:] == (
        "internal-backend-build",
        "--target",
        "wasm",
        "--json",
    )
    assert consumer.argv[consumer.argv.index("--target") + 1] == "wasm"
    assert consumer.argv[consumer.argv.index("--build-profile") + 1] == "dev"
    assert {"python", "uv", "rustc", "cargo", "ld.lld", "wasm-ld"}.issubset(
        PLAN.required_toolchains(prewarm)
    )
    dependency_order = [
        command.id
        for command in proof_plan._topological_commands(PLAN, command_id=consumer_id)
    ]
    assert dependency_order.index(prewarm.id) < dependency_order.index(consumer_id)
    assert (prewarm.data["timeout_budget"], prewarm.data["timeout_seconds"]) == (
        "cold",
        1200,
    )
    assert (consumer.data["timeout_budget"], consumer.data["timeout_seconds"]) == (
        "warm",
        300,
    )
    # Both entry points must inherit host-profile/session overrides identically
    # and the selected compiler wrapper while disabling the backend daemon.
    inherited = {
        "MOLT_BACKEND_PROFILE": "release",
        "MOLT_RELEASE_BACKEND_CARGO_PROFILE": "release-fast",
        "MOLT_SESSION_ID": "wasm-prewarm-test",
        "CARGO_TARGET_DIR": "/owned/cargo-target",
    }
    for name, value in inherited.items():
        monkeypatch.setenv(name, value)
    monkeypatch.setenv(RUST_COMPILER_CACHE_ENV, "off")
    monkeypatch.setenv("RUSTC_WRAPPER", "/opt/cache/operator-wrapper")
    monkeypatch.setenv("MOLT_BACKEND_DAEMON", "1")
    for command in (prewarm, consumer):
        environment, _policies = proof_plan._command_environment(
            PLAN,
            command,
            command.data["timeout_seconds"],
            environment=dict(os.environ),
            memory_limit=None,
        )
        assert {name: environment[name] for name in inherited} == inherited
        assert environment["RUSTC_WRAPPER"] == "/opt/cache/operator-wrapper"
        assert environment["MOLT_BACKEND_DAEMON"] == "0"


def test_wasm_python_consumers_share_prebuild_entrypoint_and_wrapper_selection(
    monkeypatch,
) -> None:
    rows = {row.id: row for row in PLAN.commands if row.family == "wasm"}
    expected_pytest_rows = {
        "wasm.host.runner-fixtures",
        "wasm.test.startup-lifecycle",
        "wasm.test.control-flow",
        "wasm.test.runtime-signatures",
        "wasm.integration.split-runtime",
        "wasm.integration.host-exports.gpu-kernel",
        "wasm.integration.host-boundaries",
        "wasm.integration.host-exports.gpu-bytes-ownership",
        "wasm.test.freestanding-e2e",
        "wasm.test.finally-pending-observer-parity.native",
        "wasm.test.finally-pending-observer-parity.wasm",
        "wasm.test.c-type-subclass-parity.native",
    }
    assert {
        name for name, row in rows.items() if "pytest" in row.argv
    } == expected_pytest_rows
    for name in expected_pytest_rows:
        assert rows[name].argv[:5] == (
            "python3",
            "tools/venv_exec.py",
            "python3",
            "-m",
            "pytest",
        )
    for name in (
        "wasm.build.backend",
        "wasm.build.native-backend",
        "wasm.build.shared-runtime",
        "wasm.build.split-runtime-release",
    ):
        assert rows[name].argv[:5] == (
            "python3",
            "tools/venv_exec.py",
            "python3",
            "-m",
            "molt.cli",
        )
    # The proof chooses a wrapper once; prebuild and consumer rows must not
    # silently erase that choice (mode off admits an operator wrapper).
    monkeypatch.setenv(RUST_COMPILER_CACHE_ENV, "off")
    monkeypatch.setenv("RUSTC_WRAPPER", "/selected/operator-wrapper")
    monkeypatch.setenv("CARGO_INCREMENTAL", "1")
    monkeypatch.setenv("MOLT_BUILD_PYTHON", "/selected/build-python")
    for row in rows.values():
        environment, _policies = proof_plan._command_environment(
            PLAN,
            row,
            row.data["timeout_seconds"],
            environment=dict(os.environ),
            memory_limit=None,
        )
        assert environment["RUSTC_WRAPPER"] == "/selected/operator-wrapper"
        assert environment.get("CARGO_INCREMENTAL") == "1"
        assert environment["MOLT_BUILD_PYTHON"] == "/selected/build-python"


def test_wasm_host_export_applications_have_independent_cold_partitions() -> None:
    expected: dict[str, tuple[str, set[str]]] = {
        "wasm.integration.host-exports.gpu-kernel": (
            "test_split_runtime_compiled_gpu_kernel_vector_add_matches_expected_output",
            set(),
        ),
        "wasm.integration.host-exports.gpu-bytes-ownership": (
            "test_split_runtime_host_export_bytes_survive_raw_temp_cleanup",
            set(),
        ),
    }
    rows = {
        row.id: row
        for row in PLAN.commands
        if row.id.startswith("wasm.integration.host-exports")
    }
    assert set(rows) == set(expected)
    for name, (test_name, runtime_dependencies) in expected.items():
        row = rows[name]
        assert row.argv[6] == f"tests/test_wasm_split_runtime.py::{test_name}"
        assert row.argv[7:] == ()
        assert row.data["timeout_budget"] == "cold"
        assert {"node", "wasi-clang"}.issubset(PLAN.required_toolchains(row))
        # Each program retains its own import closure. The GPU cells
        # compile their exact feature generation. Node needs no native host or
        # other runtime tier.
        assert set(row.dependencies) == {"wasm.build.backend", *runtime_dependencies}
        assert {
            selected.id
            for selected in proof_plan._topological_commands(PLAN, command_id=name)
        } == {name, "wasm.build.backend", *runtime_dependencies}

    # The whole regression file also executes the linked native WASM host.
    # Its existing host build joins the same shared cold application window.
    boundaries = next(
        row for row in PLAN.commands if row.id == "wasm.integration.host-boundaries"
    )
    assert boundaries.argv[6:] == (
        "tests/test_wasm_split_runtime.py::test_linked_host_export_attribute_error_does_not_return_none",
        "tests/test_wasm_split_runtime.py::test_split_runtime_host_export_calls_preserve_owned_results",
        "tests/test_wasm_split_runtime.py::test_split_runtime_host_export_struct_unpack_from_reads_u64",
        "tests/test_wasm_split_runtime.py::test_split_runtime_profile_json_emits_on_wasm",
        "tests/test_wasm_runtime_heavy_regressions.py",
    )
    assert boundaries.data["timeout_budget"] == "cold"
    assert set(boundaries.dependencies) == {
        "wasm.build.backend",
        "wasm.build.host",
        "wasm.build.shared-runtime",
    }
    assert {"node", "wasi-clang"}.issubset(PLAN.required_toolchains(boundaries))

    # The shared compiler resource serializes cold application rows. Allocate
    # their declared work in the existing job, without extending a child bound.
    compiler_seconds = sum(
        int(row.data["timeout_seconds"])
        for row in PLAN.commands
        if row.family == "wasm"
        and row.data["resource_class"] == "compiler-build-resource"
    )
    envelope = PLAN.timeout_envelope("wasm")
    assert envelope.projected_makespan_seconds == compiler_seconds
    assert (
        envelope.resource_capacity_floor_seconds["compiler-build-resource"]
        == compiler_seconds
    )
    family = next(family for family in PLAN.families if family.name == "wasm")
    assert int(family.data["timeout_minutes"]) * 60 >= (
        compiler_seconds + int(family.data["job_reserve_seconds"])
    )


def test_falcon_execution_contract_changes_select_existing_wasm_proof() -> None:
    for path in (
        "drivers/_shared/artifacts.py",
        "drivers/falcon/browser_webgpu/browser.js",
        "drivers/falcon/browser_webgpu/deploy.py",
        "drivers/cloudflare/thin_adapter/verify.py",
    ):
        assert "wasm" in {family.name for family in PLAN.select([path]).selected}, path
    assert "wasm" not in {
        family.name
        for family in PLAN.select(["drivers/falcon/browser_webgpu/README.md"]).selected
    }


def test_wasm_lifecycle_consumers_are_enrolled_with_required_node() -> None:
    rows = {row.id: row for row in PLAN.commands}
    startup = rows["wasm.test.startup-lifecycle"]
    assert set(startup.pytest_targets) == {
        "tests/test_wasm_startup_failures.py",
        "tests/test_wasm_optimization_imported_memory.py",
        "tests/test_generate_worker.py",
        "tests/test_browser_asset_closure.py",
        "tests/test_wasm_split_runtime.py::test_split_failure_retains_distinct_bytes_and_publication",
        "tests/test_wasm_split_runtime.py::test_split_runtime_size_record_is_content_addressed_evidence",
        "tests/test_wasm_browser_embed.py::test_browser_embed_keeps_raw_wasi_and_molt_error_domains_separate",
        "tests/test_driver_cloudflare_verify.py",
        "tests/test_driver_cloudflare_worker.py",
    }
    assert {"pr", "main"} <= set(startup.data["tiers"])
    assert {"node", "browser-acorn", "wasm-opt"} <= set(
        PLAN.required_toolchains(startup)
    )
    for receiver in (
        "tests/test_driver_cloudflare_verify.py",
        "tests/test_driver_cloudflare_worker.py",
    ):
        assert all(
            receiver not in command.argv
            for command in PLAN.commands
            if command.id.startswith("python.unit.surface-contracts")
        )
    assert not startup.dependencies
    runner = rows["wasm.host.runner-fixtures"]
    assert runner.dependencies == ("wasm.build.backend", "wasm.build.host")
    # The import-collection cases that validate WASM with the pinned
    # wasm-tools run here, where the job provisions it (HF-160).
    assert set(runner.pytest_targets) == {
        "tests/cli/test_cli_import_collection.py::test_backend_compile_stages_one_shot_output_into_cache",
        "tests/cli/test_cli_import_collection.py::test_cached_backend_artifact_validity_guard",
    }
    assert "wasm-tools" in PLAN.required_toolchains(runner)
    assert set(startup.pytest_targets).isdisjoint(runner.pytest_targets)
    for path in startup.pytest_targets:
        assert "wasm" in {
            family.name for family in PLAN.select([path.split("::", 1)[0]]).selected
        }
    split = rows["wasm.integration.split-runtime"]
    assert set(split.pytest_targets) == {
        "tests/test_wasm_split_runtime.py::TestSplitRuntimeArtifacts",
        "tests/test_wasm_split_runtime.py::TestWorkerJsContent",
        "tests/test_wasm_split_runtime.py::TestManifestJson",
        "tests/test_wasm_split_runtime.py::TestRuntimeCacheability",
        "tests/test_browser_vfs.py",
        "tests/test_wasm_size_tracking.py",
        "tests/test_wasm_vfs_e2e.py",
        # HF-699's synchronous-run DB parity, a strict expected failure.
        "tests/findings/test_wasm_browser_db_host_sync_run.py",
        # HF-867's attention backend gate, a strict expected failure.
        "tests/findings/test_wasm_browser_gpu_attention_backend.py",
    }
    assert "node" in PLAN.required_toolchains(split)
    assert split.evidence_outputs == ("proof-receipts/evidence/split-runtime",)
    assert any(
        "tests/test_wasm_split_runtime.py::test_split_failure_retains_distinct_bytes_and_publication"
        in command.pytest_targets
        for command in PLAN.commands
        if command.id == "wasm.test.startup-lifecycle"
    )
    assert {"pr", "main"} <= set(split.data["tiers"])
    assert "wasm.build.host" not in {
        row.id for row in proof_plan._topological_commands(PLAN, command_id=split.id)
    }


def test_native_backend_prewarm_precedes_finally_observer_native_consumer() -> None:
    by_id = {command.id: command for command in PLAN.commands}
    prewarm = by_id["wasm.build.native-backend"]
    wasm_prewarm = by_id["wasm.build.backend"]
    # The CLI admission entry point builds and admits the compiler the native
    # differential lanes select: Cranelift by name (`auto` follows the build
    # profile, LLVM for release), as the WASM prewarm does for WASM output.
    assert prewarm.argv[:5] == wasm_prewarm.argv[:5]
    assert prewarm.argv[5:] == (
        "internal-backend-build",
        "--target",
        "native",
        "--backend",
        "cranelift",
        "--json",
    )
    assert prewarm.data["env"] == {"MOLT_BACKEND_DAEMON": "0"}
    assert (prewarm.data["timeout_budget"], prewarm.data["timeout_seconds"]) == (
        "cold",
        1200,
    )
    assert not prewarm.dependencies
    consumer_id = "wasm.test.finally-pending-observer-parity.native"
    order = [
        command.id
        for command in proof_plan._topological_commands(PLAN, command_id=consumer_id)
    ]
    assert order.index(prewarm.id) < order.index(consumer_id)
    # The WASM leg compiles no native program, so it waits on no native build.
    assert prewarm.id not in {
        command.id
        for command in proof_plan._topological_commands(
            PLAN, command_id="wasm.test.finally-pending-observer-parity.wasm"
        )
    }


def test_finally_pending_parity_runs_each_target_in_its_own_budget() -> None:
    from tests import test_finally_pending_observer_parity as parity

    by_id = {command.id: command for command in PLAN.commands}
    (mark,) = [
        mark
        for mark in parity.test_finally_pending_observer_parity.pytestmark
        if mark.name == "parametrize"
    ]
    assert mark.args[0] == "target"
    native = {"wasm.build.native-backend"}
    wasm = {"wasm.build.backend", "wasm.build.host", "wasm.build.shared-runtime"}
    observer = "test_finally_pending_observer_parity"
    subclass = "test_subclass_of_c_type_parity"
    # Each row: its `-k` keyword, its one case and its prebuilds.
    rows = {
        "wasm.test.finally-pending-observer-parity.native": (
            "native",
            f"{observer}[native]",
            native,
        ),
        "wasm.test.finally-pending-observer-parity.wasm": (
            "wasm",
            f"{observer}[wasm]",
            wasm,
        ),
        "wasm.test.c-type-subclass-parity.native": (
            "subclass_of_c_type",
            subclass,
            native,
        ),
    }
    cases = [*(f"{observer}[{target}]" for target in mark.args[1]), subclass]
    assert sorted(cases) == sorted(case for _, case, _ in rows.values())
    assert [name for name in vars(parity) if name.startswith("test_")] == [
        observer,
        subclass,
    ]
    for command_id, (keyword, own_case, prebuilds) in rows.items():
        # `-k` matches substrings of the module, function and parameter names,
        # so each row's keyword must name its own case and no other.
        assert [case for case in cases if keyword in f"{parity.__name__}::{case}"] == [
            own_case
        ]
        row = by_id[command_id]
        # One case per row: a sibling's cold build can never spend this row's
        # budget. The file has no other test, so the `-k` selections partition
        # it exactly. The executed argv runs the prefix, then the declared
        # targets.
        assert row.argv[6:] == (
            "-k",
            keyword,
            "tests/test_finally_pending_observer_parity.py",
        )
        assert (row.data["timeout_budget"], row.data["timeout_seconds"]) == (
            "integration",
            600,
        )
        assert {
            command.id
            for command in proof_plan._topological_commands(PLAN, command_id=row.id)
        } == {row.id, *prebuilds}
    assert "wasm.test.finally-pending-observer-parity" not in by_id


def test_runtime_import_conformance_receivers_execute_both_targets() -> None:
    from tools.compat import test_policy

    row = next(
        row for row in PLAN.commands if row.id == "wasm.test.runtime-import-conformance"
    )
    receivers = (
        "tests/differential/basic/from_import_missing_name.py",
        "tests/differential/stdlib/cpython312plus_api_gap_submodule_encodings_oem_87baaa74.py",
        "tests/differential/stdlib/cpython312plus_api_gap_submodule_encodings_mbcs_35072d4b.py",
    )
    assert row.argv[:4] == (
        "python3",
        "tools/venv_exec.py",
        "python3",
        "tests/molt_diff.py",
    )
    assert row.argv[-3:] == receivers
    json_receiver = "tests/differential/stdlib/json_encoder_hooks.py"
    assert row.argv[-4] == json_receiver
    fixture_list = "tests/fixtures/reconstructed_functions/TESTS.txt"
    assert row.argv[row.argv.index("--files-from") + 1] == fixture_list
    root = Path(__file__).resolve().parents[1]
    fixture_receivers = test_policy.read_test_list(root / fixture_list)
    assert fixture_receivers == tuple(
        f"tests/fixtures/reconstructed_functions/{route}/main.py"
        for route in (
            "function-dict",
            "function-missing",
            "function-helper-missing",
            "shared-return",
            "nested-def",
            "nested-lambda",
            "replace-globals",
            "replace-builtins",
        )
    )
    assert not row.evidence_outputs
    assert row.data["env"]["MOLT_DIFF_MEASURE_RSS"] == "0"
    assert "MOLT_DIFF_RESULTS_JSONL" not in row.data["env"]
    assert "--json-output" not in row.argv
    assert "--log-aggregate" not in row.argv
    assert "--json" in row.argv
    for option, value in (
        ("--target", "native,wasm"),
        ("--jobs", "1"),
        ("--build-profile", "dev"),
        ("--stdlib-profile", "full"),
        ("--evidence-dir", "runtime-import"),
    ):
        assert row.argv[row.argv.index(option) + 1] == value
    # One runner invocation declares the complete execution selection. First
    # outcomes are terminal under the runner contract, without recovery flags.
    assert {token for token in row.argv if token.startswith("--")} == {
        "--compiler-profile",
        "--build-profile",
        "--stdlib-profile",
        "--target",
        "--jobs",
        "--files-from",
        "--evidence-dir",
        "--json",
    }
    assert "--warm-cache" not in row.argv
    assert not row.dependencies
    assert [
        command.id
        for command in proof_plan._topological_commands(PLAN, command_id=row.id)
    ] == [row.id]
    assert {"node", "ld.lld", "wasm-ld", "wasm-tools", "wasi-clang"} <= set(
        PLAN.required_toolchains(row)
    )
    assert {"pr", "main"} <= set(row.data["tiers"])
    assert row.data["resource_class"] == "compiler-build-resource"
    assert row.data["timeout_budget"] == "cold"
    assert "wasm" in {family.name for family in PLAN.select([fixture_list]).selected}
    for receiver in (*receivers, json_receiver, *fixture_receivers):
        assert "wasm" in {family.name for family in PLAN.select([receiver]).selected}
        metadata = test_policy.parse_metadata(root / receiver)
        # The runner's ordinary expectation policy cannot turn one of these
        # required semantic failures into xfail, skip, or approximate stdout.
        assert not metadata.expect_molt_fail
        assert metadata.stdout_mode == "exact"
        for backend in ("native", "wasm"):
            assert (
                test_policy.exclusion_reason(
                    metadata,
                    python_version=(3, 12),
                    platform_tags={"linux", "posix"},
                    architecture="x86_64",
                    backend=backend,
                )
                is None
            )


def test_wasm_e2e_commands_bind_complete_child_toolchain_closure() -> None:
    by_id = {command.id: command for command in PLAN.commands}
    freestanding = by_id["wasm.test.freestanding-e2e"]
    native = by_id["wasm.test.finally-pending-observer-parity.native"]
    wasm = by_id["wasm.test.finally-pending-observer-parity.wasm"]

    assert freestanding.argv[-1] == "tests/test_wasm_freestanding.py"
    assert {"python", "uv", "rustc", "cargo", "wasm-ld", "wasm-tools"}.issubset(
        PLAN.required_toolchains(freestanding)
    )
    for row, target in ((native, "native"), (wasm, "wasm")):
        assert row.argv[-3:] == (
            "-k",
            target,
            "tests/test_finally_pending_observer_parity.py",
        )
    assert {"clang", "lld-link"}.issubset(PLAN.required_toolchains(native))
    assert {"clang", "lld-link", "wasm-ld", "wasm-tools"}.issubset(
        PLAN.required_toolchains(wasm)
    )
    harness = by_id["python.unit.harness"]
    assert "tests/test_finally_pending_observer_harness.py" in harness.argv
    assert "tests/test_finally_pending_observer_parity.py" not in harness.argv


def test_git_toolchain_declares_lossless_process_image_probe() -> None:
    git = next(policy for policy in PLAN.toolchain_policies if policy.name == "git")

    assert git.data["process_image_probes"] == [["--version"]]


def test_uv_toolchain_declares_platform_process_image_probe() -> None:
    from molt.tool_releases import tool_release

    uv = next(policy for policy in PLAN.toolchain_policies if policy.name == "uv")
    assert uv.projection == "tool-release"
    assert uv.data["setup_value"] == tool_release("uv").version

    assert uv.data["version_args"] == ["--version"]
    # Catalogue-only listing detects the host platform without discovering or
    # installing an interpreter, selecting a minor, or enabling network access.
    assert uv.data["process_image_probes"] == [
        [
            "--offline",
            "--no-config",
            "--managed-python",
            "python",
            "list",
            "--only-downloads",
        ]
    ]


@pytest.mark.parametrize("toolchain", ["git", "uv"])
@pytest.mark.parametrize("probes", [[], [[]], [[""]], [["--version"], ["--version"]]])
def test_toolchain_process_image_probes_fail_closed(
    probes: list[list[str]], toolchain: str
) -> None:
    policies = tuple(
        replace(policy, data={**policy.data, "process_image_probes": probes})
        if policy.name == toolchain
        else policy
        for policy in PLAN.toolchain_policies
    )

    if probes == []:
        assert not any(
            "process_image_probes" in error
            for error in replace(PLAN, toolchain_policies=policies).validate()
        )
    else:
        assert any(
            "process_image_probes" in error
            for error in replace(PLAN, toolchain_policies=policies).validate()
        )


@pytest.mark.parametrize(
    ("dependencies", "expected"),
    [
        (["missing-toolchain"], "unknown toolchain dependency"),
        (["cargo"], "toolchain dependency cycle"),
    ],
)
def test_toolchain_dependency_graph_fails_closed(
    dependencies: list[str], expected: str
) -> None:
    policies = tuple(
        replace(policy, data={**policy.data, "dependencies": dependencies})
        if policy.name == "cargo"
        else policy
        for policy in PLAN.toolchain_policies
    )

    assert any(
        expected in error
        for error in replace(PLAN, toolchain_policies=policies).validate()
    )


def test_node_policy_pins_the_tool_release() -> None:
    policy = next(policy for policy in PLAN.toolchain_policies if policy.name == "node")
    version = tool_releases.tool_release("node").version
    assert policy.data["setup_value"] == version
    assert re.fullmatch(str(policy.data["version_pattern"]), f"v{version}")
    assert not re.fullmatch(str(policy.data["version_pattern"]), f"v{version}1")
    assert (
        f'config/tool_releases.toml::version = "{version}"'
        in policy.data["setup_evidence"]
    )


def test_wasm_tools_identity_accepts_only_pinned_release_build_metadata() -> None:
    policy = next(
        policy for policy in PLAN.toolchain_policies if policy.name == "wasm-tools"
    )
    pattern = str(policy.data["version_pattern"])

    version = tool_releases.tool_release("wasm-tools").version
    assert policy.data["setup_value"] == version
    assert re.fullmatch(pattern, f"wasm-tools {version}")
    assert re.fullmatch(pattern, f"wasm-tools {version} (7fc33f279 2026-09-10)")
    assert not re.fullmatch(pattern, f"wasm-tools {version}1")
    assert not re.fullmatch(pattern, f"wasm-tools {version} (local build)")


def test_source_extension_toolchain_requires_target_context_capture() -> None:
    policy = next(
        policy
        for policy in PLAN.toolchain_policies
        if policy.name == "source-extension"
    )

    assert policy.identity_kind == "target-derived"
    assert policy.data["identity_provider"] == "source-extension"
    assert "identity_kind" not in policy.data
    assert "setup_value" not in policy.data
    assert "executable" not in policy.data
    assert "version_args" not in policy.data
    with pytest.raises(ValueError, match="requires target-context capture"):
        proof_plan._version_fingerprint(
            policy, environment=os.environ, python_executable=Path(sys.executable)
        )
    with pytest.raises(ValueError, match="requires target-context capture"):
        proof_plan.toolchain_fingerprints(
            PLAN.toolchain_policies,
            ("source-extension",),
            environment=os.environ,
            python_executable=Path(sys.executable),
        )


def test_toolchain_documentation_projects_provider_and_executable_contracts() -> None:
    markdown = gen_proof_plan._markdown_projection(PLAN)
    for policy in PLAN.toolchain_policies:
        data = policy.data
        prefix = f"| `{policy.name}` | `{policy.identity_kind}` | "
        if policy.identity_kind == "group":
            assert prefix in markdown
            for member in data["members"]:
                assert f"`{member}`" in markdown
            continue
        if policy.identity_kind == "target-derived":
            row = (
                prefix
                + f"`{data['identity_provider']}` | `{data['version_pattern']}` | "
                "— | — | — |"
            )
            assert "setup_value" not in data
        else:
            row = (
                prefix
                + (
                    f"`compiler:{data['compiler_tool_selector']}`"
                    if data.get("compiler_tool_selector") is not None
                    else "—"
                )
                + f" | `{data['version_pattern']}` | "
                f"`{data.get('probe_cwd', '.')}` | `{data['setup_value']}` | "
                f"{len(data['setup_evidence'])} |"
            )
        assert row in markdown.splitlines()
    projection = json.loads(gen_proof_plan._json_projection(PLAN))
    assert projection["toolchain_policies"] == [
        policy.data for policy in PLAN.toolchain_policies
    ]


@pytest.mark.parametrize(
    ("updates", "expected"),
    [
        ({"identity_kind": "target-derived"}, "must not declare identity_kind"),
        ({"identity_provider": "ambient"}, "identity_provider must be one of"),
        ({"executable": "cc"}, "must not declare executable"),
        ({"version_args": ["--version"]}, "must not declare version_args"),
        ({"setup_value": "target-derived"}, "must not declare setup_value"),
    ],
)
def test_target_derived_toolchain_rejects_executable_probe_fields(
    updates: dict[str, object], expected: str
) -> None:
    policies = tuple(
        replace(policy, data={**policy.data, **updates})
        if policy.name == "source-extension"
        else policy
        for policy in PLAN.toolchain_policies
    )

    assert any(
        error.startswith("source-extension:") and expected in error
        for error in replace(PLAN, toolchain_policies=policies).validate()
    )


def test_executable_toolchain_requires_non_empty_version_probe() -> None:
    policies = tuple(
        replace(
            policy,
            data={
                key: value
                for key, value in policy.data.items()
                if key != "version_args"
            },
        )
        if policy.name == "uv"
        else policy
        for policy in PLAN.toolchain_policies
    )

    assert (
        "uv: executable identity requires non-empty version_args"
        in replace(PLAN, toolchain_policies=policies).validate()
    )


@pytest.mark.parametrize("selector", [True, "yes", 1])
def test_selected_version_requires_typed_resolver_contract(selector):
    policies = tuple(
        replace(p, data={**p.data, "version_from_content_path": selector})
        if p.name == "uv"
        else p
        for p in PLAN.toolchain_policies
    )
    assert (
        "uv: selected version requires a typed content resolver"
        in replace(PLAN, toolchain_policies=policies).validate()
    )


def test_explicit_selection_is_independent_of_version_image_choice():
    canonical = proof_plan.ToolchainPolicy(
        "canonical",
        {
            "executable": "launcher",
            "version_from_content_path": True,
            "content_path_command": ["selector", "current"],
        },
    )
    assert canonical.inferred_executable == "launcher"
    selected = replace(canonical, data={**canonical.data, "selection_only": True})
    assert selected.inferred_executable is None


@pytest.mark.parametrize("selector", [True, False, "yes", 1])
def test_explicit_selection_controls_inference_without_changing_executable_identity(
    selector,
):
    policies = tuple(
        replace(p, data={**p.data, "selection_only": selector}) if p.name == "uv" else p
        for p in PLAN.toolchain_policies
    )
    errors = replace(PLAN, toolchain_policies=policies).validate()
    if type(selector) is bool:
        assert errors == []
        selected = next(policy for policy in policies if policy.name == "uv")
        assert selected.inferred_executable == (None if selector else "uv")
    else:
        assert "uv: selection_only must be a boolean" in errors


def test_static_command_rejects_target_derived_toolchain() -> None:
    command = PLAN.commands[0]
    commands = tuple(
        replace(
            candidate,
            data={
                **candidate.data,
                "toolchains": [*candidate.toolchains, "source-extension"],
            },
        )
        if candidate.id == command.id
        else candidate
        for candidate in PLAN.commands
    )

    assert any(
        error.startswith(f"{command.id}: static command cannot use target-derived")
        for error in replace(PLAN, commands=commands).validate()
    )


def test_compiler_build_commands_use_shared_timeout_budgets() -> None:
    compiler_commands = [
        command
        for command in PLAN.commands
        if command.data["resource_class"] == "compiler-build-resource"
    ]
    assert compiler_commands
    assert all(command.data.get("timeout_budget") for command in compiler_commands)
    assert {
        command.id: (command.data["timeout_budget"], command.data["timeout_seconds"])
        for command in compiler_commands
        if command.id
        in {
            "wasm.build.host",
            "native.integration.bench-cli",
            "native.integration.capability-manifest",
            "rust.clippy.wasi32",
            "rust.test.default-truth",
            "llvm.build.backend",
        }
    } == {
        "wasm.build.host": ("cold", 1200),
        "native.integration.bench-cli": ("cold", 1200),
        "native.integration.capability-manifest": ("cold", 1200),
        "rust.clippy.wasi32": ("cold", 1200),
        "rust.test.default-truth": ("suite", 1800),
        "llvm.build.backend": ("cold", 1200),
    }
    for command in compiler_commands:
        environment, _applied = proof_plan._command_environment(
            PLAN,
            command,
            int(command.data["timeout_seconds"]),
            environment=dict(os.environ),
            memory_limit=None,
        )
        assert environment[PROOF_COMMAND_TIMEOUT_ENV] == str(
            command.data["timeout_seconds"]
        )


def test_compiler_build_command_cannot_restore_an_explicit_timeout_lane() -> None:
    commands = tuple(
        replace(
            command,
            data={
                **command.data,
                "timeout_budget": None,
                "timeout_seconds": 300,
            },
        )
        if command.id == "wasm.build.host"
        else command
        for command in PLAN.commands
    )

    errors = replace(PLAN, commands=commands).validate()

    assert "wasm.build.host: compiler-build-resource requires timeout_budget" in errors


def test_command_cannot_override_owning_proof_timeout_environment() -> None:
    commands = tuple(
        replace(
            current,
            data={
                **current.data,
                "env": {PROOF_COMMAND_TIMEOUT_ENV: "1"},
            },
        )
        if current.id == "wasm.build.host"
        else current
        for current in PLAN.commands
    )

    errors = replace(PLAN, commands=commands).validate()

    assert f"wasm.build.host: env cannot override {PROOF_COMMAND_TIMEOUT_ENV}" in errors


@pytest.mark.parametrize(
    ("probe_cwd", "expected"),
    [
        ("./formal/lean", "canonical repository-relative directory"),
        ("../outside", "canonical repository-relative directory"),
        ("formal/does-not-exist", "must resolve inside the repository"),
        ("formal/lean/lean-toolchain", "is not a directory"),
    ],
)
def test_toolchain_probe_cwd_is_existing_repo_contained_directory(
    probe_cwd: str, expected: str
) -> None:
    policies = tuple(
        replace(policy, data={**policy.data, "probe_cwd": probe_cwd})
        if policy.name == "lean"
        else policy
        for policy in PLAN.toolchain_policies
    )
    errors = replace(PLAN, toolchain_policies=policies).validate()
    assert any(
        error.startswith("lean: probe_cwd") and expected in error for error in errors
    )


def test_lean_toolchain_probe_cwd_is_project_authority() -> None:
    lean = next(policy for policy in PLAN.toolchain_policies if policy.name == "lean")
    assert lean.data["probe_cwd"] == "formal/lean"
    assert lean.data["setup_evidence"] == [
        f"formal/lean/lean-toolchain::leanprover/lean4:v{lean.data['setup_value']}",
        '.github/actions/setup-lean/action.yml::toolchain install "$toolchain"',
        ".github/workflows/formal.yml::uses: ./.github/actions/setup-lean",
    ]


@pytest.mark.parametrize("name", ["wasm-ld", "llvm-nm", "ld.lld"])
def test_toolchain_fingerprint_selects_sdk_only_for_declared_wasm_role(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, name: str
) -> None:
    import molt.llvm_toolchain as llvm_toolchain

    selected = tmp_path / name
    selected.write_bytes(b"selected role bytes")
    policy = next(policy for policy in PLAN.toolchain_policies if policy.name == name)
    monkeypatch.setenv("MOLT_WASM_LD", str(selected))
    monkeypatch.setenv("MOLT_LLVM_NM", "not-the-native-reader")
    selections = []

    def sdk_role(root, role, *, environ):
        assert name == "wasm-ld"
        assert root == proof_plan.ROOT and role == "wasm-ld"
        assert environ["MOLT_WASM_LD"] == str(selected)
        selections.append("sdk")
        return selected

    def native_role(requested, *, environment, cwd=None):
        assert name != "wasm-ld", "SDK role must not resolve through native PATH"
        assert requested == name
        selections.append("native")
        return Path(selected)

    monkeypatch.setattr(llvm_toolchain, "resolve_wasi_sdk_tool", sdk_role)
    monkeypatch.setattr(proof_plan, "find_executable", native_role)
    commands = []

    def run(command, **_kwargs):
        commands.append(command)
        version = "22.1.0" if name == "wasm-ld" else "22.1.8"
        banner = f"LLVM version {version}" if name == "llvm-nm" else f"LLD {version}"
        return subprocess.CompletedProcess(command, 0, banner, "")

    install_module_view(monkeypatch, "subprocess", subprocess, toolchain_probe, run=run)
    actual = proof_plan._version_fingerprint(
        policy, environment=os.environ, python_executable=Path(sys.executable)
    )
    assert actual is not None
    assert actual["path"] == str(selected)
    assert (
        actual["executable_sha256"]
        == hashlib.sha256(b"selected role bytes").hexdigest()
    )
    assert commands == [[str(selected), "--version"]]
    assert selections == (["sdk"] if name == "wasm-ld" else ["native"])


def test_missing_sdk_role_is_a_toolchain_preflight_error(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import molt.llvm_toolchain as llvm_toolchain

    def missing(*_args, **_kwargs):
        raise llvm_toolchain.LlvmToolchainConfigError("provision SDK explicitly")

    monkeypatch.setattr(llvm_toolchain, "resolve_wasi_sdk_tool", missing)
    monkeypatch.setattr(
        proof_plan, "find_executable", lambda *_a, **_k: pytest.fail("no PATH fallback")
    )
    with pytest.raises(
        ValueError, match="wasm-ld toolchain selection failed.*provision SDK explicitly"
    ):
        proof_plan.toolchain_fingerprints(
            PLAN.toolchain_policies,
            ("wasm-ld",),
            environment=os.environ,
            python_executable=Path(sys.executable),
        )


def test_toolchain_content_and_version_probes_share_declared_cwd(monkeypatch) -> None:
    keep_probe_commands_as_written(monkeypatch)
    policy = proof_plan.ToolchainPolicy(
        "probe",
        {
            "executable": "probe",
            "probe_cwd": "formal/lean",
            "version_args": ["--version"],
            "version_pattern": r"version 4\.28\.0",
            "content_path_command": ["probe-content"],
        },
    )
    calls: list[tuple[tuple[str, ...], Path]] = []

    def fake_run(argv, *, cwd, **_kwargs):
        command = tuple(argv)
        calls.append((command, cwd))
        output = (
            "lean-toolchain\n"
            if command == ("probe-content",)
            else f"Lean (version {_LEAN_PIN})\n"
        )
        return subprocess.CompletedProcess(argv, 0, output)

    monkeypatch.setattr(
        proof_plan,
        "find_executable",
        lambda _command, *, environment, cwd=None: Path(sys.executable),
    )
    install_module_view(
        monkeypatch, "subprocess", subprocess, toolchain_probe, run=fake_run
    )

    fingerprint = proof_plan._version_fingerprint(
        policy, environment=os.environ, python_executable=Path(sys.executable)
    )
    expected_cwd = (proof_plan.ROOT / "formal/lean").resolve()
    assert fingerprint is not None
    assert calls == [
        (("probe-content",), expected_cwd),
        ((sys.executable, "--version"), expected_cwd),
    ]
    assert fingerprint["probe_cwd"] == "formal/lean"
    assert fingerprint["content_path"] == str(
        (expected_cwd / "lean-toolchain").resolve()
    )


def test_toolchain_content_probe_ignores_provisioner_stderr(
    tmp_path: Path, monkeypatch
) -> None:
    keep_probe_commands_as_written(monkeypatch)
    content = tmp_path / "canonical-tool"
    content.write_bytes(b"canonical payload")
    policy = proof_plan.ToolchainPolicy(
        "probe",
        {
            "executable": "probe",
            "version_args": ["--version"],
            "version_pattern": r"probe 1\.0",
            "content_path_command": ["probe-content"],
        },
    )

    def fake_run(argv, **_kwargs):
        if tuple(argv) == ("probe-content",):
            return subprocess.CompletedProcess(
                argv,
                0,
                f"{content}\n",
                "info: syncing freshly provisioned toolchain\n",
            )
        return subprocess.CompletedProcess(argv, 0, "probe 1.0\n", "")

    monkeypatch.setattr(
        proof_plan,
        "find_executable",
        lambda _command, *, environment, cwd=None: Path(sys.executable),
    )
    install_module_view(
        monkeypatch, "subprocess", subprocess, toolchain_probe, run=fake_run
    )

    fingerprint = proof_plan._version_fingerprint(
        policy, environment=os.environ, python_executable=Path(sys.executable)
    )
    assert fingerprint is not None
    assert fingerprint["content_path"] == str(content.resolve())
    assert (
        fingerprint["executable_sha256"]
        == hashlib.sha256(b"canonical payload").hexdigest()
    )


@pytest.mark.parametrize(
    "failure,expected_cause",
    [
        ("exit", "exit status 23"),
        ("missing-command", "FileNotFoundError"),
        ("timeout", f"timed out after {toolchain_probe.PROBE_TIMEOUT_S}s"),
        ("empty-path", "exactly one non-empty line"),
        ("multiple-paths", "exactly one non-empty line"),
        ("missing-path", "invalid resolved path (FileNotFoundError)"),
    ],
)
def test_toolchain_content_probe_failure_preserves_selection_cause(
    tmp_path: Path, monkeypatch, failure: str, expected_cause: str
) -> None:
    scripts = {
        "exit": "import sys; print('partial-path'); print('selector-denied', file=sys.stderr); sys.exit(23)",
        "timeout": "pass",
        "empty-path": "pass",
        "multiple-paths": "print('first-path'); print('second-path')",
        "missing-path": f"print({str(tmp_path / 'absent-image')!r})",
    }
    command = (
        [str(tmp_path / "missing-selector")]
        if failure == "missing-command"
        else [sys.executable, "-B", "-I", "-S", "-c", scripts[failure]]
    )
    policy = proof_plan.ToolchainPolicy(
        "selected-runtime",
        {
            "executable": sys.executable,
            "version_args": ["--version"],
            "version_pattern": r"^Python ",
            "python_identity_role": "runtime",
            "content_path_command": command,
        },
        tmp_path,
    )
    calls = []
    original_run = toolchain_probe.subprocess.run

    def run(argv, **kwargs):
        calls.append(list(argv))
        assert list(argv) == command, "failure must not launch a version fallback"
        assert (
            kwargs["cwd"] == tmp_path
            and kwargs["timeout"] == toolchain_probe.PROBE_TIMEOUT_S
        )
        if failure == "timeout":
            # TimeoutExpired may carry bytes even when text=True. Preserve its
            # partial observations without sleeping through the real deadline.
            raise subprocess.TimeoutExpired(
                argv,
                toolchain_probe.PROBE_TIMEOUT_S,
                output=b"partial-\xffpath\n",
                stderr=b"selector-lock\n",
            )
        return original_run(argv, **kwargs)

    install_module_view(monkeypatch, "subprocess", subprocess, toolchain_probe, run=run)
    monkeypatch.setattr(
        proof_plan,
        "capture_selected_python_runtime",
        lambda *_args, **_kwargs: pytest.fail("a failed resolver has no runtime image"),
    )
    with pytest.raises(ValueError) as caught:
        proof_plan._version_fingerprint(
            policy, environment=os.environ, python_executable=Path(sys.executable)
        )
    message = str(caught.value)
    assert "selected-runtime: content resolver failed" in message
    assert expected_cause in message
    assert f"argv={command!r}" in message and f"cwd={str(tmp_path)!r}" in message
    assert "stdout=" in message and "stderr=" in message
    if failure == "exit":
        assert "partial-path" in message and "selector-denied" in message
    elif failure == "timeout":
        assert "partial-\ufffdpath" in message and "selector-lock" in message
    elif failure == "multiple-paths":
        assert "first-path\\nsecond-path" in message
    assert "runtime build Python is unavailable" not in message
    assert calls == [command]


def test_toolchain_content_probe_failure_bounds_both_output_excerpts(
    tmp_path: Path, monkeypatch
) -> None:
    keep_probe_commands_as_written(monkeypatch)
    command = ["selected-content"]
    policy = proof_plan.ToolchainPolicy(
        "large-diagnostic",
        {
            "executable": sys.executable,
            "version_args": ["--version"],
            "content_path_command": command,
        },
        tmp_path,
    )

    def run(argv, **_kwargs):
        assert list(argv) == command
        return subprocess.CompletedProcess(
            argv,
            17,
            "stdout-head:" + "x" * 10_000 + ":stdout-tail",
            "stderr-head:" + "y" * 10_000 + ":stderr-tail",
        )

    install_module_view(monkeypatch, "subprocess", subprocess, toolchain_probe, run=run)
    with pytest.raises(ValueError) as caught:
        proof_plan._version_fingerprint(
            policy, environment=os.environ, python_executable=Path(sys.executable)
        )
    message = str(caught.value)
    assert "exit status 17" in message
    for boundary in ("stdout-head:", ":stdout-tail", "stderr-head:", ":stderr-tail"):
        assert boundary in message
    assert "<omitted " in message
    assert "x" * 3000 not in message
    assert len(message) < 6000, (
        "two failed streams must not flood prerequisite diagnostics"
    )


@pytest.mark.parametrize(
    "failure,expected_cause",
    [
        ("exit", "exit status 23"),
        ("launch", "FileNotFoundError"),
        ("timeout", f"timed out after {toolchain_probe.PROBE_TIMEOUT_S}s"),
    ],
)
def test_toolchain_version_probe_failure_preserves_selection_cause(
    tmp_path: Path, monkeypatch, failure: str, expected_cause: str
) -> None:
    version_args = (
        ["-B", "-I", "-S", "-c", "import sys; print('selected 1.0'); sys.exit(23)"]
        if failure == "exit"
        else ["--version"]
    )
    policy = proof_plan.ToolchainPolicy(
        "selected-image",
        {
            "executable": sys.executable,
            "version_args": version_args,
            "version_pattern": r"^selected 1\.0$",
        },
        tmp_path,
    )
    command = [sys.executable, *version_args]
    calls = []
    original_run = toolchain_probe.subprocess.run

    def run(argv, **kwargs):
        calls.append(list(argv))
        assert list(argv) == command
        assert (
            kwargs["cwd"] == tmp_path
            and kwargs["timeout"] == toolchain_probe.PROBE_TIMEOUT_S
        )
        assert kwargs["stderr"] == subprocess.STDOUT
        if failure == "launch":
            raise FileNotFoundError(2, "selected image disappeared", argv[0])
        if failure == "timeout":
            raise subprocess.TimeoutExpired(
                argv, toolchain_probe.PROBE_TIMEOUT_S, output=b"partial-\xffversion\n"
            )
        return original_run(argv, **kwargs)

    install_module_view(monkeypatch, "subprocess", subprocess, toolchain_probe, run=run)
    with pytest.raises(ValueError) as caught:
        proof_plan.toolchain_fingerprints(
            (policy,),
            (policy.name,),
            environment=os.environ,
            python_executable=Path(sys.executable),
        )
    message = str(caught.value)
    assert "selected-image: version query failed" in message
    assert expected_cause in message
    assert f"argv={command!r}" in message and f"cwd={str(tmp_path)!r}" in message
    assert "stdout=" in message and "stderr=None" in message
    if failure == "exit":
        # A matching banner cannot admit an image whose probe failed.
        assert "selected 1.0" in message
    elif failure == "launch":
        assert "selected image disappeared" in message
    else:
        assert "partial-\ufffdversion" in message
    assert "unavailable:" not in message
    assert calls == [command]


@pytest.mark.parametrize("stage", ["content resolver", "version query"])
def test_toolchain_probe_environment_rejection_retains_selected_context(
    tmp_path, monkeypatch, stage
):
    command = ["selected-tool", "--version"]
    environment = {"SELECTED_POLICY": "refused"}

    def reject(argv, env, *, cwd):
        assert argv == command and env is environment and cwd == tmp_path
        raise ValueError("selected environment refused")

    monkeypatch.setattr(toolchain_probe, "cargo_subprocess_environment", reject)
    install_module_view(
        monkeypatch,
        "subprocess",
        subprocess,
        toolchain_probe,
        run=lambda *_a, **_k: pytest.fail("a rejected environment must not launch"),
    )
    with pytest.raises(ValueError) as caught:
        toolchain_probe.run_toolchain_probe(
            "selected-image",
            command,
            stage=stage,
            cwd=tmp_path,
            environment=environment,
        )
    message = str(caught.value)
    assert f"selected-image: {stage} failed" in message
    assert "ValueError: selected environment refused" in message
    assert f"argv={command!r}" in message and f"cwd={str(tmp_path)!r}" in message


def test_toolchain_probe_sibling_stage_failures_are_aggregated(
    tmp_path: Path, monkeypatch
) -> None:
    keep_probe_commands_as_written(monkeypatch)
    barrier = threading.Barrier(3)
    failures = {"selector-a": (17, "locked-a"), "selector-b": (19, "locked-b")}
    policies = tuple(
        proof_plan.ToolchainPolicy(
            name,
            {
                "executable": sys.executable,
                "version_args": ["--version"],
                "version_pattern": "unused",
                "python_identity_role": "runtime",
                "content_path_command": [name],
            },
            tmp_path,
        )
        for name in failures
    ) + (
        proof_plan.ToolchainPolicy(
            "version-c",
            {
                "executable": sys.executable,
                "version_args": ["--version"],
                "version_pattern": r"^selected 1\.0$",
            },
            tmp_path,
        ),
    )

    def run(argv, **kwargs):
        assert (
            kwargs["timeout"] == toolchain_probe.PROBE_TIMEOUT_S
            and kwargs["cwd"] == tmp_path
        )
        barrier.wait(timeout=5)
        if list(argv) == [sys.executable, "--version"]:
            return subprocess.CompletedProcess(argv, 21, "selected 1.0\n", None)
        code, detail = failures[argv[0]]
        return subprocess.CompletedProcess(argv, code, "", detail)

    install_module_view(monkeypatch, "subprocess", subprocess, toolchain_probe, run=run)
    monkeypatch.setattr(
        proof_plan,
        "capture_selected_python_runtime",
        lambda *_args, **_kwargs: pytest.fail("a failed sibling has no runtime image"),
    )
    with pytest.raises(ValueError) as caught:
        proof_plan.toolchain_fingerprints(
            policies,
            (*failures, "version-c"),
            environment=os.environ,
            python_executable=Path(sys.executable),
        )
    message = str(caught.value)
    for name, (code, detail) in failures.items():
        assert f"{name}: content resolver failed" in message
        assert f"exit status {code}" in message and detail in message
    assert "version-c: version query failed" in message
    assert "exit status 21" in message and "selected 1.0" in message
    assert "runtime build Python is unavailable" not in message


def test_toolchain_path_probe_has_one_shared_exact_decoder(tmp_path: Path) -> None:
    executable = tmp_path / "bin" / "tool"
    executable.parent.mkdir()
    executable.write_bytes(b"tool")

    assert (
        toolchain_probe.resolve_single_file_path("bin/tool\n", probe_cwd=tmp_path)
        == executable.resolve()
    )
    with pytest.raises(ValueError, match="exactly one"):
        toolchain_probe.resolve_single_file_path(
            "bin/tool\nother-tool\n", probe_cwd=tmp_path
        )
    with pytest.raises(ValueError, match="did not name a file"):
        toolchain_probe.resolve_single_file_path("bin\n", probe_cwd=tmp_path)


@pytest.mark.parametrize(
    ("family", "path"),
    [
        ("platform_portability", "tests/cli/test_source_package_seal.py"),
        ("platform_portability", "tests/test_exact_json.py"),
        ("platform_portability", "tests/tools/test_fs_delete.py"),
        ("platform_portability", "tests/test_temporary_artifacts.py"),
        ("platform_portability", "tests/tools/test_cargo_bindgen_toolchain.py"),
        (
            "platform_portability",
            "tests/tools/test_proof_queue_execution_custody_p0.py",
        ),
        ("platform_portability", "tests/tools/test_proof_supervisor_generation.py"),
        ("platform_portability", "tests/test_wasm_linked_runner_node_flags.py"),
        ("platform_portability", "tests/test_bench_wasm_node_resolver.py"),
        ("platform_portability", "tests/test_exception_diagnostics.py"),
        ("platform_portability", "tests/tools/test_memory_guard_windows_sampling.py"),
        ("wasm", "tests/cli/test_cli_import_collection.py"),
        ("wasm", "tests/test_browser_vfs.py"),
        ("wasm", "tests/test_finally_pending_observer_parity.py"),
        ("wasm", "tests/molt_diff.py"),
        ("native_integration", "tests/cli/test_runtime_build_identity.py"),
        ("repository_policy", "tests/test_runtime_build_python.py"),
        ("native_integration", "tests/cli/test_cli_python_source_closure.py"),
        ("native_integration", "tests/cli/test_c_api_headers.py"),
        ("native_integration", "tests/cli/test_cli_native_main_stub_authority.py"),
        ("native_integration", "tests/test_native_importlib_public_api_regressions.py"),
        ("native_integration", "tests/cli/test_backend_daemon_sequential.py"),
        ("native_integration", "tests/cli/test_cli_build_identity.py"),
        ("llvm", "tests/cli/test_cli_native_link_command_authority.py"),
        ("llvm", "tests/test_native_lir_loop_join_semantics.py"),
    ],
)
def test_declared_command_test_changes_select_their_ci_owner(family, path) -> None:
    # These real receivers were absent from hand-maintained family inputs.
    # Owning a command must suffice, including commands that select one node.
    # Global authority changes already select every family; they cannot stand
    # in for this command's direct ownership edge.
    selection = replace(PLAN, authority_inputs=()).select([path])
    assert family in {row.name for row in selection.selected}
    assert selection.reasons[family] == (path,)
    resolved = next(row for row in PLAN.families if row.name == family)
    assert resolved.data["inputs"] == list(resolved.inputs)


def test_command_target_subtrees_are_literal_and_resolved_without_scanning(
    monkeypatch,
) -> None:
    family = proof_plan.ProofFamily(
        "owner",
        {
            "inputs": [
                "src/dependency.py",
                "tests/additional*.py",
                "tests/probes/case.py",
            ],
            "dependencies": [],
        },
    )
    # Declared targets are canonical (validation refuses a trailing slash), so
    # a directory reads as its subtree without any spelling repair.
    targets = [
        "tests/probes",
        "tests/probes/case.py::test[a::b]",
        "tests/literal[0].py::test[quoted::parameter]",
        "tests/whole_file.py::test_case",
        "tests/whole_file.py::test_other",
    ]
    commands = tuple(
        proof_plan.ProofCommand(
            str(index),
            {"family": owner, "argv": ["python", "-m", "pytest"], "pytest": declared},
        )
        for index, (owner, declared) in enumerate(
            (
                ("owner", targets),
                ("scheduled", ["tests/scheduled.py"]),
                ("unknown", ["tests/unknown.py"]),
            )
        )
    )
    with monkeypatch.context() as scope:
        scope.setattr(
            proof_plan, "Path", lambda *_a, **_k: pytest.fail("no path probes")
        )
        proof_plan._resolve_ci_command_test_inputs((family,), commands)
    assert family.inputs == (
        "src/dependency.py",
        "tests/additional*.py",
        "tests/probes/**",
        "tests/literal[0].py/**",
        "tests/whole_file.py/**",
    )
    # Selection reads the resolved authority, without walking command targets.
    targets.clear()
    plan = replace(PLAN, authority_inputs=(), families=(family,), commands=())
    for path in (
        "tests/probes",
        "tests/probes/deeper/new_test.py",
        "tests/literal[0].py",
        "tests/whole_file.py",
        "src/dependency.py",
        "tests/additional_future.py",
    ):
        assert plan.select([path]).selected == (family,)
    for path in (
        "tests/probes_adjacent/test.py",
        "tests/literal0.py",
        "tests/whole_file.py_adjacent",
        "tests/scheduled.py",
        "tests/unknown.py",
    ):
        assert not plan.select([path]).selected


def test_ci_test_inputs_are_declared_targets_or_the_paths_other_tools_name() -> None:
    # A pytest row's inputs are its declared targets (HF-179): a node selects
    # its file, and a path in its options (--ignore) selects nothing. A tool
    # that is not pytest declares no targets; the tests paths it names are its
    # inputs, whether operands or option values.
    family = proof_plan.ProofFamily("owner", {"inputs": [], "dependencies": []})
    commands = (
        proof_plan.ProofCommand(
            "unit",
            {
                "family": "owner",
                "argv": ["python", "-m", "pytest", "--ignore", "tests/ignored.py"],
                "pytest": ["tests/selected.py::test_kept"],
            },
        ),
        proof_plan.ProofCommand(
            "tool",
            {
                "family": "owner",
                "argv": ["python", "tools/runner.py", "--dir", "tests/cases"],
            },
        ),
    )
    proof_plan._resolve_ci_command_test_inputs((family,), commands)
    assert family.inputs == ("tests/selected.py/**", "tests/cases/**")


def test_plan_pytest_rows_declare_exactly_what_pytest_selects() -> None:
    # The oracle is pytest itself: its parser, with its plugins' options as
    # focused admission reads them, reads each row's executed argv after the
    # checkout's addopts. This test runs in pytest, which has already imported
    # those plugins. A row that runs pytest declares exactly those targets, in
    # order, and passes custody; a row that runs another tool declares none.
    # This also holds the checkout's addopts to selecting nothing.
    from molt.pytest_memory_guard_bootstrap import read_pytest_run

    pytest_rows = 0
    for row in (*PLAN.commands, *PLAN.named_lanes):
        arguments = proof_command_argv.pytest_arguments(
            list(row.argv), root=proof_plan.ROOT
        )
        if arguments is None:
            assert not row.pytest_targets, row.id
            continue
        pytest_rows += 1
        # A row without targets would run the whole testpaths tree.
        assert row.pytest_targets, row.id
        run = read_pytest_run(
            arguments,
            environ={},
            invocation_dir=proof_plan.ROOT,
            plugin_options=True,
        )
        assert run.violations == (), (row.id, run.violations)
        assert run.effective is not None
        selected = [str(target) for target in run.effective.targets]
        assert selected == list(row.pytest_targets), row.id
    assert pytest_rows > 50


def test_plan_loading_and_its_gates_import_no_pytest() -> None:
    # CI loads the plan with the pinned bare CPython, which has no pytest
    # (review v3, finding 1). The oracle is that interpreter itself.
    base = sys._base_executable
    from molt.python_interpreter import readonly_bytecode_arguments

    startup = readonly_bytecode_arguments(Path(sys.prefix))
    root = str(proof_plan.ROOT)
    probe = run_guarded_test_process(
        [base, *startup, "-I", "-c", "import _pytest"], cwd=root, check=False
    )
    assert probe.returncode != 0 and "_pytest" in probe.stderr, probe.stderr
    for command in (
        [base, *startup, "-I", "tools/proof_plan.py", "--check"],
        [base, *startup, "-I", "tools/check_test_ownership.py"],
        [
            base,
            *startup,
            "-I",
            "-c",
            "import sys; sys.path.insert(0, '.')\n"
            "from pathlib import Path\n"
            "import tools.molt_dev  # the entry point binds the repository\n"
            "from tools.molt_dev_policy import GateConfig\n"
            "GateConfig.load(Path('tools/proof_plan.toml'))",
        ],
    ):
        completed = run_guarded_test_process(command, cwd=root, check=False)
        assert completed.returncode == 0, completed.stdout + completed.stderr


def test_command_directory_ownership_and_dependency_globs_select_ci() -> None:
    assert _classes("tests/differential/basic/augassign_inplace_builtin_sanity.py")[
        "platform_portability"
    ]
    assert not _classes("tests/differential/basic_adjacent/probe.py")[
        "platform_portability"
    ]
    for family, path in (
        ("native_integration", "tests/proof_queue_custody_test_support.py"),
        ("native_integration", "tests/cli/test_native_link_future.py"),
        ("wasm", "tests/wasm_linked_runner.py"),
        ("wasm", "tests/test_wasm_future.py"),
        ("llvm", "vendor/llvm/LICENSE.TXT"),
    ):
        assert _classes(path)[family]
    projection = json.loads(gen_proof_plan._json_projection(PLAN))
    assert projection["ci_families"] == [family.data for family in PLAN.families]
    assert projection["scheduled_families"] == [
        family.data for family in PLAN.scheduled_families
    ]
    assert all("inputs" not in family.data for family in PLAN.scheduled_families)


@pytest.mark.parametrize(
    ("replacement", "message"),
    [
        ('family = "not-a-family"', "unknown family 'not-a-family'"),
        (
            'argv = ["pytest", "tests/no_such_receiver.py"]',
            "repository input does not exist",
        ),
        ('argv = "tests/test_exact_json.py"', "argv must be a non-empty string list"),
    ],
)
def test_command_input_resolution_keeps_load_validation(replacement, message) -> None:
    source = PLAN.path.read_text(encoding="utf-8")
    block = re.search(
        r'(?ms)^\[\[command\]\]\nid = "python.unit.harness"\n.*?(?=^\[\[|\Z)',
        source,
    )
    assert block is not None
    field = replacement.split(" = ", 1)[0]
    changed = re.sub(rf"(?m)^{field} = .*?$", lambda _: replacement, block.group())
    source = source[: block.start()] + changed + source[block.end() :]

    class ManifestPath(type(PLAN.path)):
        def read_text(self, *args, **kwargs):
            if self == PLAN.path:
                return source
            return super().read_text(*args, **kwargs)

    with pytest.raises(ValueError, match=re.escape(message)):
        proof_plan.ProofPlan.load(ManifestPath(PLAN.path))


def test_manifest_rejects_missing_repository_command_inputs() -> None:
    command = next(
        command for command in PLAN.commands if command.id == "python.unit.harness"
    )
    broken = replace(
        command,
        data={**command.data, "argv": [*command.argv, "tests/does_not_exist.py"]},
    )
    commands = tuple(
        broken if candidate.id == command.id else candidate
        for candidate in PLAN.commands
    )
    errors = replace(PLAN, commands=commands).validate()
    assert any(
        "repository input does not exist: 'tests/does_not_exist.py'" in error
        for error in errors
    )


def test_lockfiles_select_security_and_build_classes() -> None:
    cargo = _classes("Cargo.lock")
    uv = _classes("uv.lock")
    assert cargo["rust"] and cargo["llvm"] and cargo["rust_security"]
    assert not cargo["python_static"]
    assert uv["python_static"] and uv["python_unit"] and uv["python_security"]
    assert not uv["rust"] and not uv["rust_security"]


def test_workflow_mechanics_select_only_owned_families() -> None:
    ci = _classes(".github/workflows/ci.yml")
    security = _classes(".github/workflows/security_hardening.yml")
    formal = _classes(".github/workflows/formal.yml")
    assert ci["python_static"] and ci["python_unit"] and ci["rust"] and ci["llvm"]
    assert security["python_security"] and security["rust_security"]
    assert formal["formal"]
    assert ci["repository_policy"]
    assert security["repository_policy"]
    assert formal["repository_policy"]


def test_authority_change_fails_closed_to_every_family() -> None:
    classes = _classes("tools/proof_plan.toml")
    assert all(classes.values())


def test_push_uses_before_after_instead_of_unconditionally_selecting_all(
    monkeypatch,
) -> None:
    calls: list[tuple[str, str]] = []

    def fake_diff(base: str, head: str, *, three_dot: bool = False) -> list[str]:
        assert three_dot is False
        calls.append((base, head))
        return ["src/molt/frontend/diagnostics.py"]

    monkeypatch.setattr(proof_plan, "_diff_paths", fake_diff)
    selection = proof_plan.selection_for_event(
        PLAN,
        event_name="push",
        base_ref="",
        event_path="",
        before="1" * 40,
        after="2" * 40,
    )
    assert calls == [("1" * 40, "2" * 40)]
    assert {family.name for family in selection.selected} == {
        "repository_policy",
        "repository_tests",
        "repository_dev_tests",
        "python_static",
        "python_unit",
        "python_unit_collection",
        "native_integration",
        "wasm",
    }


def test_diff_includes_deletions_and_both_sides_of_renames(monkeypatch) -> None:
    calls: list[list[str]] = []

    def fake_git(args: list[str]) -> str:
        calls.append(args)
        return (
            "D\0runtime/molt-runtime/src/legacy.rs\0"
            "R100\0runtime/molt-backend/src/old.rs\0docs/old.rs\0"
        )

    monkeypatch.setattr(
        proof_plan,
        "_run_git",
        fake_git,
    )
    paths = proof_plan._diff_paths("a" * 40, "b" * 40)
    assert calls == [
        [
            "diff",
            "--name-status",
            "-z",
            "--diff-filter=ACDMRTUXB",
            f"{'a' * 40}..{'b' * 40}",
        ]
    ]
    assert paths == [
        "runtime/molt-runtime/src/legacy.rs",
        "runtime/molt-backend/src/old.rs",
        "docs/old.rs",
    ]
    assert _classes(*paths)["rust"] is True


def test_forced_or_null_push_fails_closed(tmp_path: Path) -> None:
    event = tmp_path / "event.json"
    event.write_text(json.dumps({"forced": True}), encoding="utf-8")
    selection = proof_plan.selection_for_event(
        PLAN,
        event_name="push",
        base_ref="",
        event_path=str(event),
        before=proof_plan.NULL_SHA,
        after="2" * 40,
    )
    assert selection.selected == PLAN.families
    assert selection.fail_closed_reason is not None


def test_merge_group_selects_full_plan_without_unknown_event_fallback() -> None:
    selection = proof_plan.selection_for_event(
        PLAN,
        event_name="merge_group",
        base_ref="",
        event_path="",
        before="",
        after="2" * 40,
    )

    assert selection.selected == PLAN.families
    assert selection.fail_closed_reason is None
    assert all(
        reasons == ("merge_group: full proof plan",)
        for reasons in selection.reasons.values()
    )


def test_generated_matrix_records_selection_reason() -> None:
    selection = PLAN.select(["Cargo.lock"])
    outputs = proof_plan.family_outputs(PLAN, selection)
    topology = json.loads(outputs["topology"])["include"]
    by_name = {entry["name"]: entry for entry in topology}
    assert by_name["rust"]["selected_by"] == ["Cargo.lock"]
    assert by_name["rust"]["resource_class"] == "compiler-build-resource"
    assert by_name["rust"]["dependencies"] == []
    for family in selection.selected:
        if family.name not in by_name:
            continue
        record = by_name[family.name]
        if family.data["executor"] in {"github-job", "github-matrix"}:
            assert record["job_reserve_seconds"] == family.data["job_reserve_seconds"]
        else:
            assert "job_reserve_seconds" not in record
    assert by_name["rust"]["admission_job"] == "rust-build-unit-smoke"
    assert by_name["rust"]["admission_needs"] == ["classify-changes"]
    assert "rust.test.default-truth" in by_name["rust"]["command_ids"]
    assert "linux-x86_64-rust-wasi-dev" in by_name["rust"]["matrix_cells"]
    # A Rust input also selects the hosted portability matrix, whose macOS
    # Rust cell carries exactly the workspace lint and the runtime gate.
    matrix = json.loads(outputs["platform_portability_matrix"])["include"]
    assert {entry["family"] for entry in matrix} == {"platform_portability"}
    assert all(entry["selected_by"] == ["Cargo.lock"] for entry in matrix)
    rust_cells = [entry for entry in matrix if entry["backend"] == "rust"]
    assert [
        (entry["cell"], entry["runner"], entry["target"]) for entry in rust_cells
    ] == [
        (
            "linux-aarch64-py312-rust-native-dev",
            "ubuntu-24.04-arm",
            "aarch64-unknown-linux-gnu",
        ),
        ("macos-arm64-py312-rust-native-dev", "xcode-27", "aarch64-apple-darwin"),
    ]
    assert [entry["command_ids"] for entry in rust_cells] == [
        ["portability.rust.linux-aarch64.clippy-workspace"],
        [
            "portability.rust.macos.clippy-workspace",
            "portability.rust.macos.runtime-gate",
        ],
    ]
    # Cargo.lock is not a Python unit input, so that matrix starts no runner.
    assert json.loads(outputs["python_unit_matrix"]) == {"include": []}


def test_generated_platform_matrix_is_runner_executable_and_cell_exact() -> None:
    selection = PLAN.select(["tools/proof_queue.py"])
    outputs = proof_plan.family_outputs(PLAN, selection)
    matrix = json.loads(outputs["platform_portability_matrix"])["include"]

    assert [(entry["os"], entry["runner"]) for entry in matrix] == [
        ("linux", "ubuntu-latest"),
        ("linux", "ubuntu-24.04-arm"),
        ("macos", "xcode-27"),
        ("macos", "xcode-27"),
        ("windows", "windows-2022"),
    ]
    assert all(entry["family"] == "platform_portability" for entry in matrix)
    assert {entry["cell"]: entry["command_ids"] for entry in matrix} == {
        "linux-x86_64-py312-queue-portability": [
            "portability.completion.linux",
            "portability.queue.linux",
            "portability.supervisor-models.linux",
            "portability.cargo-link.linux",
            "portability.cargo-custody.linux",
        ],
        "macos-arm64-py312-queue-portability": [
            "portability.queue.macos",
            "portability.supervisor-models.macos",
            "portability.cargo-link.macos",
            "portability.ir.macos",
            "portability.cargo-custody.macos",
        ],
        "linux-aarch64-py312-rust-native-dev": [
            "portability.rust.linux-aarch64.clippy-workspace",
        ],
        "macos-arm64-py312-rust-native-dev": [
            "portability.rust.macos.clippy-workspace",
            "portability.rust.macos.runtime-gate",
        ],
        "windows-x86_64-py312-queue-portability": [
            "portability.build.native-backend.windows",
            "portability.queue.windows",
            "portability.supervisor-models.windows",
            "portability.cargo-link.windows",
            "portability.ir.windows",
            "portability.cargo-custody.windows",
            "portability.headers.windows",
            "portability.guard.windows",
        ],
    }
    for entry in matrix:
        commands = proof_plan._topological_commands(
            PLAN,
            family="platform_portability",
            matrix_cell=entry["cell"],
        )
        assert [command.id for command in commands] == entry["command_ids"]
        assert all(command.data["cell"] == entry["cell"] for command in commands)
    assert tuple(
        command.id
        for command in proof_plan._topological_commands(
            PLAN, command_id="portability.queue.windows"
        )
    ) == ("portability.build.native-backend.windows", "portability.queue.windows")


@pytest.mark.parametrize(
    "path",
    [
        "include/molt/Python.h",
        "include/molt/shared/_data_api.h",
        "runtime/molt-cpython-abi/include/Python.h",
        "tests/cli/test_c_api_headers.py",
    ],
)
def test_header_changes_execute_real_windows_data_imports(path: str) -> None:
    assert _classes(path)["platform_portability"]
    command = next(
        command
        for command in PLAN.commands
        if command.id == "portability.headers.windows"
    )
    assert command.data["cell"] == "windows-x86_64-py312-queue-portability"
    assert set(command.data["tiers"]) == {"pr", "main"}
    assert (
        "tests/cli/test_c_api_headers.py::test_optimize_flag_headers_share_data_across_translation_units"
        in command.pytest_targets
    )
    assert "hosted-clang-cl" in PLAN.required_toolchains(command)


@pytest.mark.parametrize(
    "path",
    ["tools/release/native_build.py", "tests/tools/test_release_native_build.py"],
)
def test_release_flag_changes_execute_real_windows_compilers(path: str) -> None:
    # Exclude global authority invalidation: the actual consumer edge must own it.
    selection = replace(PLAN, authority_inputs=()).select([path])
    assert "platform_portability" in {family.name for family in selection.selected}
    command = next(c for c in PLAN.commands if c.id == "portability.headers.windows")
    assert (
        "tests/tools/test_release_native_build.py::test_msvc_release_path_maps_are_effective_across_build_roots"
        in command.argv
    )
    assert set(command.data["tiers"]) == {"pr", "main"}
    assert {"hosted-cmake", "ninja"} <= set(PLAN.required_toolchains(command))
    envelope = command_admission.envelope_for_command(command.argv)
    assert envelope["proof_plan_command_ids"] == [command.id]
    assert {"hosted-cmake", "ninja"} <= set(envelope["toolchains"])


@pytest.mark.parametrize(
    "path",
    ["src/molt/windows_process_api.py", "tests/tools/test_windows_process_api.py"],
)
def test_windows_process_binding_selects_and_executes_portability_proof(
    path: str,
) -> None:
    assert path in PLAN.authority_inputs
    assert _classes(path)["platform_portability"]
    commands = [
        command
        for command in PLAN.commands
        if command.id.startswith("portability.queue.")
    ]
    assert len(commands) == 3
    assert all(
        "tests/tools/test_windows_process_api.py" in command.pytest_targets
        for command in commands
    )


@pytest.mark.parametrize("tier", ["pr", "main"])
def test_queue_node_prerequisite_follows_actual_selected_consumers(tier: str) -> None:
    rows = {command.id: command for command in PLAN.commands}
    for host in ("linux", "macos", "windows"):
        full = rows[f"portability.queue.{host}"]
        narrow = rows[f"portability.cargo-link.{host}"]
        assert "tests/tools/test_proof_queue.py" in full.argv
        assert "node" in PLAN.required_toolchains(full)
        assert "tests/tools/test_proof_queue.py" not in narrow.argv
        assert "node" not in PLAN.required_toolchains(narrow)
    outputs = proof_plan.family_outputs(
        PLAN, PLAN.select(["tools/proof_queue.py"]), tier=tier
    )
    matrix = json.loads(outputs["platform_portability_matrix"])["include"]
    for entry in matrix:
        assert ("node" in entry["toolchains"]) == (
            tier == "main" and entry["backend"] == "proof-queue"
        )
        assert len(entry["toolchains"]) == len(set(entry["toolchains"]))


def test_matrix_toolchains_include_cross_tier_command_and_tool_dependencies() -> None:
    rows = {command.id: command for command in PLAN.commands}
    prerequisite = replace(
        rows["portability.queue.linux"],
        data={
            **rows["portability.queue.linux"].data,
            "toolchains": ["cargo", "node"],
        },
    )
    selected = replace(
        rows["portability.cargo-link.linux"],
        data={
            **rows["portability.cargo-link.linux"].data,
            "dependencies": [prerequisite.id],
            "toolchains": ["uv", "python", "node"],
        },
    )
    # The selected command precedes its main-only prerequisite in the manifest.
    # Expected order comes from execution, then Cargo's rustc/git prerequisites.
    plan = replace(PLAN, commands=(selected, prerequisite))
    selection = plan.select(["tools/proof_queue.py"])
    first = proof_plan.family_outputs(plan, selection, tier="pr")
    assert first == proof_plan.family_outputs(plan, selection, tier="pr")
    (entry,) = json.loads(first["platform_portability_matrix"])["include"]
    assert entry["command_ids"] == [selected.id]
    assert entry["toolchains"] == [
        "cargo",
        "rustc",
        "git",
        "kache",
        "node",
        "uv",
        "python",
    ]


def test_portability_streams_node_outcomes_before_possible_timeout() -> None:
    commands = [
        command
        for command in PLAN.commands
        if command.id.startswith("portability.queue.")
    ]
    assert len(commands) == 3
    for command in commands:
        argv = command.data["argv"]
        python_index = argv.index("python")
        assert argv[python_index : python_index + 5] == [
            "python",
            "-u",
            "-m",
            "pytest",
            "-v",
        ]
        assert "-q" not in argv


def _receipt_for(
    command: proof_plan.ProofCommand, evidence_root: Path | None = None
) -> dict[str, Any]:
    policies = {policy.name: policy for policy in PLAN.toolchain_policies}
    # Each tool's --version spelling around the plan's pinned setup value, so
    # the fixture tracks every pin bump without a second copy of the versions.
    spellings = {
        "python": "Python {}",
        "uv": "uv {}",
        "node": "v{}",
        "rustc": "rustc {}",
        "cargo": "cargo {}",
        "clang": "clang version {}",
        "ld.lld": "LLD {} (compatible with GNU linkers)",
        "llvm-config": "{}",
        "llvm-sdk": "{}",
        "llvm-strip": "LLVM version {}",
        "wasm-opt": "wasm-opt version {0} (version_{0})",
        "lean": "Lean (version {})",
        "quint": "{}",
        "cargo-deny": "cargo-deny {}",
        "cargo-audit": "cargo-audit {}",
        "kache": "kache {}",
    }
    versions = {
        name: spelling.format(policies[name].data["setup_value"])
        for name, spelling in spellings.items()
    }
    versions["git"] = "git version 2.53.0"
    # Image tools have recorded identities rather than repository version pins.
    versions.update(
        {
            "hosted-clang-cl": "clang version 22.1.8",
            "hosted-cmake": "cmake version 3.31.6",
        }
    )
    toolchains: dict[str, dict[str, str]] = {}
    for name in PLAN.required_toolchains(command):
        path = f"/toolchain/{name}"
        launcher_path = f"{path}/launcher"
        content_path = f"{path}/content"
        version = versions[name]
        probe_cwd = str(policies[name].data.get("probe_cwd", "."))
        launcher_sha256 = hashlib.sha256(
            f"{launcher_path}\0binary".encode()
        ).hexdigest()
        executable_sha256 = hashlib.sha256(f"{path}\0binary".encode()).hexdigest()
        toolchains[name] = {
            "path": path,
            "launcher_path": launcher_path,
            "launcher_sha256": launcher_sha256,
            "content_path": content_path,
            "version": version,
            "version_pattern": str(policies[name].data["version_pattern"]),
            "probe_cwd": probe_cwd,
            "executable_sha256": executable_sha256,
            "identity_sha256": hashlib.sha256(
                (
                    f"{path}\0{launcher_path}\0{launcher_sha256}\0{content_path}\0"
                    f"{executable_sha256}\0{version}\0{probe_cwd}"
                ).encode()
            ).hexdigest(),
        }
        if policies[name].data.get("compiler_tool_selector") == "llvm-sdk":
            toolchains[name]["llvm_sdk_sha256"] = hashlib.sha256(
                b"verified LLVM SDK closure"
            ).hexdigest()
            toolchains[name]["identity_sha256"] = (
                proof_plan._toolchain_fingerprint_digest(toolchains[name])
            )
    evidence_bytes = b'{"schema":"test.evidence"}'
    evidence_digest = hashlib.sha256(evidence_bytes).hexdigest()
    evidence_outputs = [
        {
            "path": relative,
            "kind": "file",
            "sha256": evidence_digest,
            "total_size_bytes": len(evidence_bytes),
            "files": [
                {
                    "path": Path(relative).name,
                    "sha256": evidence_digest,
                    "size": len(evidence_bytes),
                }
            ],
        }
        for relative in command.evidence_outputs
    ]
    if evidence_root is not None:
        for relative in command.evidence_outputs:
            output = evidence_root / relative
            output.parent.mkdir(parents=True, exist_ok=True)
            output.write_bytes(evidence_bytes)
    return {
        "schema": PLAN.receipt_schema,
        "authority_sha256": proof_plan._authority_sha256(PLAN),
        "source_commit": proof_plan._source_commit(),
        "source_tree": proof_plan._source_identity()["tree"],
        "source_tree_state": "clean",
        "family": command.family,
        "environment": {"os": "linux", "arch": "x86_64", "python": "3.12"},
        "toolchains": toolchains,
        "commands": [
            {
                "id": command.id,
                "family": command.family,
                "cell": command.data["cell"],
                "argv": list(command.argv),
                "cwd": str(command.data.get("cwd", ".")),
                "dependencies": list(command.dependencies),
                "tiers": list(command.data["tiers"]),
                "timeout_seconds": command.data["timeout_seconds"],
                "timeout_env": list(command.data.get("timeout_env", [])),
                "environment_overrides": dict(command.data.get("env", {})),
                "declared_evidence_outputs": list(command.evidence_outputs),
                "evidence_outputs": evidence_outputs,
                "duration_seconds": 0.1,
                "peak_rss_bytes": 1024,
                "cache_disposition": "cold",
                "resource_class": command.data["resource_class"],
                "timeout_budget": command.data.get("timeout_budget"),
                "status": "success",
                "returncode": 0,
                "guard_metrics_schema": "molt.guarded-command-metrics.v1",
            }
        ],
        "executed_partitions": [command.id],
        "status": "success",
    }


def _verify_receipts(plan, selected_names, receipt_root, *, tier=None):
    # Bind the real selection/identity owners; receipt fixtures above remain
    # independently authored wire data and deliberately malformed negatives.
    return proof_receipts.verify_receipts(
        plan,
        selected_names,
        receipt_root,
        selected_commands=proof_plan._topological_commands,
        authority_sha256=proof_plan._authority_sha256,
        source_identity=proof_plan._source_identity,
        toolchain_fingerprint_digest=proof_plan._toolchain_fingerprint_digest,
        validate_python_fingerprint=proof_plan.validate_selected_python_fingerprint,
        tier=tier,
    )


def test_receipt_verdict_fails_selected_but_unexecuted_cells(tmp_path: Path) -> None:
    errors = _verify_receipts(PLAN, ["python_static"], tmp_path)
    selected = [
        command.id for command in PLAN.commands if command.family == "python_static"
    ]
    assert len(selected) > 1
    assert errors == [
        f"{command_id}: required executable receipt is missing"
        for command_id in selected
    ]


def test_cache_disposition_never_infers_restore_hit_from_directory_existence(
    tmp_path: Path, monkeypatch
) -> None:
    command = next(
        command
        for command in PLAN.commands
        if str(command.data["cache_domain"]).startswith("cargo")
    )
    target = tmp_path / "target"
    target.mkdir()
    monkeypatch.setenv("CARGO_TARGET_DIR", str(target))
    assert proof_plan._cache_disposition(command) == "unknown"


def test_receipt_verdict_accepts_every_exact_selected_partition(
    tmp_path: Path, capsys
) -> None:
    commands = [
        command for command in PLAN.commands if command.family == "python_static"
    ]
    audit = next(c for c in commands if c.id == "python.static.stdlib-intrinsics")
    assert _classes("runtime/molt-discovery/src/namespace_summary.rs")["python_static"]
    assert {"cargo", "rustc"} <= set(audit.toolchains)
    assert audit.data["cache_domain"] == "cargo-workspace"
    for command in commands:
        (tmp_path / f"{command.id}.json").write_text(
            json.dumps(_receipt_for(command, tmp_path)), encoding="utf-8"
        )
    assert _verify_receipts(PLAN, ["python_static"], tmp_path) == []
    argv = [
        "--verify-selected",
        '["python_static"]',
        "--receipt-dir",
        str(tmp_path),
        "--tier",
        "pr",
    ]
    # Artifact downloads can merge any JSON value alongside proof receipts.
    for index, value in enumerate(
        ([{"evidence": 1}], None, "evidence", 7, 1.5, True, False, {})
    ):
        (tmp_path / f"non-receipt-{index}.json").write_text(
            json.dumps(value), encoding="utf-8"
        )
    assert proof_plan.main(argv) == 0
    capsys.readouterr()
    unreadable = tmp_path / "invalid-utf8.json"
    unreadable.write_bytes(b"\xff")
    assert proof_plan.main(argv) == 1
    assert "invalid-utf8.json: unreadable receipt:" in capsys.readouterr().err
    unreadable.unlink()
    assert proof_plan.main(argv) == 0
    selected = proof_plan._topological_commands(PLAN, family="python_static", tier="pr")
    receipt_path = tmp_path / f"{selected[0].id}.json"
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    receipt["commands"][0]["argv"] = ["true"]
    receipt_path.write_text(json.dumps(receipt), encoding="utf-8")
    assert proof_plan.main(argv) == 1


def test_scheduled_verdict_requires_every_command_and_evidence_output(
    tmp_path: Path,
    capsys,
) -> None:
    workflow = ".github/workflows/nightly.yml"
    scheduled_names = [
        family.name
        for family in PLAN.scheduled_families
        if family.data.get("workflow") == workflow
    ]
    scheduled_commands = [
        command for command in PLAN.commands if command.family in scheduled_names
    ]
    for command in scheduled_commands:
        (tmp_path / f"{command.id}.json").write_text(
            json.dumps(_receipt_for(command, tmp_path)), encoding="utf-8"
        )

    assert _verify_receipts(PLAN, scheduled_names, tmp_path) == []
    argv = ["--verify-scheduled", workflow, "--receipt-dir", str(tmp_path)]
    # Other out-of-admission workflows own their own results; Nightly must
    # neither require their receipts nor supply evidence on their behalf.
    assert (
        proof_plan.main(
            [
                "--verify-scheduled",
                ".github/workflows/perf-gate.yml",
                "--receipt-dir",
                str(tmp_path),
            ]
        )
        == 1
    )
    capsys.readouterr()
    assert (
        proof_plan.main(
            [
                "--verify-scheduled",
                ".github/workflows/nonexistent.yml",
                "--receipt-dir",
                str(tmp_path),
            ]
        )
        == 2
    )
    capsys.readouterr()
    # Artifact downloads can merge any JSON value alongside proof receipts.
    for index, value in enumerate(
        ([{"evidence": 1}], None, "evidence", 7, 1.5, True, False, {})
    ):
        (tmp_path / f"non-receipt-{index}.json").write_text(
            json.dumps(value), encoding="utf-8"
        )
    assert proof_plan.main(argv) == 0
    capsys.readouterr()
    unreadable = tmp_path / "invalid-utf8.json"
    unreadable.write_bytes(b"\xff")
    assert proof_plan.main(argv) == 1
    assert "invalid-utf8.json: unreadable receipt:" in capsys.readouterr().err
    unreadable.unlink()
    assert proof_plan.main(argv) == 0

    terminal = next(
        command for command in scheduled_commands if command.evidence_outputs
    )
    receipt_path = tmp_path / f"{terminal.id}.json"
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    receipt["commands"][0]["evidence_outputs"] = []
    receipt_path.write_text(json.dumps(receipt), encoding="utf-8")
    errors = _verify_receipts(PLAN, scheduled_names, tmp_path)
    assert any("evidence outputs do not match authority" in error for error in errors)
    assert proof_plan.main(argv) == 1


@pytest.mark.parametrize("external", [False, True])
@pytest.mark.parametrize(
    "placement", ["leaf-file", "leaf-directory", "parent", "nested"]
)
@pytest.mark.parametrize("link_kind", ["symlink", "junction"])
def test_evidence_link_refusal_preserves_real_targets(
    tmp_path: Path, monkeypatch, external: bool, placement: str, link_kind: str
) -> None:
    if link_kind == "junction" and (os.name != "nt" or placement == "leaf-file"):
        pytest.skip("Windows directory junction coordinate")
    root = tmp_path / "owned"
    root.mkdir()
    target = (tmp_path if external else root) / "target"
    target.mkdir()
    payload = target / "evidence.txt"
    payload.write_bytes(b"keep exact evidence")
    identity = payload.stat()
    relative = "proof-results/evidence"
    output = root / relative
    if placement == "parent":
        link = root / "proof-results"
        relative = "proof-results/evidence.txt"
        destination = target
    elif placement == "nested":
        output.mkdir(parents=True)
        link = output / "alias"
        destination = target
    else:
        output.parent.mkdir()
        link = output
        destination = payload if placement == "leaf-file" else target
    if link_kind == "junction":
        import _winapi

        _winapi.CreateJunction(str(destination), str(link))
    else:
        try:
            link.symlink_to(destination, target_is_directory=destination.is_dir())
        except OSError:
            pytest.skip("host does not permit symbolic links")
    untouched = root / "proof-results-first.txt"
    untouched.write_bytes(b"first output must survive rejected cleanup")
    command = SimpleNamespace(evidence_outputs=(relative,))
    cleanup = SimpleNamespace(evidence_outputs=(untouched.name, relative))

    def no_hash(*args, **kwargs):
        pytest.fail("refused evidence was opened for hashing")

    install_module_view(
        monkeypatch, "hashlib", hashlib, proof_receipts, file_digest=no_hash
    )
    with pytest.raises(ValueError, match="link or junction"):
        proof_receipts.clear_evidence_outputs(root, cleanup)
    with pytest.raises(ValueError, match="link or junction"):
        proof_receipts.snapshot_evidence_output(root, relative)
    item = {
        "path": relative,
        "kind": "file" if placement in {"leaf-file", "parent"} else "directory",
        "sha256": "0" * 64,
        "total_size_bytes": 19,
        "files": [{"path": "evidence.txt", "sha256": "0" * 64, "size": 19}],
    }
    errors = proof_receipts._verify_receipt_evidence("owned", command, [item], root)
    assert any("link or junction" in error for error in errors)
    assert untouched.read_bytes() == b"first output must survive rejected cleanup"
    assert payload.read_bytes() == b"keep exact evidence"
    assert (payload.stat().st_dev, payload.stat().st_ino) == (
        identity.st_dev,
        identity.st_ino,
    )
    assert link.exists()


@pytest.mark.parametrize(
    "relative",
    [
        "../outside",
        "/outside",
        "C:/outside",
        "proof-results/../outside",
        "proof-results//file",
        "proof-results/CON",
        "proof-results/a\\b",
        ".",
    ],
)
def test_evidence_path_admission_precedes_lookup(
    tmp_path: Path, monkeypatch, relative: str
) -> None:
    def no_lookup(*args, **kwargs):
        pytest.fail("invalid or unadmitted evidence reached filesystem lookup")

    monkeypatch.setattr(proof_receipts, "resolve_owned_path", no_lookup)
    monkeypatch.setattr(proof_receipts, "_downloaded_evidence_path", no_lookup)
    # Invalid declared paths cannot authorize cleanup, even following a valid one.
    command = SimpleNamespace(evidence_outputs=("proof-results/valid", relative))
    with pytest.raises(ValueError):
        proof_receipts.clear_evidence_outputs(tmp_path, command)
    with pytest.raises(ValueError):
        proof_receipts.snapshot_evidence_output(tmp_path, relative)
    item = {"path": relative}
    declared_invalid = SimpleNamespace(evidence_outputs=(relative,))
    assert (
        "invalid evidence output path"
        in proof_receipts._verify_receipt_evidence(
            "owned", declared_invalid, [item], tmp_path
        )[0]
    )
    declared_valid = SimpleNamespace(evidence_outputs=("proof-results/valid",))
    assert proof_receipts._verify_receipt_evidence(
        "owned", declared_valid, [item], tmp_path
    ) == ["owned: receipt evidence outputs do not match authority"]


def test_downloaded_evidence_preserves_flattened_artifact_layout(
    tmp_path: Path,
) -> None:
    relative = "proof-results/check/output.txt"
    artifact = tmp_path / "artifact-name"
    artifact.mkdir()
    raw = b"independent artifact bytes"
    (artifact / "output.txt").write_bytes(raw)
    digest = hashlib.sha256(raw).hexdigest()
    item = {
        "path": relative,
        "kind": "file",
        "sha256": digest,
        "total_size_bytes": len(raw),
        "files": [{"path": "output.txt", "sha256": digest, "size": len(raw)}],
    }
    command = SimpleNamespace(evidence_outputs=(relative,))
    assert (
        proof_receipts._verify_receipt_evidence("owned", command, [item], tmp_path)
        == []
    )
    duplicate = tmp_path / "another-artifact"
    duplicate.mkdir()
    (duplicate / "output.txt").write_bytes(raw)
    errors = proof_receipts._verify_receipt_evidence("owned", command, [item], tmp_path)
    assert "missing or ambiguous" in errors[0]


def test_receipt_discovery_refuses_link_before_read(
    tmp_path: Path, monkeypatch
) -> None:
    root = tmp_path / "receipts"
    root.mkdir()
    outside = tmp_path / "outside.json"
    outside.write_text("not even JSON", encoding="utf-8")
    link = root / "receipt.json"
    try:
        link.symlink_to(outside)
    except OSError:
        pytest.skip("host does not permit symbolic links")
    errors = _verify_receipts(PLAN, ["python_static"], root)
    assert len(errors) == 1 and "invalid receipt custody" in errors[0]
    assert "link or junction" in errors[0]
    assert outside.read_text(encoding="utf-8") == "not even JSON"


def test_receipt_verdict_rejects_authority_and_command_drift(tmp_path: Path) -> None:
    command = next(
        command for command in PLAN.commands if command.id == "python.static.ty"
    )
    receipt = _receipt_for(command, tmp_path)
    receipt["authority_sha256"] = "0" * 64
    receipt["commands"][0]["argv"] = ["true"]  # type: ignore[index]
    (tmp_path / "drift.json").write_text(json.dumps(receipt), encoding="utf-8")
    errors = _verify_receipts(PLAN, ["python_static"], tmp_path)
    assert any("authority digest" in error for error in errors)
    assert any("required executable receipt is missing" in error for error in errors)


def test_receipt_verdict_rehashes_downloaded_evidence_bytes(tmp_path: Path) -> None:
    command = next(
        command
        for command in PLAN.commands
        if command.family == "nightly_conformance" and command.evidence_outputs
    )
    receipt = _receipt_for(command, tmp_path)
    (tmp_path / "receipt.json").write_text(json.dumps(receipt), encoding="utf-8")
    assert _verify_receipts(PLAN, ["nightly_conformance"], tmp_path) == []

    (tmp_path / command.evidence_outputs[0]).write_text(
        '{"schema":"tampered"}', encoding="utf-8"
    )
    errors = _verify_receipts(PLAN, ["nightly_conformance"], tmp_path)
    assert any(
        "downloaded evidence bytes do not match receipt" in error for error in errors
    )


@pytest.fixture
def authority_input_bytes() -> dict[str, bytes]:
    """Read each input once per test; every variant still hashes the full closure."""
    return {
        relative: (proof_plan.ROOT / relative).read_bytes()
        for relative in PLAN.authority_inputs
    }


def test_source_edits_preserve_policy_projection_but_invalidate_receipts(
    tmp_path: Path, monkeypatch, authority_input_bytes: dict[str, bytes]
) -> None:
    command = next(
        command
        for command in PLAN.commands
        if command.family == "nightly_conformance" and command.evidence_outputs
    )
    receipts = tmp_path / "receipts"
    receipt = _receipt_for(command, receipts)
    (receipts / "receipt.json").write_text(json.dumps(receipt), encoding="utf-8")
    projection = gen_proof_plan._json_projection(PLAN)
    source_identity = proof_plan._source_identity()
    snapshot = tmp_path / "authority"
    for relative, raw in authority_input_bytes.items():
        path = snapshot / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(raw)
    # Only implementation bytes change; retain the fixture's source commit and
    # tree so the real verdict isolates execution-authority invalidation.
    monkeypatch.setattr(proof_plan, "ROOT", snapshot)
    monkeypatch.setattr(proof_plan, "_source_identity", lambda: source_identity)
    assert _verify_receipts(PLAN, ["nightly_conformance"], receipts) == []

    relative = "tools/toolchain_probe.py"
    assert relative in PLAN.authority_inputs
    (snapshot / relative).write_bytes(
        authority_input_bytes[relative] + b"\n# execution implementation changed\n"
    )
    assert proof_plan._authority_sha256(PLAN) != receipt["authority_sha256"]
    errors = _verify_receipts(PLAN, ["nightly_conformance"], receipts)
    assert any("authority digest" in error for error in errors)
    assert gen_proof_plan._json_projection(PLAN) == projection

    # A policy edit still changes the generated graph, even when source-only
    # edits no longer do. No content hash may stand in for policy projection.
    changed_policy = replace(PLAN, executor_max_workers=PLAN.executor_max_workers + 1)
    changed_projection = gen_proof_plan._json_projection(changed_policy)
    assert changed_projection != projection
    assert json.loads(changed_projection)["executor"]["max_workers"] == (
        PLAN.executor_max_workers + 1
    )
    from tools.generator_io import stale_outputs

    output = tmp_path / "proof-plan.generated.json"
    output.write_text(projection, encoding="utf-8")
    assert stale_outputs({output: projection}) == []
    assert stale_outputs({output: changed_projection}) == [output]


def _three_input_plan() -> tuple[proof_plan.ProofPlan, dict[str, bytes]]:
    """The digest is one loop over inputs: three real inputs prove every
    per-input property in milliseconds."""
    plan = replace(PLAN, authority_inputs=tuple(sorted(PLAN.authority_inputs))[:3])
    return plan, {
        relative: (proof_plan.ROOT / relative).read_bytes()
        for relative in plan.authority_inputs
    }


def test_every_authority_input_mutation_invalidates_receipt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    command = next(
        command for command in PLAN.commands if command.id == "python.static.ty"
    )
    receipt = _receipt_for(command, tmp_path)
    (tmp_path / "receipt.json").write_text(json.dumps(receipt), encoding="utf-8")
    plan, inputs = _three_input_plan()
    original = proof_plan._authority_sha256(plan)
    assert proof_plan._authority_sha256(plan, inputs) == original
    # Every input feeds the digest, and no two inputs collide.
    mutated = {
        relative: proof_plan._authority_sha256(plan, {**inputs, relative: raw + b"\0"})
        for relative, raw in inputs.items()
    }
    assert original not in mutated.values()
    assert len(set(mutated.values())) == len(mutated)
    # The verdict compares the digest value, so one changed digest proves that
    # any changed input invalidates the receipt.
    changed = next(iter(mutated.values()))
    with monkeypatch.context() as context:
        context.setattr(proof_plan, "_authority_sha256", lambda _plan: changed)
        errors = _verify_receipts(PLAN, ["python_static"], tmp_path)
    assert any("authority digest" in error for error in errors)


def test_authority_digest_is_lf_crlf_checkout_invariant() -> None:
    plan, inputs = _three_input_plan()
    original = proof_plan._authority_sha256(plan)
    for relative, raw in inputs.items():
        lf = raw.replace(b"\r\n", b"\n").replace(b"\r", b"\n")
        crlf = lf.replace(b"\n", b"\r\n")
        assert crlf != raw, relative
        assert (
            proof_plan._authority_sha256(plan, {**inputs, relative: crlf}) == original
        ), relative


def test_receipt_verdict_rejects_source_commit_replay(tmp_path: Path) -> None:
    command = next(
        command for command in PLAN.commands if command.id == "python.static.ty"
    )
    receipt = _receipt_for(command, tmp_path)
    receipt["source_commit"] = "0" * 40
    (tmp_path / "replayed.json").write_text(json.dumps(receipt), encoding="utf-8")
    errors = _verify_receipts(PLAN, ["python_static"], tmp_path)
    assert any("source commit" in error for error in errors)


@pytest.mark.parametrize("tree", [None, "0" * 40])
def test_receipt_verdict_rejects_missing_or_mismatched_source_tree(
    tmp_path: Path, tree: str | None
) -> None:
    command = next(
        command for command in PLAN.commands if command.id == "python.static.ty"
    )
    receipt = _receipt_for(command, tmp_path)
    if tree is None:
        del receipt["source_tree"]
    else:
        receipt["source_tree"] = tree
    (tmp_path / "wrong-tree.json").write_text(json.dumps(receipt), encoding="utf-8")
    errors = _verify_receipts(PLAN, ["python_static"], tmp_path)
    assert any("source tree identity" in error for error in errors)


def test_receipt_verdict_rejects_dirty_source_tree_attestation(tmp_path: Path) -> None:
    command = next(
        command for command in PLAN.commands if command.id == "python.static.ty"
    )
    receipt = _receipt_for(command, tmp_path)
    receipt["source_tree_state"] = "dirty"
    (tmp_path / "dirty.json").write_text(json.dumps(receipt), encoding="utf-8")
    errors = _verify_receipts(PLAN, ["python_static"], tmp_path)
    assert any("source tree is not clean" in error for error in errors)


def test_receipt_verdict_enforces_toolchain_version_contract(tmp_path: Path) -> None:
    command = next(
        command for command in PLAN.commands if command.id == "python.static.ty"
    )
    receipt = _receipt_for(command, tmp_path)
    uv = receipt["toolchains"]["uv"]  # type: ignore[index]
    uv["version"] = "uv 999.0.0"  # type: ignore[index]
    uv["identity_sha256"] = hashlib.sha256(  # type: ignore[index]
        (
            f"{uv['path']}\0{uv['launcher_path']}\0{uv['launcher_sha256']}\0"  # type: ignore[index]
            f"{uv['content_path']}\0{uv['executable_sha256']}\0{uv['version']}\0"  # type: ignore[index]
            f"{uv['probe_cwd']}"  # type: ignore[index]
        ).encode()
    ).hexdigest()
    (tmp_path / "wrong-version.json").write_text(json.dumps(receipt), encoding="utf-8")
    errors = _verify_receipts(PLAN, ["python_static"], tmp_path)
    assert any("uv version violates" in error for error in errors)


def test_receipt_verdict_enforces_toolchain_probe_cwd_contract(tmp_path: Path) -> None:
    command = next(
        command for command in PLAN.commands if command.id == "formal.lean.build"
    )
    receipt = _receipt_for(command, tmp_path)
    lean = receipt["toolchains"]["lean"]  # type: ignore[index]
    lean["probe_cwd"] = "."  # type: ignore[index]
    lean["identity_sha256"] = hashlib.sha256(  # type: ignore[index]
        (
            f"{lean['path']}\0{lean['launcher_path']}\0{lean['launcher_sha256']}\0"  # type: ignore[index]
            f"{lean['content_path']}\0{lean['executable_sha256']}\0"  # type: ignore[index]
            f"{lean['version']}\0{lean['probe_cwd']}"  # type: ignore[index]
        ).encode()
    ).hexdigest()
    (tmp_path / "wrong-probe-cwd.json").write_text(
        json.dumps(receipt), encoding="utf-8"
    )
    errors = _verify_receipts(PLAN, ["formal"], tmp_path)
    assert any("invalid lean toolchain identity" in error for error in errors)


def test_executor_rejects_toolchain_version_outside_contract(monkeypatch) -> None:
    monkeypatch.setattr(
        proof_plan,
        "_version_fingerprint",
        lambda policy, **_kw: {
            "path": f"/toolchain/{policy.name}",
            "launcher_path": f"/toolchain/{policy.name}",
            "launcher_sha256": "0" * 64,
            "content_path": f"/toolchain/{policy.name}",
            "version": "arbitrary 999",
            "version_pattern": policy.data["version_pattern"],
            "probe_cwd": str(policy.data.get("probe_cwd", ".")),
            "executable_sha256": "0" * 64,
            "identity_sha256": "0" * 64,
        },
    )
    with pytest.raises(ValueError, match="toolchain contract violation"):
        proof_plan.toolchain_fingerprints(
            PLAN.toolchain_policies,
            ("python", "uv"),
            environment=os.environ,
            python_executable=Path(sys.executable),
        )


def test_toolchain_fingerprint_domains_serialize_shared_provisioners(
    monkeypatch,
) -> None:
    active_rustup = 0
    overlap_detected = False
    lock = threading.Lock()
    calls: list[str] = []

    def fake_fingerprint(
        policy: proof_plan.ToolchainPolicy,
        *,
        environment: object,
        python_executable,
    ) -> dict[str, str]:
        nonlocal active_rustup, overlap_detected
        if policy.data.get("fingerprint_domain") == "rustup":
            with lock:
                overlap_detected |= active_rustup != 0
                active_rustup += 1
            time.sleep(0.02)
            with lock:
                active_rustup -= 1
        calls.append(policy.name)
        return {
            "path": f"/toolchain/{policy.name}",
            "launcher_path": f"/toolchain/{policy.name}",
            "launcher_sha256": "0" * 64,
            "content_path": f"/toolchain/{policy.name}",
            "version": (
                "git version 2.50.0"
                if policy.name == "git"
                else f"{policy.name} {policy.data['setup_value']}"
                + ("-stable" if policy.name == "rustfmt" else "")
            ),
            "version_pattern": str(policy.data["version_pattern"]),
            "probe_cwd": str(policy.data.get("probe_cwd", ".")),
            "executable_sha256": "0" * 64,
            "identity_sha256": "0" * 64,
        }

    monkeypatch.setattr(proof_plan, "_version_fingerprint", fake_fingerprint)
    fingerprints = proof_plan.toolchain_fingerprints(
        PLAN.toolchain_policies,
        ("rustc", "cargo", "rustfmt"),
        environment=os.environ,
        python_executable=Path(sys.executable),
    )
    assert set(fingerprints) == {"rustc", "cargo", "git", "kache", "rustfmt"}
    assert set(calls[:4]) == {"rustc", "git", "kache", "rustfmt"}
    assert calls.index("rustc") < calls.index("rustfmt")
    assert calls[4:] == ["cargo"]
    assert overlap_detected is False


# Deadline for executor tests that launch a real guarded child but do not test
# the deadline. A guarded `python -c` takes about 0.5 s on an idle Mac and about
# 8x longer on Windows (HF-08); a loaded Windows host passed the old 10 s.
_REAL_CHILD_DEADLINE_SECONDS = 300


def test_executor_admits_toolchains_from_the_selected_plan_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    selected_root = tmp_path / "selected checkout"
    selected_root.mkdir()
    (selected_root / "sdk-selector").write_text("selected SDK", encoding="utf-8")
    plan = replace(PLAN, path=selected_root / "tools" / "proof_plan.toml")
    monkeypatch.setenv("MOLT_LLVM_PREFIX", "unrelated driver SDK")

    projected_roots = []

    def project(_policies, _names, *, environ, root, cwd=None):
        assert environ["MOLT_LLVM_PREFIX"] == "unrelated driver SDK"
        projected_roots.append(root)
        return proof_plan.ToolchainProjection(
            {"MOLT_LLVM_PREFIX": (root / "sdk-selector").read_text(encoding="utf-8")},
            (),
        )

    def receive(_plan, _commands, _receipt, *, toolchain_fingerprints, **_kwargs):
        assert toolchain_fingerprints((), ()) == {}
        # Admission projected the selected checkout's SDK, and the driver's
        # own environment still names the driver's SDK.
        assert projected_roots == [selected_root]
        assert os.environ["MOLT_LLVM_PREFIX"] == "unrelated driver SDK"
        return 0

    monkeypatch.setattr(proof_plan, "project_toolchains", project)
    monkeypatch.setattr(proof_plan, "_execute_commands", receive)
    assert proof_plan.execute_commands(plan, (), tmp_path / "receipt.json") == 0


@pytest.mark.parametrize("explicit_target_flags", [False, True])
def test_executor_projects_each_command_from_immutable_pre_admission_environment(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, explicit_target_flags: bool
) -> None:
    from molt import llvm_toolchain

    target_flags = "CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS"
    target_linker = "CARGO_TARGET_WASM32_WASIP1_LINKER"
    observed_keys = (
        target_flags,
        target_linker,
        "MOLT_WASI_SYSROOT",
        "RUSTFLAGS",
        "MOLT_PROJECTION_ORDER",
        "MOLT_ADMISSION_ONLY",
    )
    for key in observed_keys:
        monkeypatch.delenv(key, raising=False)
    monkeypatch.setenv("RUSTFLAGS", "--cfg explicit_user_flags")
    monkeypatch.setenv("MOLT_PROJECTION_ORDER", "baseline")
    if explicit_target_flags:
        monkeypatch.setenv(target_flags, "--cfg explicit_target_flags")
        monkeypatch.setenv(target_linker, "/explicit/user/linker")
    baseline = dict(os.environ)
    selected_root = tmp_path / "selected checkout"
    selected_root.mkdir()
    (selected_root / "sdk-selector").write_text("selected SDK", encoding="utf-8")
    admissions = []
    projections = []
    real_project = proof_plan.project_toolchains

    def selected_sdk(root, *, environ, cwd):
        assert cwd is None
        assert root == selected_root
        assert environ["RUSTFLAGS"] == baseline["RUSTFLAGS"]
        return (root / "sdk-selector").read_text(encoding="utf-8")

    def sdk_delta(installation, *, environ, rust_target=None):
        assert rust_target is None
        assert installation == "selected SDK"
        return {
            "MOLT_WASI_SYSROOT": "/selected/sdk/sysroot",
            "MOLT_PROJECTION_ORDER": "projection",
        }

    def project(policies, names, *, environ, root, cwd=None):
        if admissions:
            assert dict(environ) == baseline
            with pytest.raises(TypeError):
                environ["MOLT_PROJECTION_ORDER"] = "mutated"
        projections.append(names)
        return real_project(
            policies,
            names,
            environ=environ,
            root=root,
            cwd=cwd,
        )

    def fingerprints(_policies, names, *, environment, **_admission):
        admissions.append(names)
        # Admission probes the aggregate projection it is handed, and the
        # process environment never carries it: a later admission in a
        # long-lived process starts from the same baseline.
        assert environment.get(target_flags) == baseline.get(target_flags)
        assert environment.get(target_linker) == baseline.get(target_linker)
        assert environment["RUSTFLAGS"] == baseline["RUSTFLAGS"]
        assert os.environ.get(target_flags) == baseline.get(target_flags)
        # A probe that writes the process environment anyway must not reach a
        # child, which runs from the retained baseline.
        monkeypatch.setenv("MOLT_ADMISSION_ONLY", "probe-only")
        return {name: {"identity_sha256": "0" * 64} for name in names}

    monkeypatch.setattr(llvm_toolchain, "selected_wasi_sdk_installation", selected_sdk)
    monkeypatch.setattr(llvm_toolchain, "wasm_toolchain_environment_delta", sdk_delta)
    monkeypatch.setattr(proof_plan, "project_toolchains", project)
    monkeypatch.setattr(proof_plan, "toolchain_fingerprints", fingerprints)
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    policies = (
        proof_plan.ToolchainPolicy("python", {}),
        proof_plan.ToolchainPolicy("cargo", {}),
        proof_plan.ToolchainPolicy("sdk-image", {"projection": "wasi-sdk"}),
        proof_plan.ToolchainPolicy("sdk-group", {"members": ["sdk-image"]}),
    )
    commands = []
    outputs = {}
    for name in ("pure-rust", "sdk", "sdk-sibling"):
        output = tmp_path / f"{name}.json"
        outputs[name] = output
        command = _synthetic_executor_command(name)
        commands.append(
            replace(
                command,
                data={
                    **command.data,
                    "timeout_seconds": _REAL_CHILD_DEADLINE_SECONDS,
                    "toolchains": ["python", "cargo"]
                    + ([] if name == "pure-rust" else ["sdk-group"]),
                    "env": {}
                    if name == "pure-rust"
                    else {
                        "MOLT_PROJECTION_ORDER": "command",
                        "RUSTFLAGS": "--cfg ordered_command_override",
                    },
                    "argv": [
                        sys.executable,
                        "-c",
                        "import json,os,pathlib; "
                        f"pathlib.Path({str(output)!r}).write_text("
                        f"json.dumps({{key: os.environ.get(key) for key in {observed_keys!r}}}), "
                        "encoding='utf-8')",
                    ],
                },
            )
        )
    plan = replace(
        _synthetic_executor_plan(tuple(commands), limits={"resource-a": 1}),
        path=selected_root / "tools" / "proof_plan.toml",
        toolchain_policies=policies,
    )
    assert proof_plan.execute_commands(plan, commands, tmp_path / "receipt.json") == 0
    pure = json.loads(outputs["pure-rust"].read_text(encoding="utf-8"))
    assert pure == {key: baseline.get(key) for key in observed_keys}
    for name in ("sdk", "sdk-sibling"):
        assert json.loads(outputs[name].read_text(encoding="utf-8")) == {
            target_flags: baseline.get(target_flags),
            target_linker: baseline.get(target_linker),
            "MOLT_WASI_SYSROOT": "/selected/sdk/sysroot",
            "RUSTFLAGS": "--cfg ordered_command_override",
            "MOLT_PROJECTION_ORDER": "command",
            "MOLT_ADMISSION_ONLY": None,
        }
    assert admissions == [("python", "cargo", "sdk-image")]
    assert projections == [
        ("python", "cargo", "sdk-image"),  # aggregate admission
        ("python", "cargo"),
        ("python", "cargo", "sdk-image"),  # one shared SDK execution projection
    ]


def test_admission_leaves_the_process_environment_for_the_next_admission(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A long-lived landing runner admits batch after batch in one process.

    On 2026-10-21 admission wrote its WASI SDK projection into ``os.environ``.
    The queue runner's next batch then built zlib-rs tests with
    ``-C link-self-contained=no`` it never selected, and wasm-ld failed with no
    ``_start``. Each admission must probe only its own projection and leave the
    process environment exactly as it found it.
    """
    target_flags = "CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS"
    monkeypatch.delenv(target_flags, raising=False)
    sdk_projection = {
        target_flags: "-C link-self-contained=no",
        "PATH": f"/pinned/sdk/bin{os.pathsep}{os.environ.get('PATH', '')}",
    }

    def project(policies, names, *, environ, root, cwd=None):
        delta = dict(sdk_projection) if "sdk" in names else {}
        return proof_plan.ToolchainProjection(delta=delta, missing=())

    probed = []

    def fingerprints(_policies, names, *, environment, **_admission):
        probed.append((names, environment.get(target_flags)))
        return {name: {"identity_sha256": "0" * 64} for name in names}

    monkeypatch.setattr(proof_plan, "project_toolchains", project)
    monkeypatch.setattr(proof_plan, "toolchain_fingerprints", fingerprints)
    policies = (
        proof_plan.ToolchainPolicy("sdk", {}),
        proof_plan.ToolchainPolicy("python", {}),
    )
    before = dict(os.environ)
    first = proof_plan.admit_toolchains(
        policies,
        ("sdk",),
        environ=os.environ,
        root=tmp_path,
        python_executable=Path(sys.executable),
    )
    second = proof_plan.admit_toolchains(
        policies,
        ("python",),
        environ=os.environ,
        root=tmp_path,
        python_executable=Path(sys.executable),
    )
    assert dict(os.environ) == before
    assert first.environment == sdk_projection
    assert second.environment == {}
    assert probed == [
        (("sdk",), "-C link-self-contained=no"),
        (("python",), None),
    ]


def test_version_probe_searches_the_probed_environment_not_the_process(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A probe finds the tool the probed environment's PATH selects.

    A decoy of the same name sits on the process PATH. The probe must pick the
    probed environment's image, and a probe of an environment without the tool
    must not fall back to the process PATH and find the decoy.
    """
    selected = tmp_path / "selected-bin"
    ambient = tmp_path / "ambient-bin"
    empty = tmp_path / "empty-bin"
    for directory in (selected, ambient, empty):
        directory.mkdir()
    name = "probe-only-tool"
    image = name + (".exe" if os.name == "nt" else "")
    for directory, content in ((selected, b"selected image"), (ambient, b"decoy")):
        (directory / image).write_bytes(content)
        (directory / image).chmod(0o755)
    monkeypatch.setenv("PATH", str(ambient))
    policy = proof_plan.ToolchainPolicy(
        name,
        {
            "executable": name,
            "version_args": ["--version"],
            "version_pattern": r"probe-only-tool 4\.5\.6",
        },
    )

    def fake_run(argv, **_kwargs):
        return subprocess.CompletedProcess(argv, 0, "probe-only-tool 4.5.6\n", "")

    install_module_view(
        monkeypatch, "subprocess", subprocess, toolchain_probe, run=fake_run
    )
    found = proof_plan._version_fingerprint(
        policy,
        environment={**os.environ, "PATH": str(selected)},
        python_executable=Path(sys.executable),
    )
    assert found is not None
    assert Path(found["path"]) == (selected / image).absolute()
    assert (
        proof_plan._version_fingerprint(
            policy,
            environment={**os.environ, "PATH": str(empty)},
            python_executable=Path(sys.executable),
        )
        is None
    )


def test_probe_resolves_a_bare_command_in_its_own_environment(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Windows' CreateProcess searches the caller's PATH, not the child's.

    So a bare probe command (a content resolver's `node`, `rustup` or `elan`)
    is resolved in the probe's own environment before launch, and a decoy on
    the process PATH is never launched.
    """
    selected = tmp_path / "selected-bin"
    ambient = tmp_path / "ambient-bin"
    for directory in (selected, ambient):
        directory.mkdir()
    name = "probe-resolver"
    image = name + (".exe" if os.name == "nt" else "")
    for directory, content in ((selected, b"selected image"), (ambient, b"decoy")):
        (directory / image).write_bytes(content)
        (directory / image).chmod(0o755)
    monkeypatch.setenv("PATH", str(ambient))
    launched = []

    def fake_run(argv, **_kwargs):
        launched.append(argv)
        return subprocess.CompletedProcess(argv, 0, "ok\n", "")

    install_module_view(
        monkeypatch, "subprocess", subprocess, toolchain_probe, run=fake_run
    )
    toolchain_probe.run_toolchain_probe(
        "probe",
        [name, "which", "tool"],
        stage="content resolver",
        cwd=tmp_path,
        environment={**os.environ, "PATH": str(selected)},
    )
    ((executable, *rest),) = launched
    assert Path(executable).resolve() == (selected / image).resolve()
    assert rest == ["which", "tool"]


def test_executor_writes_command_profiles_outside_the_source_tree(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # 2026-11-13: CI's docs gates passed `--receipt proof-receipts/x.json` and
    # each command's profile went to `proof-receipts/x.d/` inside the checkout;
    # every test that ran a guarded child under the storage authority failed.
    from molt.memory_guard_paths import harness_guard_artifact_dir

    command = _synthetic_executor_command("profiled")
    plan = _synthetic_executor_plan((command,), limits={"resource-a": 1})
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(proof_plan, "toolchain_fingerprints", _admit_synthetic_python)
    seen: list[Path] = []

    def run(
        _plan: object,
        current: proof_receipts.ReceiptCommand,
        _cancel: object,
        *,
        environment: dict[str, str],
        memory_limit: object,
        allocation: object = None,
    ) -> object:
        seen.append(Path(environment["MOLT_GUARD_PROFILE_LOG"]))
        return _successful_synthetic_record(current)

    monkeypatch.setattr(proof_plan, "_run_command", run)
    receipt = tmp_path / "proof-receipts" / "family.json"
    assert proof_plan.execute_commands(plan, (command,), receipt) == 0
    (profile,) = seen
    assert not profile.is_relative_to(receipt.parent)
    assert not profile.is_relative_to(proof_plan.ROOT)
    assert profile.is_relative_to(
        harness_guard_artifact_dir(proof_plan.ROOT, os.environ)
    )
    assert profile.name == "profiled.attempt-1.profile.jsonl"


def test_executor_preserves_admitted_path_provider_when_managed_projection_is_missing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    command = _synthetic_executor_command("admitted-path")
    plan = _synthetic_executor_plan((command,), limits={"resource-a": 1})
    baseline_path = os.environ["PATH"]
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(proof_plan, "toolchain_fingerprints", _admit_synthetic_python)
    monkeypatch.setattr(
        proof_plan,
        "project_toolchains",
        lambda *_args, **_kwargs: proof_plan.ToolchainProjection(
            {}, ("managed SDK is not installed; admitted PATH image is available",)
        ),
    )

    def run(
        _plan: object,
        current: proof_plan.ProofCommand,
        _cancel: threading.Event,
        *,
        environment: Mapping[str, str],
        memory_limit: int | None,
        allocation: object = None,
    ) -> dict[str, object]:
        assert environment["PATH"] == baseline_path
        with pytest.raises(TypeError):
            environment["PATH"] = "/mutated"  # ty: ignore[invalid-assignment]
        return _successful_synthetic_record(current)

    monkeypatch.setattr(proof_plan, "_run_command", run)
    assert proof_plan.execute_commands(plan, (command,), tmp_path / "receipt.json") == 0


def test_executor_emits_measured_receipt(tmp_path: Path, monkeypatch) -> None:
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    cell = proof_plan.MatrixCell(
        "local-executor-cell",
        {
            "id": "local-executor-cell",
            "os": proof_plan._normalized_os(),
            "arch": proof_plan._normalized_arch(),
            "python": f"{sys.version_info.major}.{sys.version_info.minor}",
            "backend": "python-tooling",
            "target": "host",
            "profile": "test",
        },
    )
    command = proof_plan.ProofCommand(
        "python.static.synthetic",
        {
            "id": "python.static.synthetic",
            "family": "python_static",
            "cell": cell.id,
            "tiers": ["test"],
            "resource_class": "python-static",
            "timeout_seconds": _REAL_CHILD_DEADLINE_SECONDS,
            "cache_domain": "none",
            "dependencies": [],
            "timeout_env": ["MOLT_INNER_TIMEOUT"],
            "env": {"MOLT_EXECUTOR_MARKER": "canonical"},
            "argv": [
                sys.executable,
                "-c",
                "import os; assert os.environ['MOLT_INNER_TIMEOUT'] == "
                f"'{_REAL_CHILD_DEADLINE_SECONDS}'; "
                "assert os.environ['MOLT_EXECUTOR_MARKER'] == 'canonical'",
            ],
            "toolchains": ["python"],
        },
    )
    receipt_path = tmp_path / "receipt.json"
    test_plan = replace(PLAN, matrix_cells=(cell,), commands=(command,))
    assert proof_plan.execute_commands(test_plan, (command,), receipt_path) == 0
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert receipt["status"] == "success"
    assert receipt["source_tree_state"] == "clean"
    assert receipt["executed_partitions"] == [command.id]
    record = receipt["commands"][0]
    assert record["duration_seconds"] > 0
    assert record["child_cpu_seconds"] >= 0
    assert record["executed_argv"][0] == sys.executable
    assert record["peak_rss_bytes"] > 0
    assert record["cache_disposition"] == "not-applicable"
    assert record["timeout_env"] == ["MOLT_INNER_TIMEOUT"]
    assert record["environment_overrides"] == {"MOLT_EXECUTOR_MARKER": "canonical"}
    assert receipt["toolchains"]
    assert receipt["execution"]["schema"] == "molt.proof-plan-dag-executor.v2"
    assert receipt["execution"]["peak_active_commands"] == 1
    assert receipt["execution"]["global_stop_triggered"] is False


def test_provisioned_lean_fingerprint_admits_formal_build_receipt(
    tmp_path: Path, monkeypatch
) -> None:
    """A provisioned exact Lean identity must cross the receipt scheduling gate."""
    command = next(
        command for command in PLAN.commands if command.id == "formal.lean.build"
    )
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    observed_toolchains: list[tuple[str, ...]] = []

    def fake_fingerprints(
        _plan: proof_plan.ProofPlan, names: tuple[str, ...], **_admission: object
    ) -> dict[str, dict[str, str]]:
        observed_toolchains.append(names)
        return {
            name: {
                "identity_sha256": "0" * 64,
                "version": f"Lean (version {_LEAN_PIN})"
                if name == "lean"
                else f"{name} synthetic",
            }
            for name in names
        }

    monkeypatch.setattr(proof_plan, "toolchain_fingerprints", fake_fingerprints)
    monkeypatch.setattr(
        proof_plan,
        "_run_command",
        lambda _plan, current, _cancel, *, environment, memory_limit, allocation=None: (
            _successful_synthetic_record(current)
        ),
    )
    receipt_path = tmp_path / "formal-lean-receipt.json"

    assert proof_plan.execute_commands(PLAN, (command,), receipt_path) == 0
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert observed_toolchains == [tuple(command.data["toolchains"])]
    assert receipt["status"] == "success"
    assert receipt["executed_partitions"] == ["formal.lean.build"]
    assert receipt["execution"]["scheduled_commands"] == 1
    assert receipt["commands"][0]["status"] == "success"


def _synthetic_executor_command(
    command_id: str,
    *,
    dependencies: list[str] | None = None,
    resource_class: str = "resource-a",
) -> proof_plan.ProofCommand:
    return proof_plan.ProofCommand(
        command_id,
        {
            "id": command_id,
            "family": "synthetic",
            "cell": "synthetic-cell",
            "tiers": ["test"],
            "resource_class": resource_class,
            "timeout_seconds": 10,
            "cache_domain": "none",
            "dependencies": dependencies or [],
            "argv": [sys.executable, "-c", "pass"],
            "toolchains": ["python"],
        },
    )


def _synthetic_executor_plan(
    commands: tuple[proof_plan.ProofCommand, ...],
    *,
    limits: dict[str, int],
    max_workers: int = 2,
) -> proof_plan.ProofPlan:
    return replace(
        PLAN,
        commands=commands,
        executor_max_workers=max_workers,
        resource_policies=tuple(
            proof_plan.ResourcePolicy(name, limit) for name, limit in limits.items()
        ),
    )


def test_timeout_envelope_models_dependencies_and_resource_capacity() -> None:
    commands = (
        _synthetic_executor_command("synthetic.a"),
        _synthetic_executor_command("synthetic.b", resource_class="resource-b"),
        _synthetic_executor_command("synthetic.a-sibling"),
        _synthetic_executor_command("synthetic.after-a", dependencies=["synthetic.a"]),
    )
    plan = _synthetic_executor_plan(
        commands,
        limits={"resource-a": 1, "resource-b": 1},
    )
    envelope = plan.timeout_envelope("synthetic")
    assert envelope.projected_makespan_seconds == 30
    assert envelope.critical_path_seconds == 20
    assert envelope.resource_capacity_floor_seconds == {
        "resource-a": 30,
        "resource-b": 10,
    }
    projected = gen_proof_plan._envelope_record(
        plan, "synthetic", 60, job_reserve_seconds=10
    )
    assert projected == {
        "budget_seconds": 60,
        "projected_makespan_seconds": 30,
        "critical_path_seconds": 20,
        "resource_capacity_floor_seconds": {"resource-a": 30, "resource-b": 10},
        "job_reserve_seconds": 10,
        "required_job_seconds": 40,
        "headroom_seconds": 20,
    }


def _successful_synthetic_record(
    command: proof_receipts.ReceiptCommand,
) -> dict[str, object]:
    return {
        **proof_receipts.command_record(command),
        "started_at": "2026-07-18T00:00:00+00:00",
        "duration_seconds": 0.01,
        "peak_rss_bytes": 1,
        "cache_disposition": "not-applicable",
        "status": "success",
        "returncode": 0,
        "guard_metrics_schema": "molt.guarded-command-metrics.v1",
        "evidence_outputs": [],
    }


def test_executor_hashes_declared_evidence_and_rejects_zero_work(
    tmp_path: Path, monkeypatch
) -> None:
    # Declared evidence is checkout-relative. Resolve it in the test's own
    # directory, so concurrent sessions never see the checkout change.
    monkeypatch.setattr(
        proof_receipts, "_evidence_path", lambda root, relative: tmp_path / relative
    )
    relative = "proof-results/tests/result.json"
    output = tmp_path / relative
    producer = _synthetic_executor_command("synthetic.evidence")
    producer = replace(
        producer,
        data={
            **producer.data,
            "timeout_seconds": _REAL_CHILD_DEADLINE_SECONDS,
            "evidence_outputs": [relative],
            "argv": [
                sys.executable,
                "-c",
                "from pathlib import Path; "
                f"p=Path({str(output)!r}); p.parent.mkdir(parents=True, exist_ok=True); "
                "p.write_text('{\"ok\":true}', encoding='utf-8')",
            ],
        },
    )
    plan = _synthetic_executor_plan((producer,), limits={"resource-a": 1})
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(
        proof_plan,
        "toolchain_fingerprints",
        _admit_synthetic_python,
    )
    receipt_path = tmp_path / "receipt.json"
    assert proof_plan.execute_commands(plan, (producer,), receipt_path) == 0
    record = json.loads(receipt_path.read_text(encoding="utf-8"))["commands"][0]
    assert record["declared_evidence_outputs"] == [relative]
    assert record["evidence_outputs"][0]["path"] == relative
    assert record["evidence_outputs"][0]["total_size_bytes"] > 0

    missing = replace(
        producer,
        id="synthetic.missing-evidence",
        data={
            **producer.data,
            "id": "synthetic.missing-evidence",
            "argv": [sys.executable, "-c", "pass"],
        },
    )
    missing_plan = _synthetic_executor_plan((missing,), limits={"resource-a": 1})
    missing_receipt = tmp_path / "missing.json"
    assert proof_plan.execute_commands(missing_plan, (missing,), missing_receipt) == 2
    missing_record = json.loads(missing_receipt.read_text(encoding="utf-8"))[
        "commands"
    ][0]
    assert missing_record["status"] == "failure"
    assert "evidence output is missing" in missing_record["evidence_error"]


def test_executor_binds_the_verified_checkout_commit_into_source_bound_argv(
    tmp_path: Path, monkeypatch
) -> None:
    monkeypatch.setattr(
        proof_receipts, "_evidence_path", lambda root, relative: tmp_path / relative
    )
    relative = "proof-receipts/evidence/tests/bound-source.txt"
    output = tmp_path / relative
    producer = _synthetic_executor_command("synthetic.source-bound")
    producer = replace(
        producer,
        data={
            **producer.data,
            "timeout_seconds": _REAL_CHILD_DEADLINE_SECONDS,
            "evidence_outputs": [relative],
            # The child writes back the argument it actually received.
            "argv": [
                sys.executable,
                "-c",
                "import pathlib, sys; "
                f"pathlib.Path({str(output)!r}).write_text(sys.argv[1], "
                "encoding='utf-8')",
                proof_plan.PROOF_SOURCE_COMMIT_PLACEHOLDER,
            ],
        },
    )
    assert producer.binds_source_commit
    plan = _synthetic_executor_plan((producer,), limits={"resource-a": 1})
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(
        proof_plan,
        "toolchain_fingerprints",
        _admit_synthetic_python,
    )
    receipt_path = tmp_path / "receipt.json"
    assert proof_plan.execute_commands(plan, (producer,), receipt_path) == 0

    head = run_guarded_test_process(
        ["git", "-C", str(proof_plan.ROOT), "rev-parse", "--verify", "HEAD^{commit}"],
        check=True,
    ).stdout.strip()
    assert output.read_text(encoding="utf-8") == head
    # The receipt keeps the declared template; the commit is its own field.
    record = json.loads(receipt_path.read_text(encoding="utf-8"))["commands"][0]
    assert record["argv"][-1] == proof_plan.PROOF_SOURCE_COMMIT_PLACEHOLDER


@pytest.mark.skipif(os.name == "nt", reason="the PATH decoy is a POSIX shell script")
def test_a_bare_python_argv0_runs_the_admitted_environment_interpreter(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """HF-755: the first ``python3`` on PATH (Xcode's on macOS) never runs a proof."""
    decoy = tmp_path / "decoy-bin"
    decoy.mkdir()
    decoy_ran = tmp_path / "decoy-ran"
    for name in ("python", "python3"):
        script = decoy / name
        script.write_text(
            f"#!/bin/sh\ntouch {shlex.quote(str(decoy_ran))}\nexit 3\n",
            encoding="utf-8",
        )
        script.chmod(0o755)
    monkeypatch.setenv("PATH", os.pathsep.join((str(decoy), os.environ["PATH"])))
    output = tmp_path / "interpreter.txt"
    producer = _synthetic_executor_command("synthetic.bare-python")
    producer = replace(
        producer,
        data={
            **producer.data,
            "timeout_seconds": _REAL_CHILD_DEADLINE_SECONDS,
            # The child reports the interpreter that actually ran it.
            "argv": [
                "python3",
                "-c",
                "import pathlib, sys; "
                "pathlib.Path(sys.argv[1]).write_text(sys.executable, encoding='utf-8')",
                str(output),
            ],
        },
    )
    plan = _synthetic_executor_plan((producer,), limits={"resource-a": 1})
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(
        proof_plan,
        "toolchain_fingerprints",
        _admit_synthetic_python,
    )
    assert (
        proof_plan.execute_commands(plan, (producer,), tmp_path / "receipt.json") == 0
    )

    assert not decoy_ran.exists()
    assert output.read_text(encoding="utf-8") == sys.executable
    # A path-qualified interpreter is the row's explicit choice and stays as written.
    explicit = replace(producer, data={**producer.data, "argv": ["/opt/python3", "-V"]})
    assert proof_plan.resolved_command_argv(explicit) == ("/opt/python3", "-V")


def test_source_bound_commands_bind_one_whole_placeholder_in_ci_tiers() -> None:
    row = next(
        command
        for command in PLAN.commands
        if command.id == "repository.structural-debt.receipt"
    )

    def row_errors(**changes: object) -> list[str]:
        mutated = replace(row, data={**row.data, **changes})
        commands = tuple(
            mutated if command.id == row.id else command for command in PLAN.commands
        )
        return [
            error
            for error in replace(PLAN, commands=commands).validate()
            if error.startswith(f"{row.id}:")
        ]

    assert row.binds_source_commit
    assert row_errors() == []
    embedded = [
        *row.argv[:-2],
        f"--source-sha={proof_plan.PROOF_SOURCE_COMMIT_PLACEHOLDER}",
    ]
    assert row_errors(argv=embedded) == [
        f"{row.id}: '{{proof_source_commit}}' must be a whole argv element: "
        f"'--source-sha={{proof_source_commit}}'"
    ]
    assert row_errors(argv=[*row.argv[:-1], "{proof_commit}"]) == [
        f"{row.id}: unknown argv placeholder '{{proof_commit}}'"
    ]
    assert row_errors(tiers=["pre-push", "main"]) == [
        f"{row.id}: a source-bound command cannot run in the pre-push tier"
    ]
    assert row_errors(evidence_outputs=[]) == [
        f"{row.id}: a source-bound command must declare evidence_outputs"
    ]


_PROFILED_SUITES = (
    # (command, job, family, receipt artifact, evidence directory)
    (
        "repository.docs-tests",
        "repository-tests",
        "repository_tests",
        "proof-receipt-repository-tests",
        "repository-docs-tests",
    ),
    (
        "repository.dev-tool-tests",
        "repository-dev-tests",
        "repository_dev_tests",
        "proof-receipt-repository-dev-tests",
        "repository-dev-tool-tests",
    ),
)


def test_profiled_suites_are_the_two_repository_pytest_jobs() -> None:
    profiled = [
        command.id
        for command in PLAN.commands
        if any(argument.startswith("--molt-profile") for argument in command.argv)
    ]
    assert profiled == [row[0] for row in _PROFILED_SUITES]


@pytest.mark.parametrize(
    ("command_id", "job_name", "family", "artifact", "evidence"), _PROFILED_SUITES
)
def test_docs_profile_is_command_owned_and_transported_with_proof_receipt(
    command_id: str, job_name: str, family: str, artifact: str, evidence: str
) -> None:
    command = next(command for command in PLAN.commands if command.id == command_id)
    assert command.data["argv"] == [
        "uv",
        "run",
        "python3",
        "-m",
        "pytest",
        "-q",
        "-n",
        "auto",
        "-p",
        "tools.pytest_profile",
        f"--molt-profile=proof-receipts/evidence/{evidence}/pytest-profile.json",
    ]
    # The directory owns controller and worker siblings for cleanup and hashing.
    assert command.evidence_outputs == (f"proof-receipts/evidence/{evidence}",)
    assert command.data["timeout_seconds"] == 900
    root = Path(__file__).resolve().parents[1]
    job = proof_plan._workflow_job_block(
        (root / ".github/workflows/ci.yml").read_text(encoding="utf-8"), job_name
    )
    assert job is not None
    assert (
        f"python3 tools/proof_plan.py --run-family {family} "
        f"--receipt proof-receipts/{family}.json"
    ) in job
    # A diagnostics-only upload passes the broad path-presence validator but
    # neither real receipt receiver downloads it. Bind the actual upload step.
    uploads = [
        step
        for step in re.split(r"(?m)^      - name: ", job)
        if f"          name: {artifact}\n" in step
    ]
    assert len(uploads) == 1
    upload = uploads[0]
    assert "uses: actions/upload-artifact@" in upload
    assert (
        "          path: |\n"
        f"            proof-receipts/{family}.json\n"
        f"            proof-receipts/evidence/{evidence}\n"
    ) in upload
    assert "          include-hidden-files: true\n" in upload
    assert (
        f"if: always() && (hashFiles('proof-receipts/{family}.json') != '' "
        f"|| hashFiles('proof-receipts/evidence/{evidence}/*.json') != '')"
    ) in upload


def test_repository_policy_upload_includes_e4_in_the_verdict_artifact() -> None:
    root = Path(__file__).resolve().parents[1]
    workflow = (root / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    job = proof_plan._workflow_job_block(workflow, "docs-gates")
    assert job is not None
    (receipt_upload,) = [
        step
        for step in re.split(r"(?m)^      - name: ", job)
        if "          name: proof-receipt-repository-policy\n" in step
    ]
    assert "uses: actions/upload-artifact@" in receipt_upload
    assert "            proof-receipts/repository_policy.json\n" in receipt_upload
    assert "            proof-receipts/evidence/e4/*.json\n" in receipt_upload


def test_every_family_transports_its_declared_evidence() -> None:
    row = next(
        command
        for command in PLAN.commands
        if command.id == "repository.structural-debt.receipt"
    )
    untransported = "proof-receipts/evidence/e4/untransported.json"
    commands = tuple(
        replace(command, data={**command.data, "evidence_outputs": [untransported]})
        if command.id == row.id
        else command
        for command in PLAN.commands
    )
    assert (
        f"repository_policy: workflow artifact transport omits {untransported!r}"
        in replace(PLAN, commands=commands).validate()
    )


def test_queue_admits_source_bound_commands_only_through_the_executor() -> None:
    row = next(
        command
        for command in PLAN.commands
        if command.id == "repository.structural-debt.receipt"
    )
    bound = [*row.argv[:-1], "0" * 40]
    for argv in (list(row.argv), bound):
        with pytest.raises(ValueError, match="must match its registered command"):
            command_admission._command_registration(argv, has_python=True, has_uv=True)
    check = next(
        command
        for command in PLAN.commands
        if command.id == "repository.structural-debt"
    )
    kind, _toolchains, ids, _units = command_admission._command_registration(
        list(check.argv), has_python=True, has_uv=True
    )
    assert (kind, ids) == ("proof-plan", ["repository.structural-debt"])


def test_executor_schedules_dependencies_and_resources_with_deterministic_receipts(
    tmp_path: Path, monkeypatch
) -> None:
    commands = (
        _synthetic_executor_command("synthetic.a"),
        _synthetic_executor_command("synthetic.b", resource_class="resource-b"),
        _synthetic_executor_command("synthetic.a-sibling"),
        _synthetic_executor_command("synthetic.after-a", dependencies=["synthetic.a"]),
    )
    plan = _synthetic_executor_plan(commands, limits={"resource-a": 1, "resource-b": 1})
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(
        proof_plan,
        "toolchain_fingerprints",
        _admit_synthetic_python,
    )
    active_by_resource = {"resource-a": 0, "resource-b": 0}
    peak_by_resource = {"resource-a": 0, "resource-b": 0}
    start_order: list[str] = []
    events: list[str] = []
    lock = threading.Lock()

    def fake_run(
        _plan: proof_plan.ProofPlan,
        command: proof_plan.ProofCommand,
        _cancel: threading.Event,
        *,
        environment: Any,
        memory_limit: int | None,
        allocation=None,
    ) -> dict[str, object]:
        resource = str(command.data["resource_class"])
        with lock:
            start_order.append(command.id)
            events.append(f"start:{command.id}")
            active_by_resource[resource] += 1
            peak_by_resource[resource] = max(
                peak_by_resource[resource], active_by_resource[resource]
            )
        time.sleep(0.03 if command.id == "synthetic.a" else 0.01)
        with lock:
            active_by_resource[resource] -= 1
            events.append(f"finish:{command.id}")
        return _successful_synthetic_record(command)

    monkeypatch.setattr(proof_plan, "_run_command", fake_run)
    receipt_path = tmp_path / "receipt.json"
    assert proof_plan.execute_commands(plan, commands, receipt_path) == 0
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert [record["id"] for record in receipt["commands"]] == [
        command.id for command in commands
    ]
    assert receipt["executed_partitions"] == [command.id for command in commands]
    assert receipt["execution"]["peak_active_commands"] == 2
    assert receipt["execution"]["peak_active_by_resource"] == {
        "resource-a": 1,
        "resource-b": 1,
    }
    assert peak_by_resource == {"resource-a": 1, "resource-b": 1}
    assert start_order[:2] == ["synthetic.a", "synthetic.b"]
    assert events.index("start:synthetic.after-a") > events.index("finish:synthetic.a")


@pytest.mark.parametrize("status, returncode", [("failure", 7), ("timeout", 124)])
def test_executor_partition_failure_preserves_independent_work_and_blocks_dependents(
    tmp_path: Path,
    monkeypatch,
    status: str,
    returncode: int,
) -> None:
    commands = (
        _synthetic_executor_command("synthetic.fail"),
        _synthetic_executor_command("synthetic.live", resource_class="resource-b"),
        _synthetic_executor_command(
            "synthetic.blocked", dependencies=["synthetic.fail"]
        ),
        _synthetic_executor_command(
            "synthetic.blocked-child", dependencies=["synthetic.blocked"]
        ),
        _synthetic_executor_command("synthetic.independent"),
        _synthetic_executor_command(
            "synthetic.after-live", dependencies=["synthetic.live"]
        ),
    )
    plan = _synthetic_executor_plan(commands, limits={"resource-a": 1, "resource-b": 1})
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(
        proof_plan,
        "toolchain_fingerprints",
        _admit_synthetic_python,
    )
    live_started = threading.Event()

    def fake_run(
        _plan: object,
        command: proof_plan.ProofCommand,
        cancel: threading.Event,
        *,
        environment: Mapping[str, str],
        memory_limit: int | None,
        allocation: object = None,
    ) -> dict[str, object]:
        if command.id == "synthetic.fail":
            assert live_started.wait(timeout=1)
            return {
                **_successful_synthetic_record(command),
                "status": status,
                "returncode": returncode,
                "failure_scope": "partition",
                "failure_reason": "ordinary command failure",
            }
        if command.id == "synthetic.live":
            live_started.set()
            assert not cancel.wait(timeout=0.05)
        assert not command.id.startswith("synthetic.blocked")
        return _successful_synthetic_record(command)

    monkeypatch.setattr(proof_plan, "_run_command", fake_run)
    receipt_path = tmp_path / "receipt.json"
    assert proof_plan.execute_commands(plan, commands, receipt_path) == returncode
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert receipt["status"] == "failure"
    assert [record["id"] for record in receipt["commands"]] == [
        command.id for command in commands
    ]
    assert [record["status"] for record in receipt["commands"]] == [
        status,
        "success",
        "skipped",
        "skipped",
        "success",
        "success",
    ]
    assert receipt["commands"][2]["blocked_by"] == ["synthetic.fail"]
    assert receipt["commands"][3]["blocked_by"] == ["synthetic.fail"]
    assert receipt["execution"]["global_stop_triggered"] is False
    assert receipt["execution"]["cancelled_commands"] == 0
    assert receipt["execution"]["skipped_commands"] == 2


def _execute_synthetic_policy_commands(
    plan,
    commands,
    receipt_path,
    run_command,
    **execution_options,
):
    """Exercise the scheduler's caller policy without tool/process admission."""
    return proof_executor.execute_commands(
        plan,
        commands,
        receipt_path,
        _source_tree_changes=execution_options.pop("_source_tree_changes", lambda: ()),
        toolchain_fingerprints=_admit_synthetic_python,
        _authority_sha256=lambda _plan: "0" * 64,
        _source_identity=lambda: {"commit": "a" * 40, "tree": "b" * 40},
        _normalized_os=lambda: "linux",
        _normalized_arch=lambda: "x86_64",
        _required_toolchains=lambda command: command.toolchains,
        _run_command=run_command,
        _cache_disposition=lambda _command: "none",
        _pytest_worker_bytes=execution_options.pop(
            "_pytest_worker_bytes",
            lambda command: pytest.fail(f"{command.id} declares no pytest demand"),
        ),
        **execution_options,
    )


@pytest.mark.parametrize("failure_first", [False, True])
@pytest.mark.parametrize("status, returncode", [("failure", 7), ("timeout", 124)])
@pytest.mark.parametrize(
    ("failure_policy", "failure_scope"),
    [
        (proof_executor.FailurePolicy.CANCEL_REMAINING, "partition"),
        (proof_executor.FailurePolicy.COLLECT_INDEPENDENT, "global"),
    ],
)
def test_executor_cancellation_policy_stops_active_and_queued_work_in_either_order(
    tmp_path, failure_first, status, returncode, failure_policy, failure_scope
):
    live = _synthetic_executor_command("synthetic.live")
    failure = _synthetic_executor_command("synthetic.fail", resource_class="resource-b")
    commands = (
        *((failure, live) if failure_first else (live, failure)),
        _synthetic_executor_command("synthetic.queued-a"),
        _synthetic_executor_command("synthetic.queued-b", resource_class="resource-b"),
    )
    plan = _synthetic_executor_plan(commands, limits={"resource-a": 1, "resource-b": 1})
    live_started = threading.Event()
    live_closed = threading.Event()
    started = []
    lock = threading.Lock()

    def run(_plan, command, cancel, allocation):
        with lock:
            started.append(command.id)
        if command.id == failure.id:
            assert live_started.wait(5), "live sibling did not reach its ready boundary"
            return {
                **_successful_synthetic_record(command),
                "status": status,
                "returncode": returncode,
                "failure_scope": failure_scope,
                "failure_reason": "independent assertion failed",
            }
        assert command.id == live.id, "queued work started after the stop trigger"
        live_started.set()
        assert cancel.wait(5), "executor joined a live sibling without cancelling it"
        live_closed.set()
        return {
            **_successful_synthetic_record(command),
            "status": "cancelled",
            "returncode": 130,
            "failure_scope": "global",
            "failure_reason": "executor cancellation",
        }

    receipt_path = tmp_path / "receipt.json"
    assert (
        _execute_synthetic_policy_commands(
            plan,
            commands,
            receipt_path,
            run,
            failure_policy=failure_policy,
        )
        == returncode
    )
    assert live_closed.is_set()
    assert set(started) == {live.id, failure.id}
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    records = {row["id"]: row for row in receipt["commands"]}
    assert [row["id"] for row in receipt["commands"]] == [
        command.id for command in commands
    ]
    assert {name: row["status"] for name, row in records.items()} == {
        live.id: "cancelled",
        failure.id: status,
        "synthetic.queued-a": "skipped",
        "synthetic.queued-b": "skipped",
    }
    assert records[failure.id]["failure_scope"] == failure_scope
    assert receipt["execution"]["failure_policy"] == failure_policy.value
    assert receipt["execution"]["failure_trigger"] == {
        "command_id": failure.id,
        "failure_scope": failure_scope,
        "reason": "independent assertion failed",
    }
    assert receipt["execution"]["global_stop_triggered"] is True
    assert receipt["execution"]["scheduled_commands"] == 2


def test_executor_cancellation_policy_preserves_racing_failures_and_trigger_returncode(
    tmp_path,
):
    commands = (
        _synthetic_executor_command("synthetic.earlier"),
        _synthetic_executor_command("synthetic.trigger", resource_class="resource-b"),
        _synthetic_executor_command("synthetic.live", resource_class="resource-c"),
        _synthetic_executor_command("synthetic.success", resource_class="resource-d"),
        _synthetic_executor_command(
            "synthetic.blocked", dependencies=["synthetic.trigger"]
        ),
    )
    plan = _synthetic_executor_plan(
        commands,
        limits={f"resource-{name}": 1 for name in "abcd"},
        max_workers=4,
    )
    ready = {
        name: threading.Event()
        for name in ("synthetic.earlier", "synthetic.live", "synthetic.success")
    }

    def run(_plan, command, cancel, allocation):
        if command.id == "synthetic.trigger":
            assert all(event.wait(5) for event in ready.values())
            return {
                **_successful_synthetic_record(command),
                "status": "failure",
                "returncode": 7,
                "failure_scope": "partition",
                "failure_reason": "trigger assertion failed",
            }
        assert command.id in ready, "blocked dependency entered execution"
        ready[command.id].set()
        assert cancel.wait(5), "failed partition did not cancel independent work"
        if command.id == "synthetic.earlier":
            # The runner supplies a classified actual failure after another
            # outcome requested cancellation; the scheduler must preserve it.
            return {
                **_successful_synthetic_record(command),
                "status": "failure",
                "returncode": 9,
                "failure_scope": "partition",
                "failure_reason": "racing assertion failed",
            }
        if command.id == "synthetic.success":
            return _successful_synthetic_record(command)
        return {
            **_successful_synthetic_record(command),
            "status": "cancelled",
            "returncode": 130,
            "failure_scope": "global",
            "failure_reason": "executor cancellation",
        }

    receipt_path = tmp_path / "receipt.json"
    assert (
        _execute_synthetic_policy_commands(
            plan,
            commands,
            receipt_path,
            run,
            failure_policy=proof_executor.FailurePolicy.CANCEL_REMAINING,
        )
        == 7
    )
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert [row["status"] for row in receipt["commands"]] == [
        "failure",
        "failure",
        "cancelled",
        "success",
        "skipped",
    ]
    assert [row["returncode"] for row in receipt["commands"][:4]] == [9, 7, 130, 0]
    assert receipt["execution"]["failure_trigger"] == {
        "command_id": "synthetic.trigger",
        "failure_scope": "partition",
        "reason": "trigger assertion failed",
    }
    assert receipt["commands"][-1]["blocked_by"] == ["synthetic.trigger"]
    assert receipt["executed_partitions"] == ["synthetic.success"]


@pytest.mark.parametrize("status", ["cancelled", "skipped"])
def test_executor_cancellation_policy_does_not_invent_a_failure_from_a_stopped_record(
    tmp_path, status
):
    commands = (
        _synthetic_executor_command("synthetic.stopped"),
        _synthetic_executor_command("synthetic.independent"),
    )
    plan = _synthetic_executor_plan(commands, limits={"resource-a": 1})
    started = []

    def run(_plan, command, cancel, allocation):
        assert not cancel.is_set()
        started.append(command.id)
        if command.id == "synthetic.stopped":
            return {
                **_successful_synthetic_record(command),
                "status": status,
                "returncode": None,
                "failure_scope": "partition",
                "failure_reason": "no actual failed command",
            }
        return _successful_synthetic_record(command)

    receipt_path = tmp_path / "receipt.json"
    assert (
        _execute_synthetic_policy_commands(
            plan,
            commands,
            receipt_path,
            run,
            failure_policy=proof_executor.FailurePolicy.CANCEL_REMAINING,
        )
        == 2
    )
    assert started == [command.id for command in commands]
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert receipt["execution"]["failure_trigger"] is None
    assert receipt["execution"]["global_stop_triggered"] is False
    assert receipt["commands"][-1]["status"] == "success"


def test_executor_default_policy_keeps_independent_partitions_collecting(tmp_path):
    commands = (
        _synthetic_executor_command("synthetic.fail"),
        _synthetic_executor_command("synthetic.independent"),
    )
    plan = _synthetic_executor_plan(commands, limits={"resource-a": 1})
    started = []

    def run(_plan, command, cancel, allocation):
        assert not cancel.is_set()
        started.append(command.id)
        if command.id == "synthetic.fail":
            return {
                **_successful_synthetic_record(command),
                "status": "failure",
                "returncode": 7,
                "failure_scope": "partition",
                "failure_reason": "ordinary command failure",
            }
        return _successful_synthetic_record(command)

    receipt_path = tmp_path / "receipt.json"
    assert _execute_synthetic_policy_commands(plan, commands, receipt_path, run) == 7
    assert started == [command.id for command in commands]
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert receipt["execution"]["failure_policy"] == "collect_independent"
    assert receipt["execution"]["failure_trigger"] == {
        "command_id": "synthetic.fail",
        "failure_scope": "partition",
        "reason": "ordinary command failure",
    }
    assert receipt["execution"]["global_stop_triggered"] is False
    assert receipt["commands"][-1]["status"] == "success"


def test_actual_rust_roots_continue_after_failure_without_overlapping_capacity(
    tmp_path: Path, monkeypatch
) -> None:
    """Exercise the declared Rust DAG with finite real guarded child bodies."""
    expected = [
        "rust.test.default-truth",
        "rust.test.compiler-authorities",
        "rust.test.ir-wasm-runtime-authorities",
        "rust.test.runtime-cold-lifecycle",
        "rust.test.runtime-extension-admission",
    ]
    declared = tuple(command for command in PLAN.commands if command.id in expected)
    assert [command.id for command in declared] == expected
    marker = tmp_path / "events.jsonl"
    lease = tmp_path / "active-child"
    body = tmp_path / "finite-rust-partition.py"
    body.write_text(
        "import json, os, pathlib, sys, time\n"
        "marker, lease = map(pathlib.Path, sys.argv[1:3])\n"
        "identity = sys.argv[3]\n"
        "fd = os.open(lease, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)\n"
        "def record(event):\n"
        "    with marker.open('a', encoding='utf-8') as output:\n"
        "        output.write(json.dumps([event, identity]) + '\\n')\n"
        "try:\n"
        "    record('start')\n"
        "    time.sleep(0.03)\n"
        "    record('finish')\n"
        "finally:\n"
        "    os.close(fd)\n"
        "    lease.unlink()\n"
        "raise SystemExit(7 if identity == 'rust.test.default-truth' else 0)\n",
        encoding="utf-8",
    )
    commands = tuple(
        replace(
            command,
            data={
                **command.data,
                "argv": [
                    sys.executable,
                    str(body),
                    str(marker),
                    str(lease),
                    command.id,
                ],
                "toolchains": ["python"],
                "timeout_seconds": _REAL_CHILD_DEADLINE_SECONDS,
                # These finite scheduler children emit the fixture marker, not
                # Cargo receipts. Never clear or claim real repository evidence.
                "evidence_outputs": [],
            },
        )
        for command in declared
    )
    # Preserve actual declaration dependencies, executor fanout and capacity.
    # Source/toolchain admission is supplied by this unit fixture; execution and
    # failure classification still use the real executor, guard and children.
    plan = replace(PLAN, commands=commands)
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(
        proof_plan,
        "toolchain_fingerprints",
        _admit_synthetic_python,
    )
    receipt_path = tmp_path / "receipt.json"
    assert proof_plan.execute_commands(plan, commands, receipt_path) == 7
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert receipt["status"] == "failure"
    # The receipt's successful-partition inventory intentionally omits failures.
    assert receipt["executed_partitions"] == expected[1:]
    assert [record["id"] for record in receipt["commands"]] == expected
    assert receipt["execution"]["scheduled_commands"] == len(expected)
    assert receipt["execution"]["completed_commands"] == len(expected)
    assert [record["status"] for record in receipt["commands"]] == [
        "failure",
        "success",
        "success",
        "success",
        "success",
    ]
    assert receipt["commands"][0]["failure_scope"] == "partition"
    assert receipt["execution"]["global_stop_triggered"] is False
    assert receipt["execution"]["peak_active_commands"] == 1
    assert (
        receipt["execution"]["peak_active_by_resource"]["compiler-build-resource"] == 1
    )
    assert [
        json.loads(line) for line in marker.read_text(encoding="utf-8").splitlines()
    ] == [[event, identity] for identity in expected for event in ("start", "finish")]
    assert not lease.exists()


def test_executor_does_not_convert_control_plane_interrupts_into_records(
    tmp_path: Path, monkeypatch
) -> None:
    command = _synthetic_executor_command("synthetic.interrupt")
    plan = _synthetic_executor_plan((command,), limits={"resource-a": 1})
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(
        proof_plan,
        "toolchain_fingerprints",
        _admit_synthetic_python,
    )

    def interrupt(
        _plan: proof_plan.ProofPlan,
        _command: proof_plan.ProofCommand,
        _cancel: threading.Event,
        *,
        environment: Any,
        memory_limit: int | None,
        allocation=None,
    ) -> dict[str, object]:
        raise KeyboardInterrupt

    monkeypatch.setattr(proof_plan, "_run_command", interrupt)
    with pytest.raises(KeyboardInterrupt):
        proof_plan.execute_commands(plan, (command,), tmp_path / "receipt.json")


@pytest.mark.parametrize("agent_home", [".codex", ".claude"])
def test_executor_global_stop_uses_guard_custody_to_reap_live_process_tree(
    tmp_path: Path, monkeypatch, agent_home: str
) -> None:
    # Keep the real child cancellation oracle active from ordinary CI checkouts:
    # a project data path in argv is not a host-helper identity. The actual
    # interpreter may itself also live under an agent-managed worktree.
    child_pid_path = tmp_path / agent_home / "worktrees" / "molt" / "guarded-child.pid"
    child_pid_path.parent.mkdir(parents=True)
    fail = _synthetic_executor_command("synthetic.fail")
    live = _synthetic_executor_command("synthetic.live", resource_class="resource-b")
    # The live command sleeps longer than any loaded host needs to start it,
    # so a run that ends sooner proves the global stop cancelled it.
    live_sleep_seconds = 60
    fail = replace(
        fail,
        data={
            **fail.data,
            "timeout_seconds": _REAL_CHILD_DEADLINE_SECONDS,
            "argv": [
                sys.executable,
                "-c",
                "import pathlib, sys, time\n"
                f"marker = pathlib.Path({str(child_pid_path)!r})\n"
                "deadline = time.monotonic() + 30.0\n"
                "while True:\n"
                "    try:\n"
                "        ready = marker.read_text().strip().isdecimal()\n"
                "    except FileNotFoundError:\n"
                "        ready = False\n"
                "    if ready:\n"
                "        break\n"
                "    if time.monotonic() >= deadline:\n"
                "        print('live child readiness deadline expired', file=sys.stderr)\n"
                "        raise SystemExit(97)\n"
                "    time.sleep(0.01)\n"
                "raise SystemExit(130)\n",
            ],
        },
    )
    child_code = f"import time; time.sleep({live_sleep_seconds})"
    live_code = (
        "import pathlib, subprocess, sys, time; "
        f"child=subprocess.Popen([sys.executable, '-c', {child_code!r}]); "
        f"pathlib.Path({str(child_pid_path)!r}).write_text(str(child.pid)); "
        f"time.sleep({live_sleep_seconds})"
    )
    live = replace(
        live,
        data={
            **live.data,
            "timeout_seconds": _REAL_CHILD_DEADLINE_SECONDS,
            "argv": [sys.executable, "-c", live_code],
        },
    )
    commands = (fail, live)
    plan = _synthetic_executor_plan(commands, limits={"resource-a": 1, "resource-b": 1})
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(
        proof_plan,
        "toolchain_fingerprints",
        _admit_synthetic_python,
    )

    started = time.monotonic()
    receipt_path = tmp_path / "receipt.json"
    assert proof_plan.execute_commands(plan, commands, receipt_path) == 130
    assert time.monotonic() - started < live_sleep_seconds
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert [record["status"] for record in receipt["commands"]] == [
        "failure",
        "cancelled",
    ]
    assert child_pid_path.is_file()
    child_pid = int(child_pid_path.read_text(encoding="utf-8"))
    deadline = time.monotonic() + 30.0
    while process_model.pid_alive(child_pid) and time.monotonic() < deadline:
        time.sleep(0.05)
    assert not process_model.pid_alive(child_pid)


def test_executor_process_custody_is_classified_by_subprocess_guard() -> None:
    owners = ("tools/proof_plan.py", "tools/toolchain_probe.py")
    allowlist = tuple(
        entry
        for entry in check_subprocess_guard_coverage.ALLOWLIST
        if entry.path in owners
    )
    audit = check_subprocess_guard_coverage.audit_paths(
        [proof_plan.ROOT / owner for owner in owners],
        root=proof_plan.ROOT,
        allowlist=allowlist,
        text_paths=(),
    )
    assert audit.ok
    assert audit.unexpected == ()
    assert audit.stale_allowlist == ()
    assert audit.expanded_allowlist == ()


def test_executor_refuses_uncommitted_source_attestation(
    tmp_path: Path, monkeypatch
) -> None:
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ("?? stray.py",))
    command = next(
        command for command in PLAN.commands if command.id == "python.static.ty"
    )
    with pytest.raises(ValueError, match=r"clean source tree.*: \?\? stray\.py"):
        proof_plan.execute_commands(PLAN, (command,), tmp_path / "receipt.json")
    assert not (tmp_path / "receipt.json").exists()


def test_source_tree_changes_names_every_dirty_entry(
    tmp_path: Path, monkeypatch
) -> None:
    def git(*args: str) -> None:
        run_guarded_test_process(
            ["git", "-C", str(tmp_path), *args], check=True, capture_output=True
        )

    git("init", "-q")
    git("config", "user.email", "proof@example.invalid")
    git("config", "user.name", "Proof")
    (tmp_path / "tracked.py").write_text("x = 1\n", encoding="utf-8")
    git("add", "tracked.py")
    git("commit", "-q", "-m", "seed")
    monkeypatch.setattr(proof_plan, "ROOT", tmp_path)
    assert proof_plan._source_tree_changes() == ()

    (tmp_path / "tracked.py").write_text("x = 2\n", encoding="utf-8")
    (tmp_path / "new file é.py").write_text("", encoding="utf-8")
    assert sorted(proof_plan._source_tree_changes()) == [
        " M tracked.py",
        "?? new file é.py",
    ]


def test_executor_preflight_error_is_visible_and_receipted(
    tmp_path, monkeypatch, capsys
):
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())

    def reject_toolchain(_plan, _names, **_admission):
        raise ValueError("toolchain contract violation: node version mismatch")

    monkeypatch.setattr(proof_plan, "toolchain_fingerprints", reject_toolchain)
    command = next(
        command for command in PLAN.commands if command.id == "python.static.ty"
    )
    receipt_path = tmp_path / "preflight.json"
    assert proof_plan.execute_commands(PLAN, (command,), receipt_path) == 2
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert receipt["commands"] == []
    assert receipt["status"] == "failure"
    message = capsys.readouterr().err
    assert "stage=toolchain-preflight executed=0" in message
    assert receipt["errors"][0] in message
    assert str(receipt_path) in message


def test_executor_rejects_source_mutation_during_partition(
    tmp_path: Path, monkeypatch, capsys
) -> None:
    states = iter(((), (), ("?? tools/stray.py", " M README.md")))
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: next(states))
    monkeypatch.setattr(
        proof_plan,
        "toolchain_fingerprints",
        _admit_synthetic_python,
    )
    monkeypatch.setattr(
        proof_plan,
        "_run_command",
        lambda _plan, command, _cancel, *, environment, memory_limit, allocation=None: {
            "id": command.id,
            "status": "success",
            "returncode": 0,
        },
    )
    command = next(
        command for command in PLAN.commands if command.id == "python.static.ty"
    )
    receipt_path = tmp_path / "receipt.json"
    assert proof_plan.execute_commands(PLAN, (command,), receipt_path) == 2
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert receipt["status"] == "failure"
    assert receipt["commands"][0]["source_changed"] is True
    reason = "source tree changed or is dirty: ?? tools/stray.py,  M README.md"
    assert receipt["commands"][0]["failure_reason"] == reason
    assert receipt["executed_partitions"] == []
    # The log names the failing command and the paths without the receipt.
    message = capsys.readouterr().err
    assert f"proof-plan: failed python.static.ty: {reason}" in message
    assert f"status=failure failed=1; receipt={receipt_path}" in message


def test_heavy_queue_projects_the_same_receipt_schema(
    tmp_path: Path, monkeypatch
) -> None:
    del monkeypatch
    summary = tmp_path / "summary.json"
    summary.write_text(json.dumps({"peak_total": {"rss_kb": 64}}), encoding="utf-8")
    command = ["cargo", "test"]
    envelope = command_admission.envelope_for_command(command)
    toolchains = {
        name: {"identity_sha256": hashlib.sha256(name.encode()).hexdigest()}
        for name in envelope["toolchains"]
    }
    receipt: Any = proof_queue_evidence._queue_proof_receipt(
        _sealed_terminal_row(
            {
                "run_id": "heavy-native-run",
                "logical_id": "heavy-native",
                "status": "passed",
                "returncode": 0,
                "command_json": json.dumps(command),
                "command_envelope_json": json.dumps(envelope),
                "cwd": str(tmp_path),
                "resource_family": "native-build",
                "started_at": "2026-07-18T00:00:00+00:00",
                "elapsed_s": 1.25,
                "summary_json": str(summary),
                "receipt_context_json": json.dumps(
                    {
                        "schema": PLAN.receipt_schema,
                        "authority_sha256": proof_plan._authority_sha256(PLAN),
                        "source_commit": proof_plan._source_commit(),
                        "source_tree": "d" * 40,
                        "source_tree_state": "clean",
                        "environment": {
                            "os": "windows",
                            "arch": "x86_64",
                            "python": "3.12",
                        },
                        "toolchains": toolchains,
                        "command_envelope": envelope,
                        "command_envelope_sha256": hashlib.sha256(
                            json.dumps(
                                envelope, sort_keys=True, separators=(",", ":")
                            ).encode()
                        ).hexdigest(),
                        "python_interpreters": {
                            "queue_control_plane": {"version": "3.14.3"},
                            "proof_command": {"version": "3.12.13"},
                        },
                        "source_custody": {
                            "evidence_eligible": True,
                            "ineligible_reasons": [],
                        },
                        "guard_receipt": {"sha256": "e" * 64},
                    }
                ),
            }
        )
    )
    assert receipt["schema"] == PLAN.receipt_schema
    assert receipt["authority_kind"] == "proof-queue-dynamic-command"
    assert receipt["source_tree_state"] == "clean"
    assert receipt["executed_partitions"] == ["queue.heavy-native"]
    assert receipt["commands"][0]["peak_rss_bytes"] == 64 * 1024  # type: ignore[index]


def test_heavy_queue_reuses_persisted_execution_receipt_context() -> None:
    command = ["cargo", "test"]
    envelope = command_admission.envelope_for_command(command)
    toolchains = {
        name: {"identity_sha256": hashlib.sha256(name.encode()).hexdigest()}
        for name in envelope["toolchains"]
    }
    context = {
        "schema": PLAN.receipt_schema,
        "authority_sha256": "a" * 64,
        "source_commit": "b" * 40,
        "source_tree": "d" * 40,
        "source_tree_state": "clean",
        "environment": {"os": "linux", "arch": "x86_64", "python": "3.12"},
        "toolchains": toolchains,
        "command_envelope": envelope,
        "command_envelope_sha256": hashlib.sha256(
            json.dumps(envelope, sort_keys=True, separators=(",", ":")).encode()
        ).hexdigest(),
        "source_custody": {
            "evidence_eligible": True,
            "ineligible_reasons": [],
        },
        "guard_receipt": {"sha256": "e" * 64},
    }
    row = _sealed_terminal_row(
        {
            "run_id": "heavy-native-run",
            "logical_id": "heavy-native",
            "status": "passed",
            "returncode": 0,
            "command_json": json.dumps(command),
            "command_envelope_json": json.dumps(envelope),
            "cwd": ".",
            "resource_family": "native-build",
            "started_at": "2026-07-18T00:00:00+00:00",
            "elapsed_s": 1.25,
            "summary_json": None,
            "receipt_context_json": json.dumps(context),
        }
    )
    first = proof_queue_evidence._queue_proof_receipt(row)
    second = proof_queue_evidence._queue_proof_receipt(row)
    assert first["toolchains"] == context["toolchains"]
    assert second["environment"]["python"] == "3.12"


def test_formal_is_required_now_that_cross_workflow_receipts_are_aggregated() -> None:
    formal = next(family for family in PLAN.families if family.name == "formal")
    assert formal.data["required"] is True
    for path in (
        "runtime/molt-codegen-abi/src/boxed_word.rs",
        "runtime/molt-codegen-abi/src/word.rs",
        "runtime/molt-codegen-abi/src/lib.rs",
        "runtime/molt-codegen-abi/examples/boxed_word_terms.rs",
        "formal/lean/MoltTIR/Runtime/BoxedWordContract.lean",
        "formal/lean/checks/BoxedWords.lean",
    ):
        assert formal in PLAN.select([path]).selected, path
    assert {command.id for command in PLAN.commands if command.family == "formal"} == {
        "formal.lean.build",
        "formal.lean.sorry-baseline",
        "formal.lean.boxed-words",
        "formal.quint.models",
        "formal.correspondence",
    }


def test_terminal_command_execution_closes_transitive_dependencies() -> None:
    commands = proof_plan._topological_commands(
        PLAN,
        command_id="formal.lean.boxed-words",
    )
    assert [command.id for command in commands] == [
        "formal.lean.build",
        "formal.lean.sorry-baseline",
        "formal.lean.boxed-words",
    ]
    from tools.proof_queue_pkg import command_admission

    envelope = command_admission.envelope_for_command(commands[-1].argv)
    assert command_admission.cargo_invocation_for_envelope(envelope) is None
    with pytest.raises(ValueError, match="declared driver"):
        command_admission.cargo_invocation_for_envelope(
            {**envelope, "argv": ["lean", "--run", "checks/Other.lean"]}
        )


def test_nightly_workflow_is_a_typed_scheduled_family_consumer() -> None:
    scheduled = {
        family.name: family
        for family in PLAN.scheduled_families
        if family.data.get("workflow") == ".github/workflows/nightly.yml"
    }
    assert set(scheduled) == {
        "nightly_conformance",
        "nightly_determinism",
        "nightly_differential",
        "nightly_regrtest",
        "nightly_shard_profile_feedback",
        "nightly_shard_prepare",
        "nightly_verification_t3",
    }
    workflow = (proof_plan.ROOT / ".github/workflows/nightly.yml").read_text(
        encoding="utf-8"
    )
    for name in scheduled:
        assert f"--run-family {name} --receipt" in workflow
    for program, count in (("conformance", 8), ("differential", 16), ("regrtest", 4)):
        assert f"max-parallel: {count}" in workflow
        assert f"outputs.{program}_matrix" in workflow
        assert f"--program {program}" in workflow
    assert workflow.count("tools/nightly_runtime_bundle.py verify-extract") == 3
    for forbidden in (
        "tests/harness/run_molt_conformance.py",
        "tests/molt_diff.py",
        "tools/cpython_regrtest.py",
        "tools/check_deterministic_runtime.py",
        "tools/verify_ir_suite.py",
    ):
        assert forbidden not in workflow


def test_replay_quantifies_avoided_launches(monkeypatch) -> None:
    monkeypatch.setattr(
        proof_plan,
        "_run_git",
        lambda _args: "a\nb\n",
    )
    monkeypatch.setattr(
        proof_plan,
        "_diff_paths",
        lambda base, head: (
            ["src/molt/frontend/diagnostics.py"]
            if head == "a"
            else ["runtime/molt-runtime/src/lib.rs"]
        ),
    )
    replay = proof_plan.replay_recent_commits(PLAN, 2)
    assert replay["families"]["python_static"]["selected"] == 1
    assert replay["families"]["rust"]["selected"] == 1
    assert replay["families"]["rust_security"]["selected"] == 0
    assert replay["families"]["rust_security"]["avoidable_percent"] == 100.0


@pytest.mark.parametrize(
    ("path", "families"),
    [
        (
            "tests/proof_queue_owned_roots.py",
            {"python_unit", "platform_portability", "native_integration"},
        ),
        (
            "tools/proof_queue_pkg/custody_cas.py",
            {"python_unit", "platform_portability", "native_integration"},
        ),
        (
            "tests/tools/test_proof_queue_output_layout.py",
            {"python_unit", "platform_portability"},
        ),
    ],
)
def test_cas_executable_placement_dependencies_select_all_owning_families(
    path, families
):
    selected = {family.name for family in PLAN.select([path]).selected}
    assert families <= selected


def test_cas_placement_models_remain_mandatory_on_unit_and_all_portability_cells():
    commands = {command.id: command for command in PLAN.commands}
    for cid in (
        "python.unit.harness",
        "portability.queue.linux",
        "portability.queue.macos",
        "portability.queue.windows",
    ):
        command = commands[cid]
        assert "tests/tools/test_proof_queue_output_layout.py" in command.argv
        assert command.data["timeout_seconds"] == (
            900 if cid == "python.unit.harness" else 1800
        )


# The guard's record of a Cargo command killed before any compiler
# observation, with an incomplete interruption inventory (HF-655).
_UNOBSERVED_QUARANTINE = {
    "ownership_status": "unobserved",
    "errors": [],
    "moved_paths": [],
    "ownership_observations": [],
    "recovery_observations": [],
    "interruption_inventory_complete": False,
    "interruption_inventory_error": "interruption snapshot unavailable",
}


@pytest.mark.parametrize(
    "metrics, returncode, expected",
    [
        ({}, 7, "partition"),
        (
            {
                "timed_out": True,
                "termination_reports": [{"remaining_pids": [], "remaining_pgids": []}],
            },
            124,
            "partition",
        ),
        (
            {
                "timed_out": True,
                "windows_job_cleanup": {"completed": True, "remaining_processes": []},
            },
            124,
            "partition",
        ),
        (
            {
                "timed_out": True,
                "termination_reports": [{"remaining_pids": [], "remaining_pgids": []}],
            },
            0,
            "global",
        ),
        ({}, 124, "global"),
        ({"timed_out": True}, 124, "global"),
        ({"timed_out": True, "termination_reports": [{}]}, 124, "global"),
        (
            {
                "timed_out": True,
                "termination_reports": [
                    {"remaining_pids": [123], "remaining_pgids": []}
                ],
            },
            124,
            "global",
        ),
        ({"memory_violation": {"rss_kb": 123}}, 124, "global"),
        ({"guard_signal": 15}, 143, "global"),
        ({"infrastructure_failure": {"phase": "process_custody"}}, 2, "global"),
        (
            {
                "cargo_incremental_quarantine": {
                    "ownership_status": "deferred",
                    "errors": [],
                }
            },
            124,
            "global",
        ),
        (
            {"cargo_incremental_quarantine": {"ownership_status": "quarantined"}},
            7,
            "global",
        ),
        (
            {
                "cargo_incremental_quarantine": {
                    "ownership_status": "partial",
                    "errors": ["owned compiler still live"],
                }
            },
            124,
            "global",
        ),
        (
            {
                "timed_out": True,
                "termination_reports": [{"remaining_pids": [], "remaining_pgids": []}],
                "cargo_incremental_quarantine": {
                    "ownership_status": "quarantined",
                    "errors": [],
                    "interruption_inventory_complete": True,
                },
            },
            124,
            "partition",
        ),
        (
            {
                "timed_out": True,
                "termination_reports": [{"remaining_pids": [], "remaining_pgids": []}],
                "cargo_incremental_quarantine": {
                    "ownership_status": "quarantined",
                    "errors": [],
                    "interruption_inventory_complete": False,
                },
            },
            124,
            "global",
        ),
        # HF-655: a kill before any compiler observation is terminal without
        # an inventory; the deadline stays the command's own failure.
        (
            {
                "timed_out": True,
                "termination_reports": [{"remaining_pids": [], "remaining_pgids": []}],
                "cargo_incremental_quarantine": _UNOBSERVED_QUARANTINE,
            },
            124,
            "partition",
        ),
        # An observed compiler or a move is never "unobserved".
        *(
            (
                {
                    "timed_out": True,
                    "termination_reports": [
                        {"remaining_pids": [], "remaining_pgids": []}
                    ],
                    "cargo_incremental_quarantine": {
                        **_UNOBSERVED_QUARANTINE,
                        field: [{"rustc_pid": 1}],
                    },
                },
                124,
                "global",
            )
            for field in ("ownership_observations", "moved_paths")
        ),
    ],
)
def test_executor_failure_scope_uses_guard_and_quarantine_authority(
    metrics, returncode, expected
) -> None:
    scope, reason = proof_plan._guarded_failure_scope(
        {"descendants_closed": True, **metrics},
        metrics_valid=True,
        returncode=returncode,
        cancel_requested=False,
    )
    assert scope == expected
    assert reason


def _job_cleanup_with_survivor(image: Path) -> dict[str, object]:
    return {
        "descendants_closed": True,
        "windows_job_cleanup": {
            "completed": True,
            "remaining_processes": [{"pid": 720, "image": str(image)}],
        },
    }


def test_job_closure_admits_only_declared_helpers_beside_their_linker(
    tmp_path: Path,
) -> None:
    admitted = proof_plan._admitted_linker_helpers(PLAN.toolchain_policies)
    assert admitted["vctip.exe"] == frozenset({"link.exe"})
    msvc = tmp_path / "MSVC" / "bin"
    msvc.mkdir(parents=True)
    (msvc / "link.exe").write_bytes(b"")
    (msvc / "vctip.exe").write_bytes(b"")
    lone = tmp_path / "elsewhere"
    lone.mkdir()
    (lone / "vctip.exe").write_bytes(b"")
    uncertain = ("global", "guard job closure is uncertain")

    def scope(image: Path, helpers=admitted) -> tuple[str, str | None]:
        return proof_plan._guarded_failure_scope(
            _job_cleanup_with_survivor(image),
            metrics_valid=True,
            returncode=0,
            cancel_requested=False,
            admitted_linker_helpers=helpers,
        )

    # MSVC's linker leaves its telemetry helper running after it exits; the
    # plan declares it, so terminating it through the Job is ordinary closure.
    assert scope(msvc / "vctip.exe") != uncertain
    assert scope(msvc / "VCTIP.EXE") != uncertain
    # A helper name without its declared linker beside it, an undeclared
    # survivor, or no plan policy at all remains uncertain closure.
    assert scope(lone / "vctip.exe") == uncertain
    assert scope(msvc / "link.exe") == uncertain
    assert scope(msvc / "vctip.exe", helpers={}) == uncertain


def test_executor_missing_guard_outcome_is_a_global_stop() -> None:
    assert (
        proof_plan._guarded_failure_scope(
            {}, metrics_valid=False, returncode=7, cancel_requested=False
        )[0]
        == "global"
    )


@pytest.mark.parametrize(
    ("closure", "evidence"),
    [
        ({}, None),
        (
            {"infrastructure_failure": {"phase": "temporary_artifact_custody"}},
            "guard infrastructure or ownership failure",
        ),
        ({"descendants_closed": False}, "guard descendant closure is uncertain"),
        (
            {
                "cargo_incremental_quarantine": {
                    "ownership_status": "deferred",
                    "errors": ["recovery deferred"],
                    "interruption_inventory_complete": False,
                    "interruption_inventory_error": "inventory unavailable",
                }
            },
            "Cargo quarantine ownership or recovery is unresolved",
        ),
        ({"cargo_incremental_quarantine": _UNOBSERVED_QUARANTINE}, None),
    ],
)
@pytest.mark.parametrize(
    ("cancel_requested", "guard_cancelled", "returncode", "expected"),
    [
        # The executor's request, confirmed by the guard's terminal outcome.
        (True, True, 137, ("none", "executor cancellation")),
        # A guard cancellation nobody requested, or one without the guard's
        # code, or a request the guard never confirmed, is inconsistent.
        (False, True, 137, ("global", None)),
        (True, True, 0, ("global", None)),
        (True, False, 137, ("global", None)),
    ],
)
def test_guard_closure_verdict_never_turns_a_cancellation_global(
    closure, evidence, cancel_requested, guard_cancelled, returncode, expected
) -> None:
    metrics = {"descendants_closed": True, "cancelled": guard_cancelled, **closure}
    scope, reason = proof_plan._guarded_failure_scope(
        metrics,
        metrics_valid=True,
        returncode=returncode,
        cancel_requested=cancel_requested,
    )
    assert scope == expected[0]
    if expected[1] is not None:
        assert reason == expected[1]
    else:
        assert reason == "executor cancellation lacks matching terminal outcome"
    # The closure verdict is the same evidence whether or not it is the scope.
    assert proof_plan._guard_closure_failure(metrics) == evidence
    # Without any cancellation, the same closure verdict is a global stop.
    uncancelled = proof_plan._guarded_failure_scope(
        {**metrics, "cancelled": False},
        metrics_valid=True,
        returncode=1,
        cancel_requested=False,
    )
    assert uncancelled == (
        ("global", evidence) if evidence else ("partition", "command failed")
    )


def test_proof_source_commit_rejects_mismatched_ci_declaration(monkeypatch) -> None:
    monkeypatch.setenv("GITHUB_SHA", "b" * 40)
    monkeypatch.setattr(proof_plan, "_run_git", lambda _args: "a" * 40)
    with pytest.raises(ValueError, match="actual checkout HEAD"):
        proof_plan._source_commit()


def test_proof_source_identity_binds_commit_and_immutable_tree(monkeypatch) -> None:
    monkeypatch.setenv("GITHUB_SHA", "a" * 40)

    def git(args):
        return "c" * 40 if args[-1] == ("a" * 40) + "^{tree}" else "a" * 40

    monkeypatch.setattr(proof_plan, "_run_git", git)
    assert proof_plan._source_identity() == {"commit": "a" * 40, "tree": "c" * 40}


@pytest.mark.parametrize("field", ["commit", "tree"])
def test_executor_stops_on_candidate_change_even_when_checkout_is_clean(
    tmp_path, monkeypatch, field
) -> None:
    original = {"commit": "a" * 40, "tree": "b" * 40}
    current = dict(original)
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(proof_plan, "_source_identity", lambda: dict(current))
    monkeypatch.setattr(
        proof_plan,
        "toolchain_fingerprints",
        _admit_synthetic_python,
    )
    commands = (
        _synthetic_executor_command("change"),
        _synthetic_executor_command("after", dependencies=["change"]),
    )
    plan = _synthetic_executor_plan(commands, limits={"resource-a": 1})

    def run(
        _plan: object,
        command: proof_plan.ProofCommand,
        _cancel: threading.Event,
        *,
        environment: Mapping[str, str],
        memory_limit: int | None,
        allocation: object = None,
    ) -> dict[str, object]:
        current[field] = "c" * 40
        return _successful_synthetic_record(command)

    monkeypatch.setattr(proof_plan, "_run_command", run)
    output = tmp_path / "receipt.json"
    assert proof_plan.execute_commands(plan, commands, output) == 2
    receipt = json.loads(output.read_text(encoding="utf-8"))
    assert receipt["source_commit"] == original["commit"]
    assert receipt["source_tree"] == original["tree"]
    assert receipt["execution"]["global_stop_triggered"] is True
    assert (
        receipt["commands"][0]["failure_reason"]
        == "candidate HEAD or tree identity changed"
    )
    assert receipt["commands"][1]["status"] == "skipped"


def test_executor_control_plane_interrupt_cancels_siblings_before_join(
    tmp_path, monkeypatch
) -> None:
    commands = (
        _synthetic_executor_command("interrupt"),
        _synthetic_executor_command("live", resource_class="resource-b"),
    )
    plan = _synthetic_executor_plan(commands, limits={"resource-a": 1, "resource-b": 1})
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(
        proof_plan,
        "toolchain_fingerprints",
        _admit_synthetic_python,
    )
    live_started = threading.Event()
    closed = threading.Event()

    def run(
        _plan: object,
        command: proof_plan.ProofCommand,
        cancel: threading.Event,
        *,
        environment: Mapping[str, str],
        memory_limit: int | None,
        allocation: object = None,
    ) -> dict[str, object]:
        if command.id == "interrupt":
            assert live_started.wait(1)
            raise KeyboardInterrupt
        live_started.set()
        assert cancel.wait(1)
        closed.set()
        return {
            **_successful_synthetic_record(command),
            "status": "cancelled",
            "returncode": 130,
            "failure_scope": "global",
        }

    monkeypatch.setattr(proof_plan, "_run_command", run)
    with pytest.raises(KeyboardInterrupt):
        proof_plan.execute_commands(plan, commands, tmp_path / "receipt.json")
    assert closed.is_set()
    receipt = json.loads((tmp_path / "receipt.json").read_text(encoding="utf-8"))
    assert receipt["status"] == "failure"
    assert [record["status"] for record in receipt["commands"]] == [
        "failure",
        "cancelled",
    ]
    assert receipt["execution"]["completed_commands"] == 2
    assert receipt["execution"]["cancelled_commands"] == 1


def test_executor_real_cargo_test_timeout_retains_completed_incremental_cache(
    tmp_path: Path,
) -> None:
    project = tmp_path / "cargo-timeout"
    project.mkdir()
    (project / "Cargo.toml").write_text(
        '[package]\nname = "molt-guard-timeout-proof"\nversion = "0.0.0"\n'
        'edition = "2024"\n[workspace]\n[[test]]\nname = "hang"\npath = "hang.rs"\n',
        encoding="utf-8",
    )
    (project / "hang.rs").write_text(
        "#[test]\nfn hanging_test() {\n"
        'std::fs::write(std::env::var("TEST_STARTED_FILE").unwrap(), b"started").unwrap();\n'
        'match std::env::var("TEST_MODE").unwrap().as_str() {\n'
        '"ready" => (),\n'
        '"hang" => loop { std::thread::sleep(std::time::Duration::from_secs(1)); },\n'
        '_ => panic!("unknown fixture mode"),\n}\n}\n',
        encoding="utf-8",
    )
    started = project / "test-started"
    target = project / "target"
    cargo_env = {
        **dict.fromkeys(CARGO_WRAPPER_ENV_NAMES, ""),
        "CARGO_TARGET_DIR": str(target),
        "CARGO_INCREMENTAL": "1",
        # This registry-free crate still measures real free space, with its
        # own headroom rather than the full-runtime build's disk budget.
        "MOLT_DISK_GUARD_HIGH_WATER_GB": "1",
    }
    manifest = ["--manifest-path", str(project / "Cargo.toml"), "--test", "hang"]
    # Compile and execute outside the timed partition. --no-run leaves first
    # executable launch unproved (including host loader/security work), so it
    # cannot establish readiness for the short timeout/cleanup oracle.
    build = run_guarded_test_process(
        ["cargo", "test", "--offline", *manifest],
        env={
            **os.environ,
            **cargo_env,
            "TEST_STARTED_FILE": str(started),
            "TEST_MODE": "ready",
        },
        timeout=600,
    )
    assert build.returncode == 0, build.stderr
    assert started.read_bytes() == b"started", build
    started.unlink()
    incremental = target / "debug" / "incremental"
    compiled = sorted(path.name for path in incremental.iterdir())
    assert compiled
    command = proof_plan.ProofCommand(
        "synthetic.cargo-timeout",
        {
            **_synthetic_executor_command("synthetic.cargo-timeout").data,
            "timeout_seconds": 12,
            "toolchains": ["cargo", "python"],
            "argv": ["cargo", "test", "--offline", *manifest],
            "env": {
                **cargo_env,
                "TEST_STARTED_FILE": str(started),
                "TEST_MODE": "hang",
            },
        },
    )
    plan = _synthetic_executor_plan((command,), limits={"resource-a": 1})
    record = proof_plan._run_command(
        plan, command, environment=dict(os.environ), memory_limit=None
    )
    assert started.read_bytes() == b"started", record
    assert record["status"] == "timeout"
    assert record["returncode"] == 124
    # No compiler ran in the timed partition. Windows Job lifetime accounting
    # fences unseen births and records recovery as unnecessary; a POSIX
    # snapshot cannot, but with no observed compiler there is nothing to
    # recover (`unobserved`, HF-655). Either way the deadline is the command's.
    assert record["failure_scope"] == "partition", record
    # The kill leaves the completed incremental cache exactly as it was.
    assert sorted(path.name for path in incremental.iterdir()) == compiled


@pytest.mark.parametrize(
    ("environ", "expected"),
    [
        ({"GITHUB_EVENT_NAME": "pull_request"}, "pr"),
        ({"GITHUB_EVENT_NAME": "push"}, "main"),
        ({"GITHUB_EVENT_NAME": "merge_group"}, "main"),
        ({"GITHUB_EVENT_NAME": "schedule"}, "scheduled"),
        ({"GITHUB_EVENT_NAME": "pull_request", "MOLT_PROOF_TIER": "main"}, "main"),
        ({}, None),
    ],
)
def test_active_tier_follows_the_ci_event(environ, expected) -> None:
    assert proof_plan.active_tier(environ) == expected


def test_classifier_text_output_names_every_family_and_matrix(capsys) -> None:
    # CI's classifier runs the text mode; it must print exactly the family and
    # matrix outputs the family jobs consume, with the computed values.
    assert proof_plan.main(["--path", "tools/proof_queue.py", "--tier", "pr"]) == 0
    printed = dict(line.split("=", 1) for line in capsys.readouterr().out.splitlines())
    expected = proof_plan.family_outputs(
        PLAN, PLAN.select(["tools/proof_queue.py"]), tier="pr"
    )
    names = {family.name for family in PLAN.families} | {
        proof_plan.family_matrix_output(family.name)
        for family in PLAN.families
        if family.data["executor"] == "github-matrix"
    }
    assert set(printed) == names
    assert printed == {name: expected[name] for name in names}


def test_empty_verified_selection_fails_with_its_cause(tmp_path, capsys) -> None:
    status = proof_plan.main(["--verify-selected", "", "--receipt-dir", str(tmp_path)])
    assert status == 2
    assert "classifier produced no selection" in capsys.readouterr().err


def _selection_artifact_fixture():
    family = next(item for item in PLAN.families if item.name == "python_static")
    family = replace(
        family, data={**family.data, "inputs": ["owned.py"], "dependencies": []}
    )
    commands = tuple(
        replace(command, data={**command.data, "dependencies": []})
        for command in PLAN.commands
        if command.family == family.name
    )
    plan = replace(PLAN, families=(family,), commands=commands, authority_inputs=())
    context = {"run_id": 42, "run_attempt": 2, "event_name": "pull_request"}
    # Independent wire oracle: no serializer/classifier output populates it.
    payload = {
        "schema": "molt.proof-selection.v1",
        "source_commit": "a" * 40,
        "source_tree": "b" * 40,
        "source_tree_state": "clean",
        "authority_sha256": "c" * 64,
        "tier": "pr",
        "github_context": context,
        "selection": {
            "mode": "changed-paths",
            "changed_paths": ["owned.py"],
            "reason": None,
            "reasons": {"python_static": ["owned.py"]},
        },
        "selected": ["python_static"],
    }
    return plan, payload


def _selection_options(payload):
    return {
        "tier": "pr",
        "source_identity": {"commit": "a" * 40, "tree": "b" * 40},
        "authority_sha256": "c" * 64,
        "github_context": {
            "run_id": 42,
            "run_attempt": 2,
            "event_name": "pull_request",
        },
        "event_tiers": proof_plan._EVENT_TIERS,
        "full_selection_events": proof_plan.FULL_SELECTION_EVENTS,
        "family_outputs": proof_plan.family_outputs,
    }


def _selection_api(plan):
    return SimpleNamespace(
        **{
            **vars(proof_plan),
            "ProofPlan": SimpleNamespace(load=lambda _path: plan),
            "_source_identity": lambda: {"commit": "a" * 40, "tree": "b" * 40},
            "_source_tree_changes": lambda: (),
            "_authority_sha256": lambda _plan: "c" * 64,
        }
    )


def test_selection_artifact_matches_independent_wire_and_declared_paths():
    plan, payload = _selection_artifact_fixture()
    options = _selection_options(payload)
    assert (
        proof_receipts.selection_record(
            plan, plan.select(["owned.py"]), mode="changed-paths", **options
        )
        == payload
    )
    assert proof_receipts.validate_selection(payload, plan, **options) == (
        "python_static",
    )


@pytest.mark.parametrize(
    "fault",
    [
        "omitted",
        "unknown",
        "duplicate",
        "tier",
        "missing-tier",
        "run",
        "attempt",
        "boolean-attempt",
        "event",
        "commit",
        "tree",
        "dirty",
        "authority",
        "schema",
        "paths",
        "reasons",
        "mode",
        "extra-key",
    ],
)
def test_selection_artifact_refuses_tampering_before_receipts(fault):
    plan, payload = _selection_artifact_fixture()
    options = _selection_options(payload)
    if fault == "omitted":
        payload["selected"] = []
    elif fault == "unknown":
        payload["selected"] = ["unknown"]
    elif fault == "duplicate":
        payload["selected"] *= 2
    elif fault == "tier":
        payload["tier"] = "main"
    elif fault == "missing-tier":
        del payload["tier"]
    elif fault in {"run", "attempt", "boolean-attempt", "event"}:
        key, value = {
            "run": ("run_id", 43),
            "attempt": ("run_attempt", 1),
            "boolean-attempt": ("run_attempt", True),
            "event": ("event_name", "push"),
        }[fault]
        payload["github_context"][key] = value
    elif fault in {"commit", "tree", "dirty", "authority", "schema"}:
        key = {
            "commit": "source_commit",
            "tree": "source_tree",
            "dirty": "source_tree_state",
            "authority": "authority_sha256",
            "schema": "schema",
        }[fault]
        payload[key] = "wrong"
    elif fault == "paths":
        payload["selection"]["changed_paths"] = []
    elif fault == "reasons":
        payload["selection"]["reasons"] = {}
    elif fault == "mode":
        payload["selection"]["mode"] = []
    else:
        payload["unexpected"] = True
    with pytest.raises(ValueError):
        proof_receipts.validate_selection(payload, plan, **options)


@pytest.mark.parametrize("mode", ["full", "fail-closed"])
def test_selection_artifact_reconstructs_full_modes(mode):
    plan, payload = _selection_artifact_fixture()
    options = _selection_options(payload)
    options["github_context"] = {
        "run_id": 42,
        "run_attempt": 2,
        "event_name": "merge_group",
    }
    options["tier"] = "main"
    reason = (
        "merge_group: full proof plan"
        if mode == "full"
        else "fail-closed event selection: missing base"
    )
    selection = plan.all_selected(reason=reason, fail_closed=mode == "fail-closed")
    record = proof_receipts.selection_record(plan, selection, mode=mode, **options)
    assert record["selection"] == {
        "mode": mode,
        "changed_paths": [],
        "reason": reason,
        "reasons": {"python_static": [reason]},
    }
    assert proof_receipts.validate_selection(record, plan, **options) == (
        "python_static",
    )
    record["selected"] = []
    with pytest.raises(ValueError, match="incomplete"):
        proof_receipts.validate_selection(record, plan, **options)


def test_selection_artifact_cannot_make_full_event_empty():
    plan, payload = _selection_artifact_fixture()
    options = _selection_options(payload)
    options.update(
        tier="main",
        github_context={"run_id": 42, "run_attempt": 2, "event_name": "merge_group"},
    )
    with pytest.raises(ValueError, match="full-plan event"):
        proof_receipts.selection_record(
            plan, plan.select([]), mode="changed-paths", **options
        )


def test_selection_file_requires_executable_coverage_and_allows_canonical_empty(
    tmp_path,
):
    plan, payload = _selection_artifact_fixture()
    api = _selection_api(plan)
    receipts = tmp_path / "receipts"
    receipts.mkdir()
    path = tmp_path / "selection.json"
    proof_receipts.write_selection(path, payload, receipt_root=receipts)
    errors = proof_plan_cli.verify_selection_file(
        api, plan, path, receipts, tier="pr", github_context=payload["github_context"]
    )
    expected = proof_plan._topological_commands(plan, family="python_static", tier="pr")
    assert errors == [
        f"{command.id}: required executable receipt is missing" for command in expected
    ]
    assert errors
    for command in expected:
        receipt = _receipt_for(command, receipts)
        receipt.update(
            source_commit="a" * 40, source_tree="b" * 40, authority_sha256="c" * 64
        )
        (receipts / f"{command.id}.json").write_text(
            json.dumps(receipt), encoding="utf-8"
        )
    assert (
        proof_plan_cli.verify_selection_file(
            api,
            plan,
            path,
            receipts,
            tier="pr",
            github_context=payload["github_context"],
        )
        == []
    )
    # No receipt discovery can invent the expected selected set.
    payload["selection"] = {
        "mode": "changed-paths",
        "changed_paths": [],
        "reason": None,
        "reasons": {},
    }
    payload["selected"] = []
    empty = tmp_path / "empty.json"
    empty_receipts = tmp_path / "empty-receipts"
    empty_receipts.mkdir()
    proof_receipts.write_selection(empty, payload, receipt_root=empty_receipts)
    assert (
        proof_plan_cli.verify_selection_file(
            api,
            plan,
            empty,
            empty_receipts,
            tier="pr",
            github_context=payload["github_context"],
        )
        == []
    )


@pytest.mark.parametrize("fault", ["dirty", "commit-drift", "authority-drift"])
def test_selection_file_rejects_source_drift(tmp_path, fault):
    plan, payload = _selection_artifact_fixture()
    api = _selection_api(plan)
    # Empty canonical selection isolates source fencing from missing receipts.
    payload["selection"] = {
        "mode": "changed-paths",
        "changed_paths": [],
        "reason": None,
        "reasons": {},
    }
    payload["selected"] = []
    path, receipts = tmp_path / "selection.json", tmp_path / "receipts"
    receipts.mkdir()
    proof_receipts.write_selection(path, payload, receipt_root=receipts)
    if fault == "dirty":
        api._source_tree_changes = lambda: (" M owned.py",)
    elif fault == "commit-drift":
        identities = iter(
            [
                {"commit": "a" * 40, "tree": "b" * 40},
                {"commit": "d" * 40, "tree": "b" * 40},
            ]
        )
        api._source_identity = lambda: next(identities)
    else:
        identities = iter(["c" * 64, "d" * 64])
        api._authority_sha256 = lambda _plan: next(identities)
    with pytest.raises(ValueError, match="source|authority"):
        proof_plan_cli.verify_selection_file(
            api,
            plan,
            path,
            receipts,
            tier="pr",
            github_context=payload["github_context"],
        )


def test_selection_file_custody_refuses_missing_nested_duplicate_and_replacement(
    tmp_path,
):
    _, payload = _selection_artifact_fixture()
    receipts = tmp_path / "receipts"
    receipts.mkdir()
    with pytest.raises(ValueError, match="outside"):
        proof_receipts.write_selection(
            receipts / "selection.json", payload, receipt_root=receipts
        )
    path = tmp_path / "selection.json"
    from molt.toolchain_identity import StableRegularFileError

    with pytest.raises(StableRegularFileError, match="unavailable"):
        proof_receipts.read_selection(path, receipt_root=receipts)
    ambiguous = tmp_path / "multiple-selections"
    ambiguous.mkdir()
    with pytest.raises(StableRegularFileError):
        proof_receipts.read_selection(ambiguous, receipt_root=receipts)
    path.write_text('{"schema":1,"schema":2}', encoding="utf-8")
    with pytest.raises(ValueError, match="duplicate"):
        proof_receipts.read_selection(path, receipt_root=receipts)
    with pytest.raises(FileExistsError):
        proof_receipts.write_selection(path, payload, receipt_root=receipts)


def test_selection_cli_produces_artifact_and_verifies_same_context(
    tmp_path, monkeypatch, capsys
):
    plan, payload = _selection_artifact_fixture()
    api = _selection_api(plan)
    install_module_view(
        monkeypatch,
        "os",
        os,
        proof_plan_cli,
        environ={"GITHUB_RUN_ID": "42", "GITHUB_RUN_ATTEMPT": "2"},
    )
    path, receipts = tmp_path / "selection.json", tmp_path / "receipts"
    receipts.mkdir()
    argv = [
        "--selection-output",
        str(path),
        "--receipt-dir",
        str(receipts),
        "--path",
        "owned.py",
        "--event-name",
        "pull_request",
        "--tier",
        "pr",
    ]
    assert proof_plan_cli.main(api, argv) == 0
    assert json.loads(path.read_text(encoding="utf-8")) == payload
    verify = [
        "--verify-selection",
        str(path),
        "--receipt-dir",
        str(receipts),
        "--event-name",
        "pull_request",
        "--tier",
        "pr",
    ]
    assert proof_plan_cli.main(api, verify) == 1
    assert "required executable receipt is missing" in capsys.readouterr().err


@pytest.mark.parametrize("value", ["", "0", "-1", "1.0", " 2", "２"])
def test_selection_cli_requires_positive_decimal_run_context(value):
    with pytest.raises(ValueError, match="GITHUB_RUN_ATTEMPT"):
        proof_plan_cli._github_selection_context(
            {"GITHUB_RUN_ID": "42", "GITHUB_RUN_ATTEMPT": value}, "pull_request"
        )


def test_selection_file_context_refusal_precedes_receipt_discovery(
    tmp_path, monkeypatch
):
    plan, payload = _selection_artifact_fixture()
    path, receipts = tmp_path / "selection.json", tmp_path / "receipts"
    proof_receipts.write_selection(path, payload, receipt_root=receipts)

    def forbidden(*_args, **_kwargs):
        pytest.fail("mismatched selection reached executable receipt discovery")

    monkeypatch.setattr(proof_receipts, "verify_receipts", forbidden)
    with pytest.raises(ValueError, match="github_context"):
        proof_plan_cli.verify_selection_file(
            _selection_api(plan),
            plan,
            path,
            receipts,
            tier="pr",
            github_context={
                "run_id": 42,
                "run_attempt": 3,
                "event_name": "pull_request",
            },
        )


@pytest.mark.parametrize("fault", ["tier", "namespace", "dirty"])
def test_selection_cli_refuses_invalid_publication_before_artifact(
    tmp_path, monkeypatch, fault
):
    plan, _ = _selection_artifact_fixture()
    api = _selection_api(plan)
    api.active_tier = lambda: proof_plan.active_tier({})
    install_module_view(
        monkeypatch,
        "os",
        os,
        proof_plan_cli,
        environ={"GITHUB_RUN_ID": "42", "GITHUB_RUN_ATTEMPT": "2"},
    )
    receipts = tmp_path / "receipts"
    path = (
        receipts / "selection.json"
        if fault == "namespace"
        else tmp_path / "selection.json"
    )
    if fault == "dirty":
        api._source_tree_changes = lambda: (" M owned.py",)
    argv = [
        "--selection-output",
        str(path),
        "--receipt-dir",
        str(receipts),
        "--path",
        "owned.py",
        "--event-name",
        "pull_request",
    ]
    if fault != "tier":
        argv.extend(["--tier", "pr"])
    assert proof_plan_cli.main(api, argv) == 2
    assert not path.exists()


def test_active_tier_rejects_unknown_explicit_tiers() -> None:
    with pytest.raises(ValueError, match="MOLT_PROOF_TIER='weekly'"):
        proof_plan.active_tier({"MOLT_PROOF_TIER": "weekly"})


def test_every_event_maps_into_the_tier_vocabulary() -> None:
    assert set(proof_plan._EVENT_TIERS.values()) <= set(proof_plan.PROOF_TIERS)


def test_plan_rejects_tiers_outside_the_vocabulary() -> None:
    families = tuple(
        replace(family, data={**family.data, "tiers": ["pr", "main", "weekly"]})
        if family.name == "python_security"
        else family
        for family in PLAN.families
    )
    errors = replace(PLAN, families=families).validate()
    assert (
        "python_security: tiers ['pr', 'main', 'weekly'] must come from "
        "['pre-push', 'pr', 'main', 'scheduled']"
    ) in errors


def test_exact_pins_and_their_identity_patterns_move_together() -> None:
    policies = tuple(
        replace(policy, data={**policy.data, "setup_value": "99.0.0"})
        if policy.name == "node"
        else policy
        for policy in PLAN.toolchain_policies
    )
    errors = replace(PLAN, toolchain_policies=policies).validate()
    assert any(
        error.startswith("node: version_pattern") and "'99.0.0'" in error
        for error in errors
    ), errors


def test_plan_rejects_a_family_tier_that_gates_no_command() -> None:
    families = tuple(
        replace(family, data={**family.data, "tiers": ["pre-push", "pr", "main"]})
        if family.name == "rust_security"
        else family
        for family in PLAN.families
    )
    errors = replace(PLAN, families=families).validate()
    assert "rust_security: tier 'pre-push' gates no command" in errors


def test_scheduled_families_run_their_scheduled_tier_on_any_event() -> None:
    # A manual dispatch maps to `main`; a scheduled family must still prove
    # exactly what its schedule proves instead of running nothing.
    for family in PLAN.scheduled_families:
        dispatched = proof_plan._topological_commands(
            PLAN, family=family.name, tier="main"
        )
        scheduled = proof_plan._topological_commands(
            PLAN, family=family.name, tier="scheduled"
        )
        assert dispatched == scheduled and dispatched, family.name


def test_family_run_with_no_tier_commands_fails_loud() -> None:
    with pytest.raises(ValueError, match="has no commands in tier 'pre-push'"):
        proof_plan._topological_commands(PLAN, family="rust_security", tier="pre-push")


def test_pin_freshness_runs_only_on_schedule() -> None:
    pr = {
        command.id
        for command in proof_plan._topological_commands(
            PLAN, family="python_security", tier="pr"
        )
    }
    scheduled = {
        command.id
        for command in proof_plan._topological_commands(
            PLAN, family="python_security", tier="scheduled"
        )
    }
    assert "security.pin-freshness" not in pr
    assert "security.pin-freshness" in scheduled


def test_pull_requests_skip_main_only_commands_but_keep_their_dependencies() -> None:
    main_only = [
        command
        for command in PLAN.commands
        if "pr" not in command.data["tiers"] and "main" in command.data["tiers"]
    ]
    assert main_only, "the plan keeps whole-suite commands off pull requests"
    selection = PLAN.select(["tools/proof_queue.py"])
    pr = proof_plan.family_outputs(PLAN, selection, tier="pr")
    main = proof_plan.family_outputs(PLAN, selection, tier="main")
    pr_ids = {
        command_id
        for entry in json.loads(pr["platform_portability_matrix"])["include"]
        for command_id in entry["command_ids"]
    }
    main_ids = {
        command_id
        for entry in json.loads(main["platform_portability_matrix"])["include"]
        for command_id in entry["command_ids"]
    }
    assert "portability.queue.linux" in main_ids - pr_ids
    # The complete main queue owns the fixture once; PRs exercise the real
    # compiler/toolchain custody boundary directly before any main landing.
    selector = (
        "tests/tools/test_proof_queue.py::"
        "test_real_minimal_cargo_link_has_one_selection_per_unit_and_compact_custody"
    )
    cells = {
        "linux": "linux-x86_64-py312-queue-portability",
        "macos": "macos-arm64-py312-queue-portability",
        "windows": "windows-x86_64-py312-queue-portability",
    }
    for host, cell in cells.items():
        command_id = f"portability.cargo-link.{host}"
        assert command_id in pr_ids - main_ids
        command = next(c for c in PLAN.commands if c.id == command_id)
        assert command.data["cell"] == cell
        assert selector in command.pytest_targets
        assert (
            "tests/tools/test_proof_queue.py::"
            "test_python_selection_location_join_preserves_coordinate_and_content"
        ) in command.pytest_targets
        assert command.data["timeout_seconds"] == (180 if host == "windows" else 120)
        assert {"python", "uv", "rustc", "cargo"} <= set(command.toolchains)
        main_command = next(
            c for c in PLAN.commands if c.id == f"portability.queue.{host}"
        )
        assert main_command.pytest_targets.count("tests/tools/test_proof_queue.py") == 1
    for family in {command.family for command in PLAN.commands}:
        ran = proof_plan._topological_commands(PLAN, family=family, tier="pr")
        ran_ids = {command.id for command in ran}
        for command in ran:
            # Tiers select roots; every dependency of a root still runs.
            assert set(command.dependencies) <= ran_ids


def test_family_without_tier_commands_starts_no_runner(tmp_path) -> None:
    selection = PLAN.select(["tools/proof_queue.py"])
    outputs = proof_plan.family_outputs(PLAN, selection, tier="no-such-tier")
    assert json.loads(outputs["selected"]) == []
    for family in PLAN.families:
        if family.data["executor"] == "github-matrix":
            output = proof_plan.family_matrix_output(family.name)
            assert json.loads(outputs[output]) == {"include": []}
    assert all(outputs[family.name] == "false" for family in PLAN.families)


@pytest.mark.parametrize("suffix", ["", ".macos"])
def test_python_rust_consumers_admit_tools_before_any_partition(
    tmp_path: Path, monkeypatch, suffix: str
) -> None:
    # The frontend frame and CLI cache-identity suites really invoke Cargo.
    # Removing either typed prerequisite must fail before the executor can
    # schedule a command, rather than be masked by a warm runner installation.
    commands = tuple(
        next(command for command in PLAN.commands if command.id == name + suffix)
        for name in ("python.unit.binding-authority", "python.unit.runtime-artifacts")
    )
    assert "tests/test_python_execution_frame.py" in commands[0].argv
    assert "tests/cli/test_cli_shared_stdlib_cache.py" in commands[1].argv
    for command in commands:
        assert {"rustc", "cargo"} <= set(PLAN.required_toolchains(command))
    observed = []

    def reject_incomplete_installation(_plan, names, **_admission):
        observed.append(names)
        assert {"python", "uv", "rustc", "cargo"} <= set(names)
        raise ValueError("independent fixture: partial Rust installation")

    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(
        proof_plan, "toolchain_fingerprints", reject_incomplete_installation
    )
    monkeypatch.setattr(
        proof_plan,
        "_run_command",
        lambda *_args, **_kwargs: pytest.fail(
            "payload scheduled before toolchain admission"
        ),
    )
    receipt_path = tmp_path / "unprovisioned.json"
    assert proof_plan.execute_commands(PLAN, commands, receipt_path) == 2
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert len(observed) == 1
    assert receipt["commands"] == []
    assert receipt["execution"]["scheduled_commands"] == 0
    assert receipt["status"] == "failure"


def test_setup_contract_inputs_and_native_portability_routes_are_complete() -> None:
    for path in (
        ".github/actions/setup-project/normalize-inputs.sh",
        ".github/actions/setup-project/provision-python.sh",
        ".github/actions/setup-project/provision-rust.py",
        "tools/check_rust_toolchain.py",
        "tests/tools/test_setup_project_inputs.py",
        "tests/tools/test_rust_toolchain_contract.py",
    ):
        assert path in PLAN.authority_inputs
        assert _classes(path)["platform_portability"] is True
        assert _classes(path)["python_unit"] is True
    commands = {command.id: command for command in PLAN.commands}
    for name in (
        "repository.docs-tests",
        "portability.queue.linux",
        "portability.queue.macos",
        "portability.queue.windows",
    ):
        for path in (
            "tests/tools/test_setup_project_inputs.py",
            "tests/tools/test_rust_toolchain_contract.py",
        ):
            assert commands[name].argv.count(path) == 1


@pytest.mark.parametrize(
    "defect",
    [
        None,
        "missing",
        "unclosed",
        "startup",
        "infrastructure",
        "refusal",
        "wrong-returncode",
        "noncanonical-code",
        "not-cancelled",
    ],
)
def test_executor_cancellation_requires_exact_terminal_closure(
    tmp_path, monkeypatch, defect
):
    from tools.command_execution import GuardedCommand

    command = _synthetic_executor_command("synthetic.cancel")
    plan = _synthetic_executor_plan((command,), limits={"resource-a": 1})
    event = threading.Event()
    startup = {
        "launch_id": "a" * 32,
        "guard_pid": 410,
        "command": list(command.argv),
        "child_process": {
            "pid": 411,
            "started_at": "fixture-birth",
            "command": list(command.argv),
        },
    }
    terminal = {
        **startup,
        "schema": "molt.guarded-command-metrics.v1",
        "returncode": 137,
        "child_returncode": -15,
        "duration_seconds": 0.2,
        "peak_tree_rss_bytes": 1024,
        "cancelled": True,
        "descendants_closed": True,
    }
    startup_path = tmp_path / "startup.json"
    summary_path = tmp_path / "summary.json"
    if defect == "unclosed":
        terminal["descendants_closed"] = False
    elif defect == "startup":
        startup["launch_id"] = "b" * 32
    elif defect == "infrastructure":
        terminal["infrastructure_failure"] = {"phase": "temporary_artifact_custody"}
    elif defect == "refusal":
        terminal["termination_reports"] = [
            {"remaining_pids": [411], "remaining_pgids": []}
        ]
    elif defect == "noncanonical-code":
        terminal["returncode"] = 130
    elif defect == "not-cancelled":
        terminal["cancelled"] = False
    elif defect == "wrong-returncode":
        terminal["returncode"] = 0
    startup_path.write_text(json.dumps(startup), encoding="utf-8")
    if defect != "missing":
        summary_path.write_text(json.dumps(terminal), encoding="utf-8")

    class Process:
        pid = 409  # Launcher identity deliberately differs from the guard.
        returncode = None

        def poll(self):
            return self.returncode

        def wait(self, timeout=None):
            self.returncode = 130 if defect == "noncanonical-code" else 137
            return self.returncode

        def terminate(self):
            pytest.fail("guard owner must remain alive until its own closure")

        kill = terminate

    owned = GuardedCommand(
        Process(),
        tmp_path / "cancel",
        summary_path,
        tmp_path / "custody.json",
        "a" * 32,
        startup_path,
        command.argv,
    )

    def start(*_args, **kwargs):
        assert kwargs["harness"] is True
        assert "summary_json" not in kwargs  # A unique owner directory survives retry.
        event.set()
        return owned

    monkeypatch.setattr(proof_plan, "_COMMANDS", SimpleNamespace(start_guarded=start))
    if defect in {"missing", "unclosed", "startup"}:
        with pytest.raises(RuntimeError) as caught:
            proof_plan._run_command(
                plan, command, event, environment=dict(os.environ), memory_limit=None
            )
        assert caught.value.guard_command is owned
        record = caught.value.proof_record
    else:
        record = proof_plan._run_command(
            plan, command, event, environment=dict(os.environ), memory_limit=None
        )
    assert record["guard_returncode"] == (130 if defect == "noncanonical-code" else 137)
    # A cancellation the guard confirms is never a global failure: its closure
    # verdict stays evidence on the cancelled record (HF-605). A missing,
    # unconfirmed or mismatched terminal outcome stays inconsistent.
    confirmed = {
        None: None,
        "infrastructure": "guard infrastructure or ownership failure",
        "refusal": "guard descendant closure is uncertain",
    }
    if defect in confirmed:
        assert record["status"] == "cancelled"
        assert record["returncode"] == 130
        assert record["failure_scope"] == "none"
        assert record["failure_reason"] == "executor cancellation"
        assert record["cancellation_cleanup"] == confirmed[defect]
    else:
        assert record["status"] == "failure"
        assert record["returncode"] == 2
        assert record["failure_scope"] == "global"
        assert record["cancellation_cleanup"] is None
    assert record["guard_custody"]["launch_id"] == owned.launch_id
    assert record["guard_custody"]["summary_path"] == str(summary_path)
    assert owned.cancellation_path.exists()
    assert summary_path.exists() is (defect != "missing")


def test_executor_retains_owner_in_failure_receipt_and_library_exception(
    tmp_path, monkeypatch
):
    from tools.command_execution import GuardedCommand

    command = _synthetic_executor_command("synthetic.unresolved")
    plan = _synthetic_executor_plan((command,), limits={"resource-a": 1})
    monkeypatch.setattr(proof_plan, "_source_tree_changes", lambda: ())
    monkeypatch.setattr(
        proof_plan,
        "toolchain_fingerprints",
        _admit_synthetic_python,
    )
    process = SimpleNamespace(pid=31, returncode=None)
    owned = GuardedCommand(
        process,
        tmp_path / "cancel",
        tmp_path / "summary.json",
        tmp_path / "custody.json",
        "c" * 32,
        tmp_path / "startup.json",
        command.argv,
    )
    error = subprocess.TimeoutExpired("guard", 5)
    error.guard_command = owned
    record = {
        **_successful_synthetic_record(command),
        "status": "failure",
        "returncode": 2,
        "failure_scope": "global",
        "failure_reason": "guard outcome unavailable or inconsistent",
        "guard_custody": {
            "launch_id": owned.launch_id,
            "summary_path": str(owned.summary_path),
            "startup_path": str(owned.startup_path),
            "evidence_path": str(owned.evidence_path),
            "cancellation_path": str(owned.cancellation_path),
            "terminal": False,
        },
    }
    error.proof_record = record

    def run(*_args, **_kwargs):
        raise error

    monkeypatch.setattr(proof_plan, "_run_command", run)
    receipt_path = tmp_path / "receipt.json"
    with pytest.raises(ExceptionGroup) as caught:
        proof_plan.execute_commands(plan, (command,), receipt_path)
    assert caught.value.exceptions == (error,)
    assert caught.value.exceptions[0].guard_command is owned
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert receipt["status"] == "failure"
    assert receipt["executed_partitions"] == []
    assert receipt["commands"][0]["guard_custody"] == record["guard_custody"]
    # The CLI may release its Python objects: ordinary durable custody references
    # remain in the failure receipt and the autonomous guard owns eventual close.
    monkeypatch.setattr(proof_plan.ProofPlan, "load", lambda _: plan)
    monkeypatch.setattr(
        proof_plan, "_topological_commands", lambda *_a, **_k: (command,)
    )
    assert (
        proof_plan.main(["--run-command", command.id, "--receipt", str(receipt_path)])
        == 2
    )
    assert (
        json.loads(receipt_path.read_text(encoding="utf-8"))["commands"][0][
            "guard_custody"
        ]["launch_id"]
        == owned.launch_id
    )


def test_cli_process_exit_preserves_autonomous_guard_and_eventual_closure(tmp_path):
    """The CLI's interpreter exits while its existing guard still owns closure."""
    from tools.command_execution import CommandExecutor
    from tools import memory_guard

    root = Path(proof_plan.__file__).resolve().parents[1]
    release = tmp_path / "release"
    entered = tmp_path / "entered"
    ready = tmp_path / "ready"
    receipt = tmp_path / "receipt.json"
    worker = tmp_path / "held_worker.py"
    worker.write_text(
        "import os,pathlib,sys,time\n"
        f"sys.path.insert(0, {str(root)!r})\n"
        "from tools import guarded_exec\n"
        "if os.environ.get('MOLT_TEST_HOLD_CLOSURE') == '1':\n"
        " guard=guarded_exec.harness_memory_guard.memory_guard\n"
        " original=guard._temporary_artifact_descendant_closure\n"
        " def held(**kwargs):\n"
        f"  pathlib.Path({str(entered)!r}).write_text('entered', encoding='utf-8')\n"
        "  deadline=time.monotonic()+30\n"
        f"  while not pathlib.Path({str(release)!r}).exists() and time.monotonic()<deadline: time.sleep(.02)\n"
        "  return original(**kwargs)\n"
        " guard._temporary_artifact_descendant_closure=held\n"
        "raise SystemExit(guarded_exec.main())\n",
        encoding="utf-8",
    )
    live_code = (
        f"import pathlib; pathlib.Path({str(ready)!r}).write_text('ready', encoding='utf-8')\n"
        + HUNG_CHILD_SOURCE
    )
    fail_code = (
        "import pathlib,time; deadline=time.monotonic()+15\n"
        f"while not pathlib.Path({str(ready)!r}).exists() and time.monotonic()<deadline: time.sleep(.02)\n"
        "raise SystemExit(130)"
    )
    commands = (
        replace(
            _synthetic_executor_command("synthetic.fail"),
            data={
                **_synthetic_executor_command("synthetic.fail").data,
                "argv": [sys.executable, "-c", fail_code],
                "timeout_seconds": 20,
            },
        ),
        replace(
            _synthetic_executor_command("synthetic.live", resource_class="resource-b"),
            data={
                **_synthetic_executor_command(
                    "synthetic.live", resource_class="resource-b"
                ).data,
                "argv": [sys.executable, "-c", live_code],
                "timeout_seconds": 20,
                "env": {"MOLT_TEST_HOLD_CLOSURE": "1"},
            },
        ),
    )
    cli = tmp_path / "proof_cli.py"
    cli.write_text(
        "import sys\nfrom dataclasses import replace\nfrom pathlib import Path\n"
        f"sys.path.insert(0, {str(root)!r})\n"
        "from tools import proof_plan as p\nfrom tools.command_execution import CommandExecutor\n"
        "base=p.ProofPlan.load()\n"
        f"commands=tuple(p.ProofCommand(identity,data) for identity,data in {[(c.id, c.data) for c in commands]!r})\n"
        "plan=replace(base,commands=commands,executor_max_workers=2,resource_policies=(p.ResourcePolicy('resource-a',1),p.ResourcePolicy('resource-b',1)))\n"
        "p.ProofPlan.load=lambda _:plan\np._topological_commands=lambda *a,**k:commands\n"
        "p._source_tree_changes=lambda:()\np.toolchain_fingerprints=lambda *a,**k:{}\n"
        "p._source_identity=lambda:{'commit':'a'*40,'tree':'b'*40}\n"
        "from molt.python_interpreter import parse_python_invocation\n"
        "start=CommandExecutor.start_owned\n"
        "def held_start(self,args,**kwargs):\n"
        " script=1+len(parse_python_invocation(args).interpreter_options)\n"
        f" return start(self,[*args[:script],{str(worker)!r},*args[script+1:]],**kwargs)\n"
        "CommandExecutor.start_owned=held_start\n"
        f"raise SystemExit(p.main(['--run-family','synthetic','--receipt',{str(receipt)!r}]))\n",
        encoding="utf-8",
    )
    executor = CommandExecutor(prefix="MOLT_PYTEST", repo_root=root)
    with (tmp_path / "cli.log").open("wb") as output:
        process = executor.start_owned(
            [sys.executable, str(cli)],
            cwd=root,
            env={**os.environ, "MOLT_MEMORY_GUARD_STATE_ROOT": str(tmp_path / "state")},
            stdout=output,
            stderr=output,
        )
        try:
            assert process.wait(timeout=20) == 2
            payload = json.loads(receipt.read_text(encoding="utf-8"))
            assert payload["status"] == "failure"
            live = next(r for r in payload["commands"] if r["id"] == "synthetic.live")
            custody = live["guard_custody"]
            assert live["status"] == "failure"
            assert custody["terminal"] is False
            assert custody["observation_error"]["type"] == "TimeoutExpired"
            assert entered.is_file()
            startup = json.loads(
                Path(custody["startup_path"]).read_text(encoding="utf-8")
            )
            assert startup["launch_id"] == custody["launch_id"]
            assert startup["guard_pid"] in memory_guard.sample_processes()
            release.write_text("release", encoding="utf-8")
            deadline = time.monotonic() + 10
            terminal = {}
            while time.monotonic() < deadline:
                terminal = json.loads(
                    Path(custody["summary_path"]).read_text(encoding="utf-8")
                )
                if terminal.get("descendants_closed") is True:
                    break
                time.sleep(0.02)
            assert terminal["descendants_closed"] is True
            assert terminal["cancelled"] is True
            assert terminal["launch_id"] == custody["launch_id"]
            assert terminal["child_process"] == startup["child_process"]
            assert (
                startup["child_process"]["pid"] not in memory_guard.sample_processes()
            )
            assert (
                json.loads(receipt.read_text(encoding="utf-8"))["status"] == "failure"
            )
        finally:
            release.write_text("release", encoding="utf-8")
            process.wait(timeout=30)


def test_wasi_c_abi_witness_is_required_and_selects_sdk_compiler():
    policies = {policy.name: policy for policy in PLAN.toolchain_policies}
    command = next(
        command for command in PLAN.commands if command.id == "wasm.test.control-flow"
    )
    assert "wasm.build.host" in command.dependencies
    assert "wasi-clang" in command.toolchains
    assert "tests/test_wasm_longdouble_printf_link.py" in command.argv
    assert command.argv[:3] == ("python3", "tools/venv_exec.py", "python3")
    assert "wasm.build.shared-runtime" in command.dependencies
    assert command.data["timeout_budget"] == "integration"
    assert "main" in command.data["tiers"]
    assert all(item.id != "wasm.execute.c-abi" for item in PLAN.commands)
    workflow = (
        Path(__file__).resolve().parents[1] / ".github/workflows/molt-wasm-ci.yml"
    ).read_text(encoding="utf-8")
    steps = workflow.split("      - ")
    setup_index = next(
        index
        for index, step in enumerate(steps)
        if "uses: ./.github/actions/setup-project\n" in step
    )
    run_index = next(
        index
        for index, step in enumerate(steps)
        if "tools/proof_plan.py --run-family wasm" in step
    )
    assert setup_index < run_index
    assert 'sync-frozen: "true"' in steps[setup_index]
    assert "sync-groups: source-build-numpy" in steps[setup_index]
    assert policies["wasi-clang"].data["wasi_sdk_tool"] == "clang"
    assert policies["wasi-clang"].identity_kind == "executable"
    assert policies["clang"].data["setup_value"] == "22.1.8"


def test_wasm_execution_uses_selected_host_from_its_completed_build():
    commands = {command.id: command for command in PLAN.commands}
    for name in ("hello", "comprehension", "sieve"):
        execute = commands[f"wasm.run.{name}"]
        compile = commands[f"wasm.compile.{name}"]
        assert compile.id in execute.dependencies
        assert "wasm.build.host" in execute.dependencies
        assert "wasm.build.host" not in compile.dependencies
        order = [
            command.id
            for command in proof_plan._topological_commands(PLAN, command_id=execute.id)
        ]
        assert order.index("wasm.build.host") < order.index(execute.id)
        assert order.index(compile.id) < order.index(execute.id)
        assert execute.argv == (
            "python3",
            "tools/venv_exec.py",
            "python3",
            "tools/run_wasm_host.py",
            "--cargo-profile",
            "dev-fast",
            "--",
            f"/tmp/molt-wasm-ci/{name}/manifest.json",
        )
        assert execute.toolchains == ("python",)


def test_wasi_compiler_fingerprint_bypasses_native_path_and_binds_helpers(
    tmp_path, monkeypatch
):
    from molt import llvm_toolchain, wasi_sdk_identity

    compiler = tmp_path / "clang"
    compiler.write_bytes(b"selected SDK compiler")
    policy = next(
        policy for policy in PLAN.toolchain_policies if policy.name == "wasi-clang"
    )
    selected = []

    def resolve(root, role, *, environ):
        selected.append(role)
        return compiler

    monkeypatch.setattr(llvm_toolchain, "resolve_wasi_sdk_tool", resolve)
    monkeypatch.setattr(
        proof_plan,
        "find_executable",
        lambda *_a, **_k: pytest.fail("native PATH consulted"),
    )
    install_module_view(
        monkeypatch,
        "subprocess",
        subprocess,
        toolchain_probe,
        run=lambda argv, **kwargs: subprocess.CompletedProcess(
            argv, 0, "clang version 23.1.0", ""
        ),
    )
    closure = {
        "resources": "first",
        "process_images": [
            {
                "path": str(compiler),
                "sha256": hashlib.sha256(compiler.read_bytes()).hexdigest(),
            },
        ],
    }
    monkeypatch.setattr(
        llvm_toolchain, "capture_wasi_sdk_selection", lambda **kwargs: closure
    )
    monkeypatch.setattr(
        wasi_sdk_identity,
        "capture_wasi_sdk_tool_files",
        lambda selected: selected["process_images"],
    )
    open_file = Path.open

    def no_duplicate_image_read(path, *args, **kwargs):
        assert path != compiler, "SDK capture's compiler identity was hashed again"
        return open_file(path, *args, **kwargs)

    with monkeypatch.context() as io_scope:
        io_scope.setattr(Path, "open", no_duplicate_image_read)
        first = proof_plan._version_fingerprint(
            policy, environment=os.environ, python_executable=Path(sys.executable)
        )
        closure["resources"] = "changed helper"
        second = proof_plan._version_fingerprint(
            policy, environment=os.environ, python_executable=Path(sys.executable)
        )
        assert first["path"] == str(compiler) == second["path"]
        assert first["identity_sha256"] != second["identity_sha256"]
        assert selected == ["clang", "clang"]


def test_ninja_identity_binds_locked_release_and_observed_distribution_banner(
    tmp_path, monkeypatch
):
    import tomllib

    policy = next(
        policy for policy in PLAN.toolchain_policies if policy.name == "ninja"
    )
    root = Path(__file__).resolve().parents[1]
    package = next(
        item
        for item in tomllib.loads((root / "uv.lock").read_text(encoding="utf-8"))[
            "package"
        ]
        if item["name"] == "ninja"
    )
    assert package["version"] == policy.data["setup_value"] == "1.13.2"
    assert any(
        wheel["hash"]
        == "sha256:fd82e26c0706ad4ab88e5fdd26f3fab0a987a90f810160f6c322e752c6af298b"
        for wheel in package["wheels"]
    )
    pattern = str(policy.data["version_pattern"])
    observed = "1.13.2"
    assert re.fullmatch(pattern, observed)
    for rejected in (
        "1.13.1.git.kitware.jobserver-pipe-1",
        "1.13.0",
        "1.13.21",
        "1.13.2.git.unowned",
        "1.13.2.git.kitware.jobserver-pipe-2",
    ):
        assert not re.fullmatch(pattern, rejected)
    executable = tmp_path / "ninja"
    executable.write_bytes(b"pinned ninja distribution image")
    monkeypatch.setattr(
        proof_plan,
        "find_executable",
        lambda _command, *, environment, cwd=None: Path(str(executable)),
    )
    install_module_view(
        monkeypatch,
        "subprocess",
        subprocess,
        toolchain_probe,
        run=lambda argv, **kwargs: subprocess.CompletedProcess(
            argv, 0, observed + "\n", ""
        ),
    )
    fingerprint = proof_plan._version_fingerprint(
        policy, environment=os.environ, python_executable=Path(sys.executable)
    )
    assert fingerprint["version"] == observed
    assert (
        fingerprint["executable_sha256"]
        == hashlib.sha256(executable.read_bytes()).hexdigest()
    )


@pytest.mark.parametrize(
    "role, digest_field, version",
    [
        ("wasi-clang", "wasi_sdk_sha256", "clang version 23.1.0"),
        ("llvm-sdk", "llvm_sdk_sha256", "22.1.8"),
    ],
)
def test_receipt_verdict_binds_sdk_closure_without_changing_native_hashes(
    tmp_path, role, digest_field, version
):
    command = next(item for item in PLAN.commands if item.id == "python.static.ty")
    for sibling in PLAN.commands:
        if sibling.family == command.family and sibling.id != command.id:
            (tmp_path / f"{sibling.id}.json").write_text(
                json.dumps(_receipt_for(sibling, tmp_path)), encoding="utf-8"
            )
    receipt = _receipt_for(command, tmp_path)
    policy = next(item for item in PLAN.toolchain_policies if item.name == role)
    sdk = {
        "path": "/sdk/bin/clang",
        "launcher_path": "/sdk/bin/clang-23",
        "launcher_sha256": "1" * 64,
        "content_path": "/sdk/bin/clang-23",
        "executable_sha256": "1" * 64,
        "version": version,
        "probe_cwd": ".",
        "version_pattern": policy.data["version_pattern"],
        digest_field: "2" * 64,
    }
    # Independent wire oracle: native identities retain their old seven fields;
    # this selected SDK role binds its complete captured closure as field eight.
    sdk["identity_sha256"] = hashlib.sha256(
        (
            "/sdk/bin/clang\0/sdk/bin/clang-23\0"
            + "1" * 64
            + "\0/sdk/bin/clang-23\0"
            + "1" * 64
            + f"\0{version}\0.\0"
            + "2" * 64
        ).encode()
    ).hexdigest()
    receipt["toolchains"][role] = sdk
    path = tmp_path / "sdk.json"
    path.write_text(json.dumps(receipt), encoding="utf-8")
    assert _verify_receipts(PLAN, ["python_static"], tmp_path) == []
    sdk[digest_field] = "3" * 64
    path.write_text(json.dumps(receipt), encoding="utf-8")
    assert any(
        f"{role} toolchain identity hash is invalid" in error
        for error in _verify_receipts(PLAN, ["python_static"], tmp_path)
    )
    del sdk[digest_field]
    path.write_text(json.dumps(receipt), encoding="utf-8")
    assert any(
        f"invalid {role} toolchain identity" in error
        for error in _verify_receipts(PLAN, ["python_static"], tmp_path)
    )


def test_selected_sdk_fingerprint_roundtrips_through_actual_receipt_receiver(
    tmp_path, monkeypatch
):
    from tests.runtime_build_identity_helper import (
        RuntimeFixtureRoot,
        provisioned_wasi_sdk_fixture,
    )

    installation = provisioned_wasi_sdk_fixture(RuntimeFixtureRoot(tmp_path))
    with monkeypatch.context() as selected:
        selected.setenv("WASI_SDK_PATH", str(installation.sdk))
        install_module_view(
            selected,
            "subprocess",
            subprocess,
            toolchain_probe,
            run=lambda argv, **kwargs: subprocess.CompletedProcess(
                argv, 0, "clang version 23.1.0", ""
            ),
        )
        sdk = proof_plan.toolchain_fingerprints(
            PLAN.toolchain_policies,
            ("wasi-clang",),
            environment=os.environ,
            python_executable=Path(sys.executable),
        )["wasi-clang"]
    command = next(item for item in PLAN.commands if item.id == "python.static.ty")
    receipt_root = tmp_path / "receipts"
    receipt_root.mkdir()
    for sibling in PLAN.commands:
        if sibling.family == command.family and sibling.id != command.id:
            (receipt_root / f"{sibling.id}.json").write_text(
                json.dumps(_receipt_for(sibling, receipt_root)), encoding="utf-8"
            )
    receipt = _receipt_for(command, receipt_root)
    receipt["toolchains"]["wasi-clang"] = sdk
    path = receipt_root / "sdk.json"
    path.write_text(json.dumps(receipt), encoding="utf-8")
    assert _verify_receipts(PLAN, ["python_static"], receipt_root) == []
    native_name = next(name for name in receipt["toolchains"] if name != "wasi-clang")
    native = receipt["toolchains"][native_name]
    native["wasi_sdk_sha256"] = sdk["wasi_sdk_sha256"]
    # Even a correctly sealed extended digest must not change the native contract.
    native["identity_sha256"] = hashlib.sha256(
        "\0".join(
            str(native[key])
            for key in (
                "path",
                "launcher_path",
                "launcher_sha256",
                "content_path",
                "executable_sha256",
                "version",
                "probe_cwd",
                "wasi_sdk_sha256",
            )
        ).encode()
    ).hexdigest()
    path.write_text(json.dumps(receipt), encoding="utf-8")
    assert any(
        f"invalid {native_name} toolchain identity" in error
        for error in _verify_receipts(PLAN, ["python_static"], receipt_root)
    )


@pytest.mark.parametrize(
    "owner",
    [
        "local.backend-environment-contract",
        "python.unit.cli.import-collection",
        "wasm.host.runner-fixtures",
    ],
)
def test_native_import_collection_fixtures_declare_compilers_for_each_execution_owner(
    owner: str,
) -> None:
    from tools import molt_dev_policy

    target = "tests/cli/test_cli_import_collection.py"
    if owner.startswith("local."):
        # Select this rule alone: an unrelated LLVM gate or the always gates
        # must not supply the compilers these real native fixtures require.
        config = molt_dev_policy.GateConfig.load(PLAN.path)
        rule = next(rule for rule in config.rules if rule.name == owner[6:])
        isolated = _rule_only(config, rule)
        selected, matched = isolated.select(["src/molt/cli/backend_daemon_logs.py"])
        assert [rule.name for rule in matched] == ["backend-environment-contract"]
        selector = next(gate for gate in selected if "-k" in gate.command)
        assert target in selector.command
        assert "backend_daemon" in selector.command[selector.command.index("-k") + 1]
        assert {"hosted-clang", "rustc"} <= set(
            PLAN.toolchain_closure(selector.toolchains)
        )
    else:
        command = next(command for command in PLAN.commands if command.id == owner)
        if owner == "python.unit.cli.import-collection":
            assert command.data["pytest_observed_inputs"] is True
        if owner == "wasm.host.runner-fixtures":
            # This relocated case compiles both empty and nonempty C objects.
            assert (
                target + "::test_cached_backend_artifact_validity_guard" in command.argv
            )
        else:
            # The full-file owner retains the three native-reference controls;
            # only the five cases executed by the WASM owner are deselected.
            assert target in command.argv
            assert not any(
                "unresolved_user_module_chunks" in argument
                or "unresolved_stdlib_module_reference" in argument
                for argument in command.argv
                if argument.startswith(target + "::")
            )
        assert {"hosted-clang", "rustc"} <= set(PLAN.required_toolchains(command))


def test_experimental_backend_selection_names_each_selection_form() -> None:
    # A synthetic excluded backend: the live table excludes none (HF-830).
    excluded = frozenset({"probe"})
    select = proof_plan.experimental_backend_selection
    assert (
        select(
            ["python3", "-m", "molt.cli", "build", "a.py", "--target", "probe"],
            None,
            excluded,
        )
        == "--target probe"
    )
    assert select(["cargo", "test", "-p", "molt-backend-probe"], None, excluded) == (
        "-p molt-backend-probe"
    )
    assert (
        select(
            [
                "cargo",
                "test",
                "--features",
                "molt-backend/native-backend,molt-backend/probe-backend",
            ],
            None,
            excluded,
        )
        == "--features molt-backend/native-backend,molt-backend/probe-backend"
    )
    assert select(
        ["cargo", "test", "--all-targets"], "runtime/molt-backend-probe", excluded
    ) == ("cwd runtime/molt-backend-probe")
    # A Cargo target triple, a supported backend and a whole-workspace lint are
    # not selections of an experimental backend.
    assert (
        select(
            ["cargo", "build", "--target", "wasm32-wasip1", "-p", "molt-runtime"],
            None,
            excluded,
        )
        is None
    )
    assert (
        select(
            ["cargo", "test", "--features", "molt-backend/native-backend"],
            None,
            excluded,
        )
        is None
    )
    assert select(["cargo", "clippy", "--workspace"], None, excluded) is None


def test_live_plan_runs_no_experimental_backend_before_the_schedule() -> None:
    assert not [error for error in PLAN.validate() if "experimental backend" in error]
    excluded = proof_plan.excluded_backends()
    for command in PLAN.commands:
        if proof_plan.experimental_backend_selection(
            command.argv, command.data.get("cwd"), excluded
        ):
            # Only the schedule may run an experimental backend.
            assert tuple(command.data["tiers"]) == ("scheduled",), command.id


def test_native_fixture_compiler_capability_keeps_llvm_abi_pin_separate() -> None:
    policies = {policy.name: policy for policy in PLAN.toolchain_policies}
    fixture = policies["hosted-clang"]
    abi = policies["clang"]
    assert fixture.data["executable"] == abi.data["executable"] == "clang"
    assert fixture.inferred_executable is None
    assert abi.inferred_executable == "clang"
    for version in ("Ubuntu clang version 18.1.8", "Apple clang version 17.0.0"):
        assert re.search(fixture.data["version_pattern"], version)
        assert not re.search(abi.data["version_pattern"], version)
    assert not re.search(fixture.data["version_pattern"], "unidentified compiler")


@pytest.mark.parametrize("rule_name", ["backend-native", "backend-llvm"])
def test_native_execution_helper_selects_all_compiled_consumers(rule_name: str) -> None:
    from tools import molt_dev_policy

    config = molt_dev_policy.GateConfig.load(PLAN.path)
    rule = next(rule for rule in config.rules if rule.name == rule_name)
    # backend-native and backend-llvm are postsubmit-only (HF-1047).
    gates, matched = _rule_only(config, rule).select(
        ["runtime/molt-backend-native/src/test_support/native_object_execution.rs"],
        mode=molt_dev_policy.LandingMode.POSTSUBMIT,
    )
    assert [rule.name for rule in matched] == [rule_name]
    test_gates = [
        gate
        for gate in gates
        if isinstance(gate.command, str) and gate.command.startswith("cargo test ")
    ]
    assert test_gates
    assert all(
        "rustc" in PLAN.toolchain_closure(gate.toolchains) for gate in test_gates
    )


def test_native_execution_helper_selects_rust_and_llvm_ci() -> None:
    selected = PLAN.select(
        ["runtime/molt-backend-native/src/test_support/native_object_execution.rs"]
    )
    assert {"rust", "llvm"} <= {family.name for family in selected.selected}


def test_differential_proofs_select_their_host_compiler_profile_explicitly() -> None:
    import shlex

    expected = {
        "tir.reference.corpus": "dev",
        "tir.reference.sample": "dev",
        "wasm.test.runtime-import-conformance": "dev",
        "runtime.public-consumers.native": "release",
        "runtime.public-consumers.wasm": "release",
        # The JIT tier is a development tier: its twin gate runs the dev compiler.
        "native.jit-aot-twins": "dev",
        # A 3.12-only witness: later versions reject its source.
        "r6.surrogate-docstring-witness.py312": "dev",
    }
    expected.update(
        (lane.id, "dev")
        for lane in PLAN.named_lanes
        if lane.id.startswith("r6.target-version-parity.")
    )
    # A finding family's lane pins how the development compiler fails today.
    expected.update(
        (lane.id, "dev") for lane in PLAN.named_lanes if lane.id.startswith("findings.")
    )
    actual = {}
    for command in (*PLAN.commands, *PLAN.named_lanes):
        if "tests/molt_diff.py" not in command.argv:
            continue
        actual[command.id] = command.argv[command.argv.index("--compiler-profile") + 1]
        assert "MOLT_BACKEND_PROFILE" not in command.data.get("env", {})
    assert actual == expected
    from tools import molt_dev_policy

    rule = next(
        rule
        for rule in molt_dev_policy.GateConfig.load(PLAN.path).rules
        if rule.name == "runtime-regex"
    )
    (differential,) = [
        shlex.split(gate) for gate in rule.gates if "tests/molt_diff.py" in gate
    ]
    assert differential[differential.index("--compiler-profile") + 1] == "dev"
    assert differential[differential.index("--build-profile") + 1] == "dev"


def test_wasm_runtime_and_host_prerequisites_follow_actual_consumers():
    commands = {command.id: command for command in PLAN.commands}
    for name in ("wasm.build.shared-runtime", "wasm.build.split-runtime-release"):
        command = commands[name]
        assert command.dependencies == ()
        assert set(command.toolchains) == {
            "python",
            "uv",
            "rustc",
            "cargo",
            "wasm-ld",
            "wasm-tools",
            "wasi-clang",
        }
    assert commands["wasm.build.host"].dependencies == ()
    assert set(commands["wasm.build.host"].toolchains) == {"rustc", "cargo"}
    for name in (
        "wasm.compile.hello",
        "wasm.compile.comprehension",
        "wasm.compile.sieve",
    ):
        selected = {
            command.id
            for command in proof_plan._topological_commands(PLAN, command_id=name)
        }
        assert "wasm.build.host" not in selected
        assert {name, "wasm.build.backend", "wasm.build.shared-runtime"} <= selected
    split = "wasm.integration.split-runtime"
    assert {
        command.id
        for command in proof_plan._topological_commands(PLAN, command_id=split)
    } == {split, "wasm.build.backend", "wasm.build.split-runtime-release"}
    # The split artifact and browser VFS consumers execute Node, with no native
    # precompile request. The native consumers below retain their host producer;
    # the freestanding file's `--precompile` test is one of them.
    for name in (
        "wasm.test.freestanding-e2e",
        "wasm.run.hello",
        "wasm.run.comprehension",
        "wasm.run.sieve",
        "wasm.test.control-flow",
        "wasm.test.finally-pending-observer-parity.wasm",
    ):
        assert "wasm.build.host" in commands[name].dependencies
    for name in (
        "wasm.compile.hello",
        "wasm.compile.comprehension",
        "wasm.compile.sieve",
        "wasm.test.control-flow",
        "wasm.test.freestanding-e2e",
        "wasm.test.finally-pending-observer-parity.wasm",
        "wasm.integration.split-runtime",
    ):
        assert "wasm.build.backend" in commands[name].dependencies


def test_runtime_boundary_consumers_keep_executable_toolchain_authority():
    from tools.proof_queue_pkg.policy import _proof_command_policy_error

    rows = {row.id: row for row in proof_plan.ProofPlan.load().commands}
    native = rows["native.integration.python-custody"]
    wasi = rows["rust.test.wasi-runtime-lifecycle"]
    clippy = rows["rust.clippy.wasi32"]
    for row in (native, wasi, clippy):
        assert _proof_command_policy_error(list(row.argv)) is None
        envelope = command_admission.envelope_for_command(row.argv)
        assert envelope["proof_plan_command_ids"] == [row.id]
        expected_tools = set(row.toolchains)
        if "cargo" in expected_tools:
            expected_tools |= {"git", "kache"}
        assert set(envelope["toolchains"]) == expected_tools
    assert (
        "tests/cli/test_cli_native_main_stub_authority.py::"
        "test_rendered_native_main_hands_the_runtime_status_to_its_exit"
    ) in native.argv
    assert {"clang", "llvm-ar", "llvm-nm", "wasm-ld"} <= set(native.toolchains)
    assert {"cargo", "rustc", "wasi-clang", "wasm-ld"} <= set(wasi.toolchains)
    assert wasi.argv[wasi.argv.index("--policy") + 1] == "wasi-lifecycle"
    assert proof_plan.cargo_native_units(wasi.data) == {"target": ["c"]}

    assert clippy.argv == (
        "uv",
        "run",
        "--active",
        "--project",
        ".",
        "--python",
        "3.12",
        "--no-sync",
        "--no-config",
        "python",
        "tools/run_runtime_test_gate.py",
        "--policy",
        "wasi-clippy",
        "--profile",
        "dev",
        "--build-timeout-seconds",
        "1200",
    )
    assert set(clippy.toolchains) == {
        "python",
        "uv",
        "rustc",
        "cargo",
        "wasi-clang",
        "wasm-ld",
    }
    assert proof_plan.cargo_native_units(clippy.data) == {"target": ["c"]}
    assert (clippy.data["timeout_budget"], clippy.data["timeout_seconds"]) == (
        "cold",
        1200,
    )


def test_native_c_obligation_is_declared_only_for_confirmed_c_builders():
    plan = proof_plan.ProofPlan.load()
    declared = {
        row.id for row in plan.commands if proof_plan.cargo_native_units(row.data)
    }
    # Each confirmed builder appears once in this independent source oracle.
    # Native wrappers/ABI shims use C; full runtimes also compile simdutf.
    expected = {
        name: {"target": ["c"]}
        for name in {
            "linker.test.generated-object-admission",
            "llvm.build.backend",
            "llvm.clippy.backend",
            "llvm.test.lowering",
            "rust.clippy.wasi32",
            "rust.test.compiler-authorities",
            "rust.test.ir-wasm-runtime-authorities",
            "rust.test.wasi-runtime-lifecycle",
            "wasm.build.host",
        }
    }
    expected.update(
        {
            name: {"target": ["c", "c++"]}
            for name in {
                "llvm.test.differential",
                "native.integration.bench-cli",
                "native.integration.capability-manifest",
                "native.integration.cli-smoke",
                "native.integration.metamorphic",
                "performance.instructions",
                "performance.instructions-nightly",
                "tir.reference.corpus",
                "tir.reference.sample",
                "nightly.determinism.checkout-independence",
                "nightly.determinism.compiler-prewarm",
                "nightly.determinism.runtime",
                "nightly.shards.prepare",
                "nightly.verification-t3.compiler-prewarm",
                "nightly.verification-t3.fuzz-compiler",
                "nightly.verification-t3.fuzz-tests",
                "nightly.verification-t3.reproducibility",
                "portability.rust.linux-aarch64.clippy-workspace",
                "portability.rust.macos.clippy-workspace",
                "portability.rust.macos.runtime-gate",
                "python.unit.compiled-contracts.prepare.macos",
                "python.unit.compiled-contracts.macos",
                "runtime.cost.candidate",
                "rust.clippy.workspace-default",
                "rust.test.default-truth",
                "rust.test.runtime-cold-lifecycle",
                "rust.test.runtime-extension-admission",
                "wasm.test.c-type-subclass-parity.native",
                "wasm.test.finally-pending-observer-parity.native",
                "wasm.test.runtime-import-conformance",
            }
        }
    )
    # libFuzzer is C++; the runtime fuzz workspace also builds the runtime's C.
    expected["rust.check.fuzz"] = {"target": ["c++"]}
    expected["rust.check.fuzz-backend"] = {"target": ["c++"]}
    expected["rust.check.fuzz-runtime"] = {"target": ["c", "c++"]}
    assert declared == set(expected)
    from tools.proof_queue_pkg.policy import _canonical_cargo_proof_command

    for row in plan.commands:
        if row.id not in declared:
            continue
        required = expected[row.id]
        envelope = command_admission.envelope_for_command(list(row.argv))
        assert row.id in envelope["proof_plan_command_ids"]
        assert envelope["cargo_native_units"] == required
        if row.argv[0] == "cargo":
            wrapped = _canonical_cargo_proof_command(list(row.argv[1:]))
            delegated = command_admission.envelope_for_command(wrapped)
            assert delegated["cargo_native_units"] == required
            assert delegated["delegated"]["cargo_native_units"] == required
    # The backend is Rust-only even though it needs the SDK's tools; clippy
    # above checks the runtime's actual C producer and declares it separately.
    for name in (
        "wasm.build.backend",
        "wasm.build.shared-runtime",
        "wasm.build.split-runtime-release",
        "wasm.test.finally-pending-observer-parity.wasm",
    ):
        row = next(row for row in plan.commands if row.id == name)
        assert proof_plan.cargo_native_units(row.data) == {}


@pytest.mark.parametrize(
    "units,tools",
    [
        (["target"], ["cargo", "rustc"]),
        ({"everything": ["c"]}, ["cargo", "rustc"]),
        ({"target": []}, ["cargo", "rustc"]),
        ({"target": ["c", "c"]}, ["cargo", "rustc"]),
        ({"host": ["rust"]}, ["cargo", "rustc"]),
        ({"target": ["c"]}, ["rustc"]),
        ({"host": ["c++"]}, ["cargo"]),
    ],
)
def test_native_c_declaration_rejects_unbound_or_duplicate_units(units, tools):
    with pytest.raises(ValueError, match="native C|cargo_native_units"):
        proof_plan.cargo_native_units(
            {"cargo_native_units": units, "toolchains": tools}
        )


@pytest.mark.parametrize("name", ["rustc", "cargo"])
@pytest.mark.parametrize("explicit", [False, True])
def test_rust_fingerprint_keeps_selected_physical_tool_without_rustup(
    tmp_path, monkeypatch, name, explicit
):
    from molt import process_guard

    selected = tmp_path / name
    selected.write_bytes(b"independent physical Rust component")
    selected.chmod(0o755)
    (tmp_path / ("rustup.exe" if os.name == "nt" else "rustup")).write_bytes(
        b"different rustup image"
    )
    for key in ("RUSTC", "CARGO", "CARGO_BUILD_RUSTC"):
        monkeypatch.delenv(key, raising=False)
    if explicit:
        monkeypatch.setenv(
            "CARGO_BUILD_RUSTC" if name == "rustc" else "CARGO", str(selected)
        )
    requests, commands = [], []

    def which(requested, *, environment, cwd=None):
        requests.append(requested)
        assert requested == (str(selected) if explicit else name)
        return Path(selected)

    def run(command, **kwargs):
        commands.append(command)
        assert command[0] == str(selected)
        return subprocess.CompletedProcess(command, 0, name + " 1.99.0", "")

    monkeypatch.setattr(proof_plan, "find_executable", which)
    install_module_view(monkeypatch, "subprocess", subprocess, toolchain_probe, run=run)
    monkeypatch.setattr(
        process_guard,
        "run_completed_command",
        lambda *args, **kwargs: pytest.fail("physical component invoked rustup"),
    )
    policy = next(row for row in PLAN.toolchain_policies if row.name == name)
    result = proof_plan._version_fingerprint(
        policy, environment=os.environ, python_executable=Path(sys.executable)
    )
    assert result["content_path"] == str(selected)
    assert (
        result["executable_sha256"] == hashlib.sha256(selected.read_bytes()).hexdigest()
    )
    assert len(commands) == len(requests) == 1


@pytest.mark.parametrize("role", ["clang", "llvm-ar", "wasm-ld"])
def test_sdk_fingerprint_refuses_changed_helper_before_version_probe(
    tmp_path, monkeypatch, role
):
    from tests.runtime_build_identity_helper import (
        RuntimeFixtureRoot,
        clear_wasm_toolchain_selection,
        provisioned_wasi_sdk_fixture,
    )

    installation = provisioned_wasi_sdk_fixture(RuntimeFixtureRoot(tmp_path))
    fact = installation.tool_fact(role)
    content = installation.sdk / str(fact["content_path"])
    content.write_bytes(content.read_bytes() + b"changed after provisioning")
    clear_wasm_toolchain_selection(monkeypatch)
    monkeypatch.setenv("WASI_SDK_PATH", str(installation.sdk))
    install_module_view(
        monkeypatch,
        "subprocess",
        subprocess,
        toolchain_probe,
        run=lambda *args, **kwargs: pytest.fail(
            "changed SDK helper reached a version probe"
        ),
    )
    with pytest.raises(
        ValueError, match="helper differs from its provisioned generation"
    ):
        proof_plan.toolchain_fingerprints(
            PLAN.toolchain_policies,
            ("wasi-clang",),
            environment=os.environ,
            python_executable=Path(sys.executable),
        )


@pytest.mark.parametrize(
    "cli,environment,configured,expected",
    [
        ({"build": {"rustc": "cli"}}, {"RUSTC": "env"}, "config", "cli"),
        ({}, {"RUSTC": "env", "CARGO_BUILD_RUSTC": "cargo-env"}, "config", "env"),
        ({}, {"CARGO_BUILD_RUSTC": "cargo-env"}, "config", "cargo-env"),
        ({}, {"RUSTC": ""}, "config", ""),
        ({}, {}, "config", "config"),
        ({}, {}, None, "default"),
    ],
)
def test_core_cargo_selection_preserves_declared_precedence(
    cli, environment, configured, expected
):
    from molt.rust_toolchain import cargo_selected_value

    assert (
        cargo_selected_value(
            {"build": {"rustc": configured}},
            cli,
            environment,
            ("build", "rustc"),
            ("RUSTC", "CARGO_BUILD_RUSTC"),
            "default",
        )
        == expected
    )
    with pytest.raises(ValueError, match="string-keyed table"):
        cargo_selected_value(
            {"build": {"rustc": "value", 1: "invalid"}},
            {},
            {},
            ("build", "rustc"),
            (),
            "default",
        )


def test_fingerprint_mock_preserves_unrelated_process_sampler_boundary(monkeypatch):
    from tests.process_guard_common import run_custody_subject_process

    install_module_view(
        monkeypatch,
        "subprocess",
        subprocess,
        toolchain_probe,
        run=lambda *args, **kwargs: pytest.fail("fingerprint probe must remain unused"),
    )
    result = run_custody_subject_process(
        [sys.executable, "-c", "print('independent-process-boundary')"],
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout.strip() == "independent-process-boundary"


def test_execution_authority_includes_promoted_tool_state_home_owner():
    ROOT = Path(__file__).resolve().parents[1]
    assert ROOT / "src/molt/default_paths.py" in python_capture_authority_paths(
        source_root=ROOT
    )
    source = (ROOT / "tools/proof_plan.toml").read_text(encoding="utf-8")
    assert '"src/molt/default_paths.py"' in source
    assert '"src/molt/cli/default_paths.py"' not in source


def test_native_build_declaration_rejects_retired_field_and_normalizes_roles():
    with pytest.raises(ValueError, match="cargo_native_units"):
        proof_plan.cargo_native_units(
            {
                "cargo_native_c_units": ["target"],
                "toolchains": ["cargo", "rustc"],
            }
        )
    assert proof_plan.cargo_native_units(
        {
            "cargo_native_units": {"host": ["c++"], "target": ["c++", "c"]},
            "toolchains": ["cargo", "rustc"],
        }
    ) == {"target": ["c", "c++"], "host": ["c++"]}


@pytest.mark.parametrize("kind", ["command", "named-lane"])
def test_native_build_envelope_cannot_mutate_cached_plan_authority(kind):
    from tools.proof_queue_pkg import command_admission

    plan = proof_plan.ProofPlan.load()
    rows = plan.commands if kind == "command" else plan.named_lanes
    row = next(row for row in rows if proof_plan.cargo_native_units(row.data))
    command = list(row.argv)
    expected = proof_plan.cargo_native_units(row.data)
    envelope = command_admission.envelope_for_command(command)
    for languages in envelope["cargo_native_units"].values():
        languages.clear()
    assert (
        command_admission.envelope_for_command(command)["cargo_native_units"]
        == expected
    )


def test_runtime_public_consumers_rejects_async_shutdown_stderr() -> None:
    from tools.compat import comparison, test_policy

    lane = PLAN.named_lane("runtime.public-consumers.native")
    shutdown_case = "tests/differential/stdlib/asyncio_task_basic.py"
    assert shutdown_case in lane.differential_cases
    assert shutdown_case in lane.argv
    # These existing async/executor acceptance cases must reject an unraisable
    # finalizer error even when stdout and the exit status remain correct.
    cases = (
        "concurrent_futures_threadpool_basic",
        "concurrent_futures_threadpool_surface",
        "concurrent_futures_cancel",
        "concurrent_futures_terminal_identity",
        "asyncio_executor_run_in_executor",
        "asyncio_to_thread_propagation",
        "asyncio_threadsafe_lifecycle",
        "asyncio_idle_wait_threadsafe_wakeups",
        "asyncio_set_default_executor_invalid",
        "asyncio_task_basic",
    )
    root = Path(__file__).resolve().parents[1]
    for name in cases:
        metadata = test_policy.parse_metadata(
            root / "tests/differential/stdlib" / f"{name}.py"
        )
        assert metadata.stderr_mode == "exact", name
        verdict = comparison.compare_outputs(
            comparison.Outputs("completed\n", "", 0),
            comparison.Outputs(
                "completed\n",
                "Exception ignored in: <function Future.__del__>\n"
                "NameError: name '_molt_asyncio_future_drop' is not defined\n",
                0,
            ),
            stderr_mode=metadata.stderr_mode,
        )
        assert verdict.stdout_ok and verdict.exit_ok, name
        assert not verdict.stderr_ok and not verdict.equal, name


def test_runtime_public_consumers_lane_uses_canonical_diff_outputs() -> None:
    lane = PLAN.named_lane("runtime.public-consumers.native")
    # File outputs inherit the queue-issued differential root. JSON stdout uses
    # the queue capture; explicit file sinks would create a second owner and can
    # mutate the source checkout. Check that invariant without pinning unrelated
    # interpreter, target, or fixture arguments.
    options = {argument.split("=", 1)[0] for argument in lane.argv}
    assert "--json" in options
    assert not {
        "--json-output",
        "--log-dir",
        "--log-file",
        "--log-aggregate",
        "--failures-output",
    }.intersection(options)


@pytest.mark.parametrize("output", ["", None, 0, "unexpected output"])
def test_receipt_preserves_empty_behavioral_probe_contract(tmp_path, output):
    policies = {policy.name: policy for policy in PLAN.toolchain_policies}
    command = next(row for row in PLAN.commands if row.id == "python.static.ty")
    receipt = _receipt_for(command, tmp_path)
    shell = dict(receipt["toolchains"]["uv"])
    shell.update(
        version=output, version_pattern=policies["posix-sh"].data["version_pattern"]
    )
    # Keep a valid digest for the unexpected string, so rejection proves the
    # canonical output constraint rather than a coincidental stale fingerprint.
    if isinstance(output, str):
        shell["identity_sha256"] = proof_plan._toolchain_fingerprint_digest(shell)
    receipt["toolchains"]["posix-sh"] = shell
    (tmp_path / "probe.json").write_text(json.dumps(receipt), encoding="utf-8")
    errors = _verify_receipts(PLAN, ["python_static"], tmp_path)
    shell_errors = [error for error in errors if "posix-sh" in error]
    if output == "" and isinstance(output, str):
        assert not shell_errors, shell_errors
    else:
        assert shell_errors, errors


@pytest.mark.parametrize(
    "name,role", [("llvm-strip", "strip"), ("wasm-opt", "wasm-opt")]
)
def test_compiler_helper_selection_reuses_actual_compiler_authority(
    tmp_path, monkeypatch, name, role
):
    from molt import llvm_wasi_tools
    from molt import wasm_optimizer_identity

    selected = tmp_path / role
    selected.write_bytes(b"selected helper")
    env = {"PATH": "not ambient", "MOLT_TARGET_ROOT": str(tmp_path)}
    seen = []

    def llvm(requested, **kwargs):
        seen.append((requested, kwargs["environment"], kwargs["source_root"]))
        return (selected,)

    def optimizer(**kwargs):
        seen.append(("wasm-opt", kwargs["environment"], kwargs["source_root"]))
        return str(selected)

    monkeypatch.setattr(llvm_wasi_tools, "llvm_tool_candidates", llvm)
    monkeypatch.setattr(wasm_optimizer_identity, "find_wasm_opt", optimizer)
    policy = next(p for p in PLAN.toolchain_policies if p.name == name)
    # A landing controller's own tree is not the candidate that pins the tool.
    candidate = tmp_path / "candidate"
    policy = replace(policy, root=candidate)
    assert (
        proof_plan.compiler_tool_path(policy, environment=env, cwd=tmp_path) == selected
    )
    assert seen == [(role, env, candidate)]


def test_missing_compiler_helper_is_refused_before_probe(monkeypatch, tmp_path):
    from molt import llvm_wasi_tools

    monkeypatch.setattr(llvm_wasi_tools, "llvm_tool_candidates", lambda *a, **k: ())
    policy = next(p for p in PLAN.toolchain_policies if p.name == "llvm-strip")
    with pytest.raises(ValueError, match="selected compiler helper is unavailable"):
        proof_plan.compiler_tool_path(policy, environment={}, cwd=tmp_path)


def test_landing_admits_explicit_optimizer_provider_without_managed_installation(
    monkeypatch,
):
    from molt import wasm_optimizer_identity

    executable = shutil.which("git")
    assert executable is not None
    monkeypatch.setattr(
        wasm_optimizer_identity, "managed_wasm_opt", lambda **kwargs: None
    )
    policy = proof_plan.ToolchainPolicy(
        "optimizer",
        {
            "executable": "wasm-opt",
            "projection": "binaryen",
            "compiler_tool_selector": "wasm-opt",
            "version_args": ["--version"],
            "version_pattern": "^git version ",
        },
    )
    environment = dict(os.environ, MOLT_WASM_OPT=executable)
    admitted = proof_plan.admit_toolchains(
        (policy,),
        ("optimizer",),
        python_executable=None,
        environ=environment,
        root=proof_plan.ROOT,
        defer_absent=True,
    )
    assert admitted.absent == ()
    assert admitted.fingerprints["optimizer"]["path"] == str(
        Path(executable).absolute()
    )


def test_optimizer_policy_accepts_only_canonical_pinned_binaryen_banners():
    from molt.binaryen_identity import parse_binaryen_version_output

    policy = next(p for p in PLAN.toolchain_policies if p.name == "wasm-opt")
    pattern = str(policy.data["version_pattern"])
    for banner in ("wasm-opt version 133", "wasm-opt version 133 (version_133)"):
        assert parse_binaryen_version_output(banner)[0] == policy.data["setup_value"]
        assert re.fullmatch(pattern, banner)
    for banner in (
        "wasm-opt version 132",
        "wasm-opt version 133 (version_132)",
        "wasm-opt version 133 local",
        "wasm-opt version 133 ",
    ):
        assert re.fullmatch(pattern, banner) is None


@pytest.mark.parametrize("consumer", ["projection", "compiler-selector", "admission"])
def test_missing_managed_llvm_refuses_at_proof_admission_boundary(
    tmp_path, monkeypatch, consumer
):
    from molt import llvm_toolchain

    prefix = tmp_path / "absent-managed-sdk"
    monkeypatch.setattr(
        llvm_toolchain, "managed_llvm_prefix", lambda *_args, **_kwargs: prefix
    )
    policy = next(item for item in PLAN.toolchain_policies if item.name == "llvm-sdk")
    environment = {"PATH": str(tmp_path)}
    with pytest.raises(ValueError, match="tools.bootstrap_llvm") as caught:
        if consumer == "projection":
            proof_plan.project_toolchains(
                (policy,), ("llvm-sdk",), environ=environment, root=policy.root
            )
        elif consumer == "compiler-selector":
            proof_plan.compiler_tool_path(policy, environment=environment, cwd=tmp_path)
        else:
            proof_plan.admit_toolchains(
                PLAN.toolchain_policies,
                ("llvm-sdk",),
                python_executable=None,
                environ=environment,
                root=policy.root,
            )
    assert isinstance(
        caught.value.__cause__, llvm_toolchain.LlvmManagedToolchainMissingError
    )
    assert caught.value.__cause__.prefix == prefix
    assert str(prefix) in str(caught.value)
    assert not prefix.exists()


def test_missing_managed_llvm_leaves_selection_only_clang_to_the_host_image(
    tmp_path, monkeypatch
):
    # hosted-clang reuses a verified SDK when one is installed and otherwise
    # admits the host image's clang; a missing managed SDK is not a refusal.
    from molt import llvm_toolchain

    prefix = tmp_path / "absent-managed-sdk"
    monkeypatch.setattr(
        llvm_toolchain, "managed_llvm_prefix", lambda *_args, **_kwargs: prefix
    )
    policies = {item.name: item for item in PLAN.toolchain_policies}
    hosted = policies["hosted-clang"]
    projection = proof_plan.project_toolchains(
        (hosted,), ("hosted-clang",), environ={"PATH": str(tmp_path)}, root=hosted.root
    )
    assert projection.delta == {}
    assert projection.unavailable == ("hosted-clang",)
    assert any("tools.bootstrap_llvm" in item for item in projection.missing)
    # The pinned SDK consumer beside it still refuses.
    with pytest.raises(ValueError, match="LLVM SDK selection refused"):
        proof_plan.project_toolchains(
            (hosted, policies["llvm-sdk"]),
            ("hosted-clang", "llvm-sdk"),
            environ={"PATH": str(tmp_path)},
            root=hosted.root,
        )


def test_sdk_compiler_selector_uses_requested_working_directory(tmp_path, monkeypatch):
    from molt import llvm_toolchain
    from types import SimpleNamespace

    policy = next(item for item in PLAN.toolchain_policies if item.name == "llvm-sdk")
    # A landing controller's own tree is not the candidate that pins the SDK.
    candidate = tmp_path / "candidate"
    policy = replace(policy, root=candidate)
    requested = tmp_path / "requested-cwd"
    env = {"LLVM_CONFIG_PATH": "external/llvm-config"}
    calls = []

    def discover(root, *, environ, cwd):
        calls.append((root, environ, cwd))
        return SimpleNamespace(llvm_config=cwd / environ["LLVM_CONFIG_PATH"])

    monkeypatch.setattr(llvm_toolchain, "discover_llvm_toolchain", discover)
    assert (
        proof_plan.compiler_tool_path(policy, environment=env, cwd=requested)
        == requested / "external/llvm-config"
    )
    assert calls == [(candidate, env, requested)]


def test_shard_jobs_enforce_their_declared_budget() -> None:
    def with_budget(**changes: int) -> list[str]:
        families = tuple(
            replace(family, data={**family.data, **changes})
            if family.name == "nightly_differential"
            else family
            for family in PLAN.scheduled_families
        )
        return replace(PLAN, scheduled_families=families).validate()

    assert not [error for error in PLAN.validate() if "shard" in error]
    assert (
        "nightly_differential: shard job omits 'timeout-minutes: 181'"
        in with_budget(shard_timeout_minutes=181)
    )
    budget_error = (
        "nightly_differential: shard_timeout_minutes and shard_overhead_seconds "
        "must leave a positive shard deadline"
    )
    assert budget_error in with_budget(shard_overhead_seconds=180 * 60)
    assert budget_error in with_budget(shard_overhead_seconds=0)


# Selected developer admission shares the real dependency/probe authority.
def _admission_fingerprint(version="ok"):
    return {
        "version": version,
        "launcher_sha256": "a" * 64,
        "executable_sha256": "b" * 64,
    }


def test_selected_toolchains_aggregate_raising_missing_mismatch_and_blocked(
    monkeypatch,
):
    policies = tuple(
        proof_plan.ToolchainPolicy(
            name,
            {
                "executable": name,
                "version_pattern": "^ok$",
                "dependencies": ["missing"] if name == "dependent" else [],
                "setup_command": "prepare-" + name,
            },
        )
        for name in ("raises", "missing", "wrong", "dependent")
    )
    calls = []

    def probe(policy, *, environment, python_executable):
        calls.append(policy.name)
        if policy.name == "raises":
            failure = OSError("independent injected probe failure")
            failure.add_note("selected runtime archive is outside admitted custody")
            raise failure
        if policy.name == "missing":
            return None
        if policy.name == "dependent":
            pytest.fail("blocked dependent must not execute its probe")
        return _admission_fingerprint("old")

    monkeypatch.setattr(proof_plan, "_version_fingerprint", probe)
    with pytest.raises(ValueError) as caught:
        proof_plan.toolchain_fingerprints(
            policies,
            tuple(p.name for p in policies),
            owners={p.name: ("local.example.0",) for p in policies},
            environment=os.environ,
            python_executable=Path(sys.executable),
        )
    message = str(caught.value)
    for expected in (
        "raises",
        "OSError",
        "independent injected",
        "selected runtime archive is outside admitted custody",
        "missing",
        "wrong",
        "old",
        "dependent",
        "blocked",
        "local.example.0",
    ):
        assert expected in message
    for policy in policies:
        assert "prepare-" + policy.name in message
    assert set(calls) == {"raises", "missing", "wrong"}


def test_absent_projected_sdk_defers_only_the_missing_root_without_probing_dependents(
    tmp_path, monkeypatch
):
    from molt import llvm_toolchain

    policies = (
        proof_plan.ToolchainPolicy(
            "sdk",
            {
                "executable": "sdk-compiler",
                "projection": "wasi-sdk",
                "version_args": ["--version"],
                "version_pattern": ".*",
            },
            tmp_path,
        ),
        proof_plan.ToolchainPolicy(
            "consumer",
            {
                "executable": "consumer",
                "dependencies": ["sdk"],
                "version_args": ["--version"],
                "version_pattern": ".*",
            },
            tmp_path,
        ),
    )
    monkeypatch.setattr(
        llvm_toolchain, "selected_wasi_sdk_installation", lambda *args, **kwargs: None
    )
    monkeypatch.setattr(
        proof_plan,
        "_version_fingerprint",
        lambda *args, **kwargs: pytest.fail(
            "unavailable SDK or its blocked dependent was probed"
        ),
    )
    projected = proof_plan.project_toolchains(
        policies, ("sdk",), environ=os.environ, root=tmp_path
    )
    assert projected.unavailable == ("sdk",)
    admitted = proof_plan.admit_toolchains(
        policies,
        ("consumer",),
        python_executable=None,
        environ=os.environ,
        root=tmp_path,
        defer_absent=True,
    )
    assert admitted.absent == ("sdk",)
    assert admitted.fingerprints == {}


@pytest.mark.parametrize(
    "changed",
    [
        "src/molt/target_python.py",
        "src/molt/target_python_policy.py",
        "src/molt/_python_release_generated.py",
    ],
)
def test_target_release_changes_select_extension_identity_consumers(changed):
    from tools import molt_dev_policy

    gates, _ = molt_dev_policy.GateConfig.load(PLAN.path).select([changed])
    selected = {
        arg
        for gate in gates
        for arg in (
            shlex.split(gate.command) if isinstance(gate.command, str) else gate.command
        )
        if arg.startswith("tests/")
    }
    assert {
        "tests/cli/test_source_extension_set_registry.py",
        "tests/cli/test_source_extension_producer.py",
    } <= selected


def test_runtime_wasm_fixture_change_keeps_its_complete_custody_owner():
    from tools import molt_dev_policy

    gates, matched = molt_dev_policy.GateConfig.load(PLAN.path).select(
        ["tests/cli/test_runtime_wasm_single_compile.py"]
    )
    names = {rule.name for rule in matched}
    assert "runtime-cargo-input-custody" in names
    assert "frontend-ir-assembly" not in names
    requests = [
        gate
        for gate in gates
        if isinstance(gate.command, tuple)
        and "tests/cli/test_runtime_wasm_single_compile.py" in gate.command
    ]
    # The rule retains its declared not-slow scope; the changed file's direct
    # graph request separately supplies the full fail-fast presubmit scope.
    (owner,) = [gate for gate in requests if "--maxfail=1" not in gate.command]
    assert owner.command[owner.command.index("-m", 3) + 1] == "not slow"
    assert "cargo" in PLAN.toolchain_closure(owner.toolchains)
    (direct,) = [gate for gate in requests if "--maxfail=1" in gate.command]
    assert "-m" not in direct.command[3:]
    assert "cargo" in PLAN.toolchain_closure(direct.toolchains)


def test_postsubmit_executes_named_cases_once() -> None:
    from tools import molt_dev_policy
    from tools.test_dependency_graph import LandingMode

    config = molt_dev_policy.GateConfig.load(PLAN.path)
    path = "tests/cli/test_cli_import_collection.py"
    node = (
        f"{path}::test_native_callable_publication_augments_existing_source_init_once"
    )
    postsubmit, _ = config.select([path], mode=LandingMode.POSTSUBMIT)
    (whole_file,) = [
        gate
        for gate in postsubmit
        if isinstance(gate.command, tuple)
        and path in gate.command
        and "-k" not in gate.command
    ]
    assert f"--molt-skip-selection={node}" in whole_file.command
    (focused,) = [gate for gate in postsubmit if node in gate.command]
    assert focused.collection_command is not None and node in focused.collection_command

    presubmit, _ = config.select([path], mode=LandingMode.PRESUBMIT)
    assert any(
        path in gate.command and "--skip-slow" in gate.command for gate in presubmit
    )
    assert all(
        f"--molt-skip-selection={node}" not in gate.command for gate in presubmit
    )
    assert any(node in gate.command for gate in presubmit)


def test_frontend_producer_keeps_runtime_routing_and_assembly_consumers():
    from tools import molt_dev_policy

    gates, matched = molt_dev_policy.GateConfig.load(PLAN.path).select(
        ["src/molt/cli/backend_pipeline.py"]
    )
    assert "frontend-ir-assembly" in {rule.name for rule in matched}
    selected = {
        arg
        for gate in gates
        for arg in (
            shlex.split(gate.command) if isinstance(gate.command, str) else gate.command
        )
    }
    assert {
        "tests/cli/test_function_records.py",
        "tests/cli/test_runtime_import_scan_custody.py",
        "tests/cli/test_source_record_store.py",
        "tests/cli/test_runtime_wasm_single_compile.py::test_app_path_default_routes_through_combined_ensure",
        "tests/cli/test_runtime_wasm_single_compile.py::test_app_path_fails_closed_when_combined_authority_is_absent",
        "tests/cli/test_runtime_wasm_single_compile.py::test_app_path_freestanding_also_requires_atomic_pair",
        "tests/tools/test_check_ir_structure.py::test_source_runner_real_frontend_to_strict_verifier",
        "tests/test_gpu_kernel_compiled.py",
    } <= selected


@pytest.mark.parametrize("producer", [False, True], ids=["fixture", "producer"])
def test_benchmark_fixture_and_producer_have_distinct_proof_obligations(producer):
    from tools import molt_dev_policy

    path = (
        "tools/native_link_benchmark.py"
        if producer
        else "tests/tools/test_native_link_benchmark.py"
    )
    gates, matched = molt_dev_policy.GateConfig.load(PLAN.path).select([path])
    names = {rule.name for rule in matched}
    selected = {
        arg
        for gate in gates
        if isinstance(gate.command, tuple)
        for arg in gate.command
        if arg.startswith("tests/")
    }
    assert "tests/tools/test_native_link_benchmark.py" in selected
    extension_rules = {"source-extension-package-sets", "source-extension-proof-policy"}
    if producer:
        assert extension_rules <= names
        assert {
            "tests/cli/test_source_extension_producer.py",
            "tests/cli/test_source_extension_invocation.py",
            "tests/cli/test_source_extension_compiler_inputs.py",
            "tests/cli/test_source_extension_link_inputs.py",
            "tests/tools/test_source_extension_proof_family.py",
            "tests/tools/test_target_derived_toolchains.py",
            "tests/tools/test_proof_queue.py",
        } <= selected
    else:
        # The dependency graph selects an edited test file itself; no rule
        # restates that, and no producer's proof boundary joins it.
        assert not extension_rules & names
        assert selected == {
            "tests/tools/test_native_link_benchmark.py",
            "tests/tools/test_import_file.py",
        }


@pytest.mark.parametrize(
    "path",
    [
        "src/molt/cli/native_toolchain_transfer.py",
        "tools/nightly_runtime_bundle.py",
        "tests/cli/test_native_toolchain_transfer.py",
        "tests/tools/test_nightly_runtime_bundle.py",
        "tests/cli/native_toolchain_test_support.py",
    ],
)
def test_native_transfer_leaves_keep_consumers_without_ci_topology(path):
    from tools import molt_dev_policy

    # This is the complete transitive consumer obligation, owned by postsubmit.
    # Presubmit's first-hop boundary has its own fixed-graph selection oracle.
    gates, matched = molt_dev_policy.GateConfig.load(PLAN.path).select(
        [path], mode=molt_dev_policy.LandingMode.POSTSUBMIT
    )
    names = {rule.name for rule in matched}
    assert "native-toolchain-transfer" in names
    assert "ci-wiring" not in names
    selected = {
        arg
        for gate in gates
        if isinstance(gate.command, tuple)
        for arg in gate.command
        if arg.startswith("tests/")
    }
    owners = {
        "tests/cli/test_native_toolchain_transfer.py",
        "tests/tools/test_nightly_runtime_bundle.py",
        "tests/tools/test_nightly_prepare.py",
        "tests/tools/test_import_file.py",
    }
    # The dependency graph adds the tests that read each source; a test or
    # helper edit adds only tests that name it. These known readers must run;
    # a new reader is the graph's fact, not this test's.
    readers = {
        "tools/nightly_runtime_bundle.py": {
            "tests/test_proof_plan.py",
            "tests/tools/test_cpython_regrtest_sharding.py",
            "tests/tools/test_nightly_profile_feedback.py",
            "tests/tools/test_nightly_shard_profile.py",
            "tests/tools/test_nightly_sharding.py",
        },
        "tests/cli/native_toolchain_test_support.py": {"tests/test_proof_plan.py"},
    }
    # Nothing outside the rule's owners and the graph's readers runs.
    graph = molt_dev_policy.GateConfig.load(PLAN.path).graph_selection(
        [path], mode=molt_dev_policy.LandingMode.POSTSUBMIT
    )
    assert owners | readers.get(path, set()) <= selected <= owners | set(graph.run)
    if path == "src/molt/cli/native_toolchain_transfer.py":
        # Its importers span the CLI, release and proof tooling; all must run.
        assert {
            "tests/cli/test_installed_compiler.py",
            "tests/cli/test_compiler_identity.py",
            "tests/test_ci_workflow_topology.py",
            "tests/tools/test_release_installed_distribution.py",
        } <= selected


@pytest.mark.parametrize(
    "path",
    [
        "src/molt/cli/runtime_native_generation.py",
        "src/molt/cli/native_link_manifest.py",
        "src/molt/cli/backend_binary.py",
        "src/molt/cli/backend_generation.py",
        "src/molt/cli/runtime_fingerprints.py",
        "src/molt/cli/static_archive_identity.py",
        "src/molt/cli/cache_fingerprints.py",
        "src/molt/cli/runtime_build_identity.py",
        "src/molt/cli/cargo_environment_inputs.py",
        "src/molt/cli/runtime_identity_schema.py",
        "src/molt/cli/product_store.py",
        "src/molt/artifact_publication.py",
        "src/molt/exact_json.py",
        "src/molt/ustar.py",
        "tests/cli/backend_generation_test_support.py",
        "tests/runtime_build_identity_helper.py",
    ],
)
def test_native_transfer_shared_authorities_reach_transport_receivers(path):
    from tools import molt_dev_policy

    gates, matched = molt_dev_policy.GateConfig.load(PLAN.path).select([path])
    assert "native-toolchain-transfer" in {rule.name for rule in matched}
    selected = {
        arg for gate in gates if isinstance(gate.command, tuple) for arg in gate.command
    }
    assert {
        "tests/cli/test_native_toolchain_transfer.py",
        "tests/tools/test_nightly_runtime_bundle.py",
        "tests/tools/test_nightly_prepare.py",
    } <= selected


@pytest.mark.parametrize(
    "path",
    [
        ".github/workflows/ci.yml",
        "pyproject.toml",
        "config/ci_resource_policy.toml",
        "tools/nightly_prepare.py",
        "tests/tools/test_nightly_prepare.py",
    ],
)
def test_shared_ci_and_nightly_orchestration_keep_transfer_union(path):
    from tools import molt_dev_policy

    gates, matched = molt_dev_policy.GateConfig.load(PLAN.path).select([path])
    assert "ci-wiring" in {rule.name for rule in matched}
    selected = {
        arg for gate in gates if isinstance(gate.command, tuple) for arg in gate.command
    }
    assert {
        "tests/test_ci_workflow_topology.py",
        "tests/test_proof_plan.py",
        "tests/cli/test_native_toolchain_transfer.py",
        "tests/tools/test_nightly_runtime_bundle.py",
        "tests/tools/test_nightly_prepare.py",
    } <= selected


def test_canonical_target_python_catalog_is_stdlib_only():
    # Staged-source projection has neither site packages nor ambient imports.
    # Exercise the real authority; a constant-only catalog fixture hides eager
    # dependencies that break generation from the index.
    source = proof_plan.ROOT / "src/molt/target_python_policy.py"
    result = run_guarded_test_process(
        [
            sys.executable,
            "-I",
            "-S",
            "-B",
            "-c",
            "import json,runpy,sys; "
            "catalog=runpy.run_path(sys.argv[1]); "
            "assert not any(n=='packaging' or n.startswith('packaging.') for n in sys.modules); "
            "print(json.dumps(catalog['SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS']))",
            str(source),
        ],
        capture_output=True,
        text=True,
        timeout=5,
    )
    assert result.returncode == 0, result.stderr
    from molt.target_python_policy import SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS

    assert tuple(json.loads(result.stdout)) == SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS


@pytest.mark.parametrize("catalog", [("3.12", "3.15"), ("3.0", "4.0")])
def test_selected_target_python_family_uses_canonical_catalog(
    monkeypatch, tmp_path, catalog
):
    from molt import target_python_policy

    source = tmp_path / "src/molt/target_python_policy.py"
    source.parent.mkdir(parents=True)
    source.write_text(
        f"REQUIRED_TARGET_PYTHON_SHORT_VERSIONS = {catalog!r}\n", encoding="utf-8"
    )
    driver_catalog = target_python_policy.SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS
    driver_path = list(sys.path)
    policies = proof_plan.load_toolchain_policies(
        {
            "toolchain_policy": [
                {"name": "uv", "executable": "uv"},
                {"name": "target-pythons", "python_versions": "required-targets"},
                {
                    "name": "unrelated",
                    "node_package": "missing",
                    "package_lock": "missing/lock",
                },
            ]
        },
        root=tmp_path,
        names=("target-pythons",),
    )
    assert set(proof_plan.toolchain_closure(policies, ("target-pythons",))) == {
        "uv",
        *(f"target-pythons.{version}" for version in catalog),
    }
    for policy in policies:
        if policy.name.startswith("target-pythons."):
            minor = policy.name.removeprefix("target-pythons.")
            assert policy.data["content_path_command"][5] == minor
            assert policy.python_identity_role == "runtime"
            assert policy.data["python_version"] == minor
            assert policy.data["content_path_command"][7:11] == ["-B", "-I", "-S", "-c"]
            assert "--no-python-downloads" in policy.data["content_path_command"]
            assert policy.data["setup_command"] == "uv python install " + minor
            assert policy.root == tmp_path
    assert target_python_policy.SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS is driver_catalog
    assert sys.modules["molt.target_python_policy"] is target_python_policy
    assert sys.path == driver_path
    # A selected package may redirect its module search path. The child must
    # reject the foreign origin, even when it exports a well-formed catalog.
    (source.parent / "__init__.py").write_text(
        f"__path__ = [{str(Path(target_python_policy.__file__).parent)!r}]\n",
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="policy origin mismatch"):
        proof_plan._selected_target_python_versions(tmp_path)
    assert target_python_policy.SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS is driver_catalog
    assert sys.modules["molt.target_python_policy"] is target_python_policy
    assert sys.path == driver_path


def test_selected_dependency_chain_has_linear_fact_traversal(monkeypatch):
    # Count visits to declared edges, rather than timing threads or assuming a
    # particular traversal implementation. Transitive expansion per image fails
    # this bound while all downstream failures must still remain visible.
    edge_visits = 0

    class Edges(list):
        def __iter__(self):
            nonlocal edge_visits
            edge_visits += len(self)
            return super().__iter__()

    size = 128
    policies = tuple(
        proof_plan.ToolchainPolicy(
            f"image-{index}",
            {
                "executable": f"image-{index}",
                "version_pattern": "^ok$",
                "dependencies": Edges([f"image-{index - 1}"] if index else []),
            },
        )
        for index in range(size)
    )
    probed = []

    def probe(policy, *, environment, python_executable):
        probed.append(policy.name)
        return None

    monkeypatch.setattr(proof_plan, "_version_fingerprint", probe)
    with pytest.raises(ValueError) as caught:
        proof_plan.toolchain_fingerprints(
            policies,
            (f"image-{size - 1}",),
            environment=os.environ,
            python_executable=Path(sys.executable),
        )
    assert probed == ["image-0"]
    message = str(caught.value)
    assert all(f"image-{index}: blocked" in message for index in range(1, size))
    assert "image-0: executable" in message
    assert edge_visits <= 8 * size


def test_selected_executable_group_dependencies_admit_before_consumers(monkeypatch):
    policies = tuple(
        proof_plan.ToolchainPolicy(name, data)
        for name, data in (
            ("root", {"executable": "root", "version_pattern": "^ok$"}),
            ("group", {"members": ["root", "nested"]}),
            ("nested", {"members": ["second"]}),
            ("second", {"executable": "second", "version_pattern": "^ok$"}),
            (
                "consumer",
                {
                    "executable": "consumer",
                    "version_pattern": "^ok$",
                    "dependencies": ["group"],
                },
            ),
        )
    )
    probed = []

    def probe(policy, *, environment, python_executable):
        if policy.name == "consumer":
            assert set(probed) == {"root", "second"}
        probed.append(policy.name)
        return _admission_fingerprint()

    monkeypatch.setattr(proof_plan, "_version_fingerprint", probe)
    assert set(
        proof_plan.toolchain_fingerprints(
            policies,
            ("consumer",),
            environment=os.environ,
            python_executable=Path(sys.executable),
        )
    ) == {
        "root",
        "second",
        "consumer",
    }


def test_selected_node_package_version_is_derived_from_lock(tmp_path):
    import json

    lock = tmp_path / "parser/package-lock.json"
    lock.parent.mkdir()
    lock.write_text(
        json.dumps({"packages": {"node_modules/parser": {"version": "9.7.1"}}}),
        encoding="utf-8",
    )
    policies = proof_plan.load_toolchain_policies(
        {
            "toolchain_policy": [
                {"name": "node", "executable": "node"},
                {
                    "name": "parser",
                    "node_package": "parser",
                    "package_lock": "parser/package-lock.json",
                    "dependencies": ["node"],
                },
            ]
        },
        root=tmp_path,
        names=("parser",),
    )
    parser = next(p for p in policies if p.name == "parser")
    assert parser.data["version_pattern"] == r"^9\.7\.1$"
    assert parser.data["setup_value"] == "9.7.1"
    assert parser.root == tmp_path
    assert set(proof_plan.toolchain_closure(policies, ("parser",))) == {
        "parser",
        "node",
    }


def test_python_policy_derives_its_contract_from_the_version_file(tmp_path):
    (tmp_path / ".python-version").write_text("3.12.99\n", encoding="utf-8")
    row = {
        "name": "python",
        "executable": "{python}",
        "version_args": ["--version"],
        "version_file": ".python-version",
        "setup_evidence": ["ci.yml::provision"],
    }
    (policy,) = proof_plan.load_toolchain_policies(
        {"toolchain_policy": [row]}, root=tmp_path
    )
    assert policy.data["version_pattern"] == r"^Python 3\.12\.99$"
    assert policy.data["setup_value"] == "3.12.99"
    assert policy.data["setup_evidence"] == [
        ".python-version::3.12.99",
        "ci.yml::provision",
    ]
    assert "version_file" not in policy.data
    assert re.fullmatch(policy.data["version_pattern"], "Python 3.12.99")
    assert not re.fullmatch(policy.data["version_pattern"], "Python 3.12.9")

    with pytest.raises(ValueError, match="version_file derives"):
        proof_plan.load_toolchain_policies(
            {"toolchain_policy": [{**row, "setup_value": "3.12.99"}]}, root=tmp_path
        )
    (tmp_path / ".python-version").write_text("3.12\n", encoding="utf-8")
    with pytest.raises(ValueError, match="one X.Y.Z version"):
        proof_plan.load_toolchain_policies({"toolchain_policy": [row]}, root=tmp_path)


def test_repository_python_policy_is_the_python_version_file():
    pinned = (proof_plan.ROOT / ".python-version").read_text(encoding="utf-8").strip()
    (policy,) = proof_plan.load_toolchain_policies(
        tomllib.loads((proof_plan.ROOT / "tools/proof_plan.toml").read_text("utf-8")),
        names=("python",),
    )
    assert policy.data["setup_value"] == pinned
    raw = tomllib.loads((proof_plan.ROOT / "tools/proof_plan.toml").read_text("utf-8"))
    (block,) = [row for row in raw["toolchain_policy"] if row["name"] == "python"]
    assert {"version_pattern", "setup_value"}.isdisjoint(block)


def test_locked_node_package_admission_reports_real_node_missing_and_version_mismatch(
    tmp_path,
):
    if shutil.which("node") is None:
        pytest.skip("actual Node package admission requires a local Node interpreter")
    root = tmp_path / "parser"
    root.mkdir()
    lock = root / "package-lock.json"
    lock.write_text(
        json.dumps(
            {
                "packages": {
                    "node_modules/missing": {"version": "1.0.0"},
                    "node_modules/mismatch": {"version": "1.0.0"},
                }
            }
        ),
        encoding="utf-8",
    )

    def install(name, version):
        package = root / "node_modules" / name
        package.mkdir(parents=True, exist_ok=True)
        (package / "package.json").write_text(
            json.dumps({"name": name, "version": version, "main": "index.js"}),
            encoding="utf-8",
        )
        (package / "index.js").write_text("module.exports = {};\n", encoding="utf-8")

    install("mismatch", "2.0.0")
    policies = proof_plan.load_toolchain_policies(
        {
            "toolchain_policy": [
                {
                    "name": "node",
                    "executable": "node",
                    "version_args": ["--version"],
                    "version_pattern": r"^v[0-9]+\.",
                },
                *(
                    {
                        "name": name,
                        "node_package": name,
                        "package_lock": "parser/package-lock.json",
                        "dependencies": ["node"],
                        "setup_command": "prepare-" + name,
                    }
                    for name in ("missing", "mismatch")
                ),
            ]
        },
        root=tmp_path,
        names=("missing", "mismatch"),
    )
    with pytest.raises(ValueError) as first:
        proof_plan.toolchain_fingerprints(
            policies,
            ("missing", "mismatch"),
            environment=os.environ,
            python_executable=Path(sys.executable),
        )
    assert "missing:" in str(first.value)
    assert "mismatch:" in str(first.value)
    assert "2.0.0" in str(first.value)
    install("missing", "1.0.0")
    with pytest.raises(ValueError) as second:
        proof_plan.toolchain_fingerprints(
            policies,
            ("missing", "mismatch"),
            environment=os.environ,
            python_executable=Path(sys.executable),
        )
    assert "missing:" not in str(second.value)
    assert "mismatch:" in str(second.value)
    install("mismatch", "1.0.0")
    identities = proof_plan.toolchain_fingerprints(
        policies,
        ("missing", "mismatch"),
        environment=os.environ,
        python_executable=Path(sys.executable),
    )
    assert set(identities) == {"node", "missing", "mismatch"}
    assert (
        identities["missing"]["version"] == identities["mismatch"]["version"] == "1.0.0"
    )
    assert Path(identities["missing"]["content_path"]).is_relative_to(root)


@pytest.mark.parametrize("spelling", ["relative", "absolute-with-parent"])
def test_selected_runtime_relative_entrypoint_uses_declared_probe_cwd(
    tmp_path, monkeypatch, spelling
):
    keep_probe_commands_as_written(monkeypatch)
    from tests.tools.test_tool_identity_reuse import selected_runtime_fixture

    fixture = selected_runtime_fixture(tmp_path, monkeypatch)
    selected = fixture.selected[0]
    if os.name != "nt":
        assert selected.is_symlink(), "the POSIX cell must exercise a real venv symlink"
    probe_directory = tmp_path / "probe-cwd"
    probe_directory.mkdir()
    assert probe_directory != Path.cwd()
    relative = os.path.relpath(selected, probe_directory)
    emitted = relative if spelling == "relative" else str(probe_directory / relative)
    policy = replace(
        fixture.policy,
        root=tmp_path,
        data={**fixture.policy.data, "probe_cwd": "probe-cwd"},
    )
    original_run = toolchain_probe.subprocess.run
    launches = []

    def run(command, **kwargs):
        assert kwargs["cwd"] == probe_directory
        if list(command) == policy.data["content_path_command"]:
            return subprocess.CompletedProcess(command, 0, emitted + "\n", "")
        launches.append(list(command))
        return original_run(command, **kwargs)

    install_module_view(monkeypatch, "subprocess", subprocess, toolchain_probe, run=run)
    monkeypatch.setattr(
        proof_plan,
        "find_executable",
        lambda _command, *, environment, cwd=None: Path(str(fixture.uv)),
    )
    identity = proof_plan._version_fingerprint(
        policy, environment=os.environ, python_executable=Path(sys.executable)
    )
    proof_plan.validate_selected_python_fingerprint(policy, identity)
    assert launches == [[str(selected), "--version"]]
    assert identity["content_path"] == str(selected)
    assert identity["python_runtime"]["launch_argv"] == [
        str(selected),
        "-B",
        "-I",
        "-S",
    ]
    assert (
        identity["executable_sha256"]
        == hashlib.sha256(selected.read_bytes()).hexdigest()
    )
    assert identity["launcher_path"] == str(fixture.uv.resolve())


@pytest.mark.skipif(
    os.name != "posix",
    reason="POSIX symbolic-directory parent traversal; ordinary aliases run on every host",
)
def test_selected_runtime_rejects_alias_normalization_that_changes_physical_image(
    tmp_path, monkeypatch
):
    probe_directory = tmp_path / "probe-cwd"
    probe_directory.mkdir()
    physical_directory = tmp_path / "physical"
    child = physical_directory / "child"
    child.mkdir(parents=True)
    physical_image = physical_directory / "python"
    physical_image.write_bytes(b"resolver-selected image")
    canonical_alias = probe_directory / "python"
    canonical_alias.write_bytes(b"different image after lexical normalization")
    (probe_directory / "linked-directory").symlink_to(child, target_is_directory=True)
    emitted = "linked-directory/../python"
    # Ask the filesystem itself which image this spelling selects, independently
    # of the path decoder or the lexical normalization being tested.
    assert (probe_directory / emitted).read_bytes() == b"resolver-selected image"
    assert canonical_alias.read_bytes() != physical_image.read_bytes()
    assert (
        toolchain_probe.resolve_single_file_path(emitted, probe_cwd=probe_directory)
        == physical_image
    )
    command = [sys.executable, "-B", "-I", "-S", "-c", f"print({emitted!r})"]
    policy = proof_plan.ToolchainPolicy(
        "selected-runtime",
        {
            "executable": sys.executable,
            "version_args": ["--version"],
            "version_pattern": r"^Python ",
            "python_identity_role": "runtime",
            "probe_cwd": "probe-cwd",
            "content_path_command": command,
        },
        tmp_path,
    )
    original_run = toolchain_probe.subprocess.run
    calls = []

    def run(argv, **kwargs):
        calls.append(list(argv))
        assert list(argv) == command and kwargs["cwd"] == probe_directory
        return original_run(argv, **kwargs)

    install_module_view(monkeypatch, "subprocess", subprocess, toolchain_probe, run=run)
    monkeypatch.setattr(
        proof_plan,
        "capture_selected_python_runtime",
        lambda *_args, **_kwargs: pytest.fail(
            "a different image must never be admitted"
        ),
    )
    with pytest.raises(ValueError) as caught:
        proof_plan._version_fingerprint(
            policy, environment=os.environ, python_executable=Path(sys.executable)
        )
    message = str(caught.value)
    assert "selected-runtime: content resolver failed" in message
    assert "canonical entrypoint alias selects a different physical image" in message
    assert emitted in message
    assert f"cwd={str(probe_directory)!r}" in message
    assert calls == [command]


def test_selected_runtime_fingerprint_and_receipt_bind_consumed_unicode(
    tmp_path, monkeypatch
):
    keep_probe_commands_as_written(monkeypatch)
    import copy
    from tests.tools.test_tool_identity_reuse import selected_runtime_fixture

    fixture = selected_runtime_fixture(tmp_path, monkeypatch)
    original_run = toolchain_probe.subprocess.run

    def run(command, **kwargs):
        if list(command) == fixture.policy.data["content_path_command"]:
            return subprocess.CompletedProcess(
                command, 0, str(fixture.selected[0]) + "\n", ""
            )
        return original_run(command, **kwargs)

    install_module_view(monkeypatch, "subprocess", subprocess, toolchain_probe, run=run)
    monkeypatch.setattr(
        proof_plan,
        "find_executable",
        lambda _command, *, environment, cwd=None: Path(str(fixture.uv)),
    )
    before = proof_plan._version_fingerprint(
        fixture.policy, environment=os.environ, python_executable=Path(sys.executable)
    )
    proof_plan.validate_selected_python_fingerprint(fixture.policy, before)
    assert before["path"] == str(fixture.uv)
    assert before["launcher_path"] == str(fixture.uv.resolve())
    # The selected venv entry is a symlink on POSIX. Keep that launch spelling
    # while binding the selected executable's actual bytes on every platform.
    assert before["content_path"] == str(fixture.selected[0].absolute())
    assert (
        before["executable_sha256"]
        == hashlib.sha256(fixture.selected[0].read_bytes()).hexdigest()
    )
    library, unicode_file = fixture.installations[custody_spelling(fixture.selected[0])]
    with unicode_file.open("ab") as stream:
        stream.write(b"changed database provider with unchanged process images")
    after = proof_plan._version_fingerprint(
        fixture.policy, environment=os.environ, python_executable=Path(sys.executable)
    )
    assert after["version"] == before["version"]
    assert after["launcher_sha256"] == before["launcher_sha256"]
    assert after["executable_sha256"] == before["executable_sha256"]
    assert after["python_runtime_sha256"] != before["python_runtime_sha256"]
    assert after["identity_sha256"] != before["identity_sha256"]

    command = next(item for item in PLAN.commands if item.id == "python.static.ty")
    # The fixture runtime is the harness minor, which no tier requires.
    plan = replace(PLAN, toolchain_policies=(*PLAN.toolchain_policies, fixture.policy))
    receipt_root = tmp_path / "receipts"
    receipt_root.mkdir()
    for sibling in PLAN.commands:
        if sibling.family == command.family and sibling.id != command.id:
            (receipt_root / f"{sibling.id}.json").write_text(
                json.dumps(_receipt_for(sibling, receipt_root)), encoding="utf-8"
            )
    receipt = _receipt_for(command, receipt_root)
    receipt["toolchains"][fixture.policy.name] = after
    path = receipt_root / "selected-python.json"
    path.write_text(json.dumps(receipt), encoding="utf-8")
    assert _verify_receipts(plan, [command.family], receipt_root) == []
    for missing in ("python_runtime", "python_runtime_sha256"):
        broken = copy.deepcopy(receipt)
        identity = broken["toolchains"][fixture.policy.name]
        identity.pop(missing)
        identity["identity_sha256"] = proof_plan._toolchain_fingerprint_digest(identity)
        path.write_text(json.dumps(broken), encoding="utf-8")
        assert any(
            "runtime fingerprint is invalid" in error
            for error in _verify_receipts(plan, [command.family], receipt_root)
        )


@pytest.mark.parametrize("postsubmit", [False, True])
def test_executor_charges_live_memory_and_reuses_the_whole_budget_when_alone(
    tmp_path: Path,
    postsubmit: bool,
) -> None:
    reservations: dict[str, int | None] = {}
    lock = threading.Lock()
    simultaneous = threading.Barrier(2)
    first = _synthetic_executor_command("synthetic.first")
    peer = _synthetic_executor_command("synthetic.peer")
    last = _synthetic_executor_command(
        "synthetic.last", dependencies=[first.id, peer.id]
    )
    commands = (first, peer, last)
    if postsubmit:
        # A one-worker postsubmit gate also owns the compiler child.
        commands = tuple(
            replace(command, data={**command.data, "pytest": ["t.py"]})
            for command in commands
        )
    plan = _synthetic_executor_plan(commands, limits={"resource-a": 2}, max_workers=4)
    budget = 12 * 1024**3

    def run(
        _plan: proof_plan.ProofPlan,
        command: proof_receipts.ReceiptCommand,
        _event: threading.Event | None,
        allocation: proof_executor.CommandAllocation,
    ) -> dict[str, Any]:
        with lock:
            reservations[command.id] = allocation.memory_bytes
        if command.id != last.id:
            simultaneous.wait(timeout=10)
        return _successful_synthetic_record(command)

    report = tmp_path / "receipt.json"
    assert (
        _execute_synthetic_policy_commands(
            plan,
            commands,
            report,
            run,
            granted_cpus=2,
            granted_memory_bytes=budget,
            distribute_spare_memory=postsubmit,
            _pytest_worker_bytes=lambda _command: 7 * 1024**3 // 4,
        )
        == 0
    )
    assert reservations == {
        first.id: budget // 2,
        peer.id: budget // 2,
        last.id: budget,
    }
    receipt = json.loads(report.read_text(encoding="utf-8"))
    assert sum(row["memory_slice_bytes"] for row in receipt["commands"][:2]) == budget
    assert receipt["commands"][2]["memory_slice_bytes"] == budget


def test_executor_runs_ready_pytest_beside_cargo_gates_at_their_declared_demand(
    tmp_path: Path,
) -> None:
    # 2026-12-13, molt-gate da337ef171: two Cargo gates each reserved half of
    # a 21 GiB block (peaks 4-6 GiB), and the ready pytest sessions, whose CPU
    # share asked for 60 GiB, waited 795 s for an empty block.
    gib = 1024**3
    cargo = [_synthetic_executor_command(f"synthetic.cargo-{n}") for n in (1, 2)]
    declared = _synthetic_executor_command("synthetic.tests", resource_class="py")
    tests = replace(declared, data={**declared.data, "pytest": ["t.py"]})
    plan = _synthetic_executor_plan(
        (*cargo, tests), limits={"resource-a": 2, "py": 1}, max_workers=3
    )
    running = threading.Barrier(3)
    allocations: dict[str, proof_executor.CommandAllocation] = {}

    def run(
        _plan: proof_plan.ProofPlan,
        command: proof_receipts.ReceiptCommand,
        _event: threading.Event | None,
        allocation: proof_executor.CommandAllocation,
    ) -> dict[str, object]:
        allocations[command.id] = allocation
        running.wait(timeout=10)
        return _successful_synthetic_record(command)

    assert (
        _execute_synthetic_policy_commands(
            plan,
            (*cargo, tests),
            tmp_path / "receipt.json",
            run,
            granted_cpus=24,
            granted_memory_bytes=21 * gib,
            _pytest_worker_bytes=lambda _command: 2 * gib,
            _command_memory_bytes=lambda _command: 8 * gib,
        )
        == 0
    )
    assert [allocations[c.id].memory_bytes for c in cargo] == [8 * gib, 8 * gib]
    assert allocations[tests.id].pytest_cpus == 2
    assert allocations[tests.id].memory_bytes == 4 * gib


def test_executor_gives_a_finished_gates_cpus_to_the_next_session(
    tmp_path: Path,
) -> None:
    other = _synthetic_executor_command("synthetic.comparison")
    sessions = [
        replace(command, data={**command.data, "pytest": ["t.py"]})
        for command in (
            _synthetic_executor_command("synthetic.beside", resource_class="py"),
            _synthetic_executor_command("synthetic.after", resource_class="py"),
        )
    ]
    plan = _synthetic_executor_plan(
        (other, *sessions), limits={"resource-a": 1, "py": 1}, max_workers=3
    )
    together = threading.Barrier(2)
    ended = threading.Event()
    widths: dict[str, int | None] = {}

    def run(
        _plan: proof_plan.ProofPlan,
        command: proof_receipts.ReceiptCommand,
        _event: threading.Event | None,
        allocation: proof_executor.CommandAllocation,
    ) -> dict[str, object]:
        widths[command.id] = allocation.pytest_cpus
        if command.id != sessions[1].id:
            together.wait(timeout=10)
        if command.id == other.id:
            ended.set()
        elif command.id == sessions[0].id:
            # The scheduler must see the comparison end first.
            assert ended.wait(timeout=10)
            time.sleep(0.2)
        return _successful_synthetic_record(command)

    assert (
        _execute_synthetic_policy_commands(
            plan,
            (other, *sessions),
            tmp_path / "receipt.json",
            run,
            granted_cpus=7,
            _command_cpus=lambda _command: 3,
        )
        == 0
    )
    assert widths == {other.id: None, sessions[0].id: 4, sessions[1].id: 7}


def test_executor_grants_a_pytest_command_its_demand_or_waits_for_it(
    tmp_path: Path,
) -> None:
    # 2026-12-08, molt-gate gate-028: an even split of the remaining memory
    # gave a 4-CPU pytest gate 4.83 GiB at 2.5 GiB per worker, so -n 1.
    worker = int(2.5 * 1024**3)
    budget = 5_181_656_064
    peer = _synthetic_executor_command("synthetic.peer")
    declared = _synthetic_executor_command("synthetic.wide")
    wide = replace(declared, data={**declared.data, "pytest": ["t.py"]})
    plan = _synthetic_executor_plan(
        (peer, wide), limits={"resource-a": 2}, max_workers=2
    )
    wide_started = threading.Event()
    allocations: dict[str, proof_executor.CommandAllocation] = {}

    def run(
        _plan: proof_plan.ProofPlan,
        command: proof_receipts.ReceiptCommand,
        _event: threading.Event | None,
        allocation: proof_executor.CommandAllocation,
    ) -> dict[str, object]:
        allocations[command.id] = allocation
        if command.id == wide.id:
            wide_started.set()
        else:
            assert not wide_started.wait(timeout=0.2), "wide launched beside peer"
        return _successful_synthetic_record(command)

    assert (
        _execute_synthetic_policy_commands(
            plan,
            (peer, wide),
            tmp_path / "receipt.json",
            run,
            granted_cpus=4,
            granted_memory_bytes=budget,
            _pytest_worker_bytes=lambda _command: worker,
        )
        == 0
    )
    granted = allocations[wide.id]
    assert (granted.memory_bytes, granted.pytest_cpus) == (worker, 1)
    allocations.clear()
    assert (
        _execute_synthetic_policy_commands(
            plan,
            (wide,),
            tmp_path / "refused.json",
            run,
            granted_cpus=4,
            granted_memory_bytes=worker - 1,
            _pytest_worker_bytes=lambda _command: worker,
        )
        != 0
    )
    assert not allocations
    assert "for one worker" in (tmp_path / "refused.json").read_text(encoding="utf-8")


def test_execution_memory_budget_preserves_the_parent_slice(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    gib = 1024**3
    monkeypatch.setattr(
        proof_plan.host_capacity, "_probe_memory_bytes", lambda: (64 * gib, 40 * gib)
    )
    limit = proof_plan.host_capacity.MEMORY_SLICE_ENV
    assert proof_executor.execution_memory_budget({limit: str(12 * gib)}) == 12 * gib


@pytest.mark.parametrize(
    "path,isolated",
    [
        ("deploy/browser/simd-ops-rs/src/lib.rs", True),
        ("deploy/browser/compute-engine.js", True),
        ("deploy/browser/simd-ops.wasm", True),
        ("tools/build_browser_simd.py", True),
        ("tests/e2e/test_simd_differential.py", True),
        ("rust-toolchain.toml", False),
        (".cargo/config.toml", False),
        ("src/molt/wasm_artifact.py", False),
    ],
)
def test_browser_simd_changes_have_a_standalone_source_build_proof(
    path: str, isolated: bool
) -> None:
    from tools import molt_dev_policy

    selected = _classes(path)
    assert selected["browser_simd"]
    if isolated:
        assert not selected["rust"] and not selected["llvm"]
    # Exercise the actual local receiver too: CI family selection alone did not
    # protect local pin/config changes from leaving the shipped module stale.
    config = molt_dev_policy.GateConfig.load(PLAN.path)
    rule = next(rule for rule in config.rules if rule.name == "browser-simd")
    gates, matched = _rule_only(config, rule).select([path])
    assert [row.name for row in matched] == ["browser-simd"]
    (gate,) = gates
    assert {
        "tests/tools/test_build_browser_simd.py",
        "tests/e2e/test_simd_differential.py",
        "tests/test_browser_compute_backend_semantics.py",
    } <= set(gate.command)
    commands = {
        command.id: command
        for command in PLAN.commands
        if command.family == "browser_simd"
    }
    assert set(commands) == {"browser-simd.contract", "rust.clippy.browser-simd"}
    contract = commands["browser-simd.contract"]
    assert "tests/e2e/test_simd_differential.py" in contract.argv
    assert "tests/test_browser_compute_backend_semantics.py" in contract.argv
    assert {"python", "rustc", "cargo", "node"} <= set(
        PLAN.required_toolchains(contract)
    )
    assert "wasm-ld" not in PLAN.required_toolchains(contract)


@pytest.mark.parametrize(
    "path",
    [
        "examples/edgebox/packages/edgebox-cloudflare/src/box.ts",
        "examples/edgebox/packages/edgebox-cloudflare/src/index.ts",
        "examples/edgebox/packages/edgebox-cloudflare/src/db-bridge.ts",
        "examples/edgebox/packages/edgebox-cloudflare/src/wasm.d.ts",
        "examples/edgebox/packages/edgebox-cloudflare/package-lock.json",
    ],
)
def test_edgebox_sources_select_the_actual_locked_typescript_check(path: str) -> None:
    from tools import molt_dev_policy

    config = molt_dev_policy.GateConfig.load(PLAN.path)
    rule = next(rule for rule in config.rules if rule.name == "edgebox-typescript")
    isolated = _rule_only(config, rule)
    gates, matched = isolated.select([path])
    assert [selected.name for selected in matched] == ["edgebox-typescript"]
    (gate,) = gates
    argv = shlex.split(gate.command)
    assert argv == [
        "python",
        "tools/guarded_exec.py",
        "--cwd",
        "examples/edgebox/packages/edgebox-cloudflare",
        "--timeout",
        "120",
        "--",
        "python",
        "-m",
        "molt.tool_releases",
        "run",
        "npm",
        "--",
        "run",
        "check",
    ]
    assert {"python", "node", "npm", "edgebox-typescript"} <= set(
        PLAN.toolchain_closure(gate.toolchains)
    )
    assert isolated.select(["README.md"]) == ([], [])


def test_changed_plan_entities_names_each_edit_by_section_and_entry():
    from tools.proof_plan import changed_plan_entities

    before = {
        "schema": "molt.proof-plan.v6",
        "command": [{"id": "a", "argv": ["x"]}, {"id": "b", "argv": ["y"]}],
        "rule": [{"name": "r", "globs": ["x"]}],
    }
    after = {
        "schema": "molt.proof-plan.v6",
        "command": [{"id": "a", "argv": ["changed"]}, {"id": "b", "argv": ["y"]}],
        "rule": [{"name": "r", "globs": ["x"]}, {"name": "new", "globs": ["y"]}],
        "always": ["echo"],
    }
    assert changed_plan_entities(before, after) == {
        ("command", "a"),
        ("rule", "new"),
        ("always", None),
    }
    assert changed_plan_entities(None, after) == {
        ("schema", None),
        ("command", "a"),
        ("command", "b"),
        ("rule", "r"),
        ("rule", "new"),
        ("always", None),
    }
    with pytest.raises(ValueError, match="unknown proof plan sections: stray"):
        changed_plan_entities(None, {**after, "stray": 1})
    with pytest.raises(ValueError, match="duplicate id 'a'"):
        changed_plan_entities(None, {"command": [{"id": "a"}, {"id": "a"}]})


def test_a_toolchain_claim_covers_the_policies_it_depends_on():
    from tools.proof_plan import PlanClaims, plan_claim_matches

    data = tomllib.loads(PLAN.path.read_text(encoding="utf-8"))
    errors, claims = PlanClaims(data).claims(
        {"name": "x", "plan_entities": ["toolchain_policy:edgebox-typescript"]}
    )
    assert errors == []
    assert plan_claim_matches(claims, [("toolchain_policy", "npm")])
    assert plan_claim_matches(claims, [("toolchain_policy", "node")])
    assert not plan_claim_matches(claims, [("toolchain_policy", "uv")])
    # A change to a whole section reaches every claim inside it.
    assert plan_claim_matches(claims, [("toolchain_policy", None)])
    errors, _ = PlanClaims(data).claims(
        {"name": "x", "plan_entities": ["toolchain_policy:absent", "nonsense"]}
    )
    assert errors == [
        "x: plan_entities names no entry 'toolchain_policy:absent'",
        "x: plan_entities names unknown section 'nonsense'",
    ]


def test_admission_provisions_a_selected_runtime_tool_and_refuses_offline_with_its_cause(
    tmp_path, monkeypatch
) -> None:
    """Admission itself provisions npm and its runtime node (HF-456 A-N4)
    and, offline, refuses with each provisioning failure, never a raw
    URLError, and never claims that it does not download (A-N3)."""
    import urllib
    import urllib.error
    import urllib.request

    from molt import tool_releases
    from tests.process_guard_common import install_module_view

    attempts = []

    class Offline:
        def open(self, request, timeout=None):
            attempts.append(request.full_url)
            raise urllib.error.URLError(ConnectionRefusedError(61, "refused"))

    install_module_view(
        monkeypatch,
        "urllib",
        urllib,
        tool_releases,
        request=SimpleNamespace(
            Request=urllib.request.Request, build_opener=lambda *handlers: Offline()
        ),
    )
    monkeypatch.setattr(proof_plan, "_RUNTIME_COMMANDS", {})
    environ = {"PATH": "/usr/bin", "MOLT_TARGET_ROOT": str(tmp_path / "target-root")}
    with pytest.raises(ValueError) as refused:
        proof_plan.admit_toolchains(
            PLAN.toolchain_policies,
            ("npm",),
            environ=environ,
            root=proof_plan.ROOT,
            python_executable=Path(sys.executable),
        )
    message = str(refused.value)
    node, npm = (
        tool_releases.tool_release(name, proof_plan.ROOT) for name in ("node", "npm")
    )
    assert attempts == [
        tool_releases.host_asset(node).url,
        tool_releases.host_asset(npm).url,
    ]
    assert f"node: cannot provision archive {attempts[0]}" in message, message
    assert f"npm: cannot provision archive {attempts[1]}" in message, message
    assert "admission's provisioning failed" in message
    assert "never downloads" not in message


def test_tool_release_kinds_follow_the_manifest_not_the_root(tmp_path) -> None:
    """The landing runner validates each batch in one sandbox path; a batch
    that changes the manifest must not be judged by an earlier one's
    (HF-456 v3 review A3-5)."""
    from molt import tool_releases

    root = tmp_path / "repo"
    (root / "config").mkdir(parents=True)
    manifest = root / "config" / "tool_releases.toml"
    text = (proof_plan.ROOT / "config" / "tool_releases.toml").read_text(
        encoding="utf-8"
    )
    manifest.write_text(text, encoding="utf-8")
    assert proof_plan._tool_release_kinds(root)["npm"] == "runtime-tool-release"
    without_npm = text[: text.index("[tools.npm]")]
    manifest.write_text(without_npm, encoding="utf-8")
    assert "npm" not in proof_plan._tool_release_kinds(root)

    # An in-place rewrite that keeps the size and resets the mtime is still
    # another manifest (follow-up review L-2): this one names a tool `nqm`
    # whose executable is `npm`, which the loader refuses.
    manifest.write_text(text, encoding="utf-8")
    assert proof_plan._tool_release_kinds(root)["npm"] == "runtime-tool-release"
    before = manifest.stat()
    with manifest.open("r+", encoding="utf-8") as handle:
        handle.write(text.replace("[tools.npm]", "[tools.nqm]"))
    os.utime(manifest, ns=(before.st_atime_ns, before.st_mtime_ns))
    after = manifest.stat()
    assert (after.st_ino, after.st_size, after.st_mtime_ns) == (
        before.st_ino,
        before.st_size,
        before.st_mtime_ns,
    )
    with pytest.raises(tool_releases.ToolReleaseError, match="tools.nqm"):
        proof_plan._tool_release_kinds(root)


def test_a_failed_checkout_input_never_claims_admission_does_not_download(
    monkeypatch,
) -> None:
    """A checkout input (the Acorn tree) provisions npm itself; when that
    fails, the refusal must not say the command never downloads (HF-456 v3
    review A3-1)."""
    monkeypatch.setattr(proof_plan, "_provision_tool_releases", lambda *a, **k: None)
    monkeypatch.setattr(
        proof_plan,
        "_provision_checkout_inputs",
        lambda *a, **k: "browser-acorn: cannot provision archive: offline",
    )
    monkeypatch.setattr(
        proof_plan,
        "project_toolchains",
        lambda *a, **k: proof_plan.ToolchainProjection(
            delta={}, missing=("npm: python -m molt.tool_releases provision npm",)
        ),
    )

    def refuse(*_args, **_kwargs):
        raise ValueError("npm: not admitted")

    monkeypatch.setattr(proof_plan, "toolchain_fingerprints", refuse)
    with pytest.raises(ValueError) as refused:
        proof_plan.admit_toolchains(
            PLAN.toolchain_policies,
            ("browser-acorn",),
            environ={"PATH": ""},
            root=proof_plan.ROOT,
            python_executable=Path(sys.executable),
        )
    message = str(refused.value)
    assert "browser-acorn: cannot provision archive: offline" in message
    assert "admission's provisioning failed" in message
    assert "never downloads" not in message


def test_a_long_lived_runner_verifies_again_when_a_pin_or_an_installation_moves(
    tmp_path, monkeypatch
) -> None:
    """The landing runner admits batch after batch in one process (HF-456 A-N2).

    A batch may move npm's pin or Node's, or re-provision either tree; the
    cached command must then be verified again, never served stale. The
    stand-in provisions as the real one does: it writes each attestation.
    """
    import os

    from molt import tool_releases
    from molt.dx import canonical_toolchain_root

    root = tmp_path / "repo"
    (root / "config").mkdir(parents=True)
    manifest = root / "config" / "tool_releases.toml"
    manifest.write_text(
        (proof_plan.ROOT / "config" / "tool_releases.toml").read_text(encoding="utf-8"),
        encoding="utf-8",
    )
    environ = {"PATH": "", "MOLT_TARGET_ROOT": str(tmp_path / "target-root")}
    toolchain_root = canonical_toolchain_root(
        root, environ, require_exists=False, cwd=root
    )

    def attestation(name: str) -> Path:
        release = tool_releases.tool_release(name, root)
        prefix = tool_releases.tool_prefix(toolchain_root, release)
        return prefix / tool_releases.TOOL_ATTESTATION_FILENAME

    verified = []
    retire_after_verifying = []

    def pinned(tool, repo_root, **kwargs):
        verified.append(tool)
        for name in ("npm", "node"):
            path = attestation(name)
            if not path.exists():
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("{}", encoding="utf-8")
        for name in retire_after_verifying:
            attestation(name).unlink()
        return object()

    monkeypatch.setattr(tool_releases, "pinned_command", pinned)
    monkeypatch.setattr(proof_plan, "_RUNTIME_COMMANDS", {})

    def admit():
        return proof_plan._runtime_command("npm", root, environ, root)

    def changed() -> bool:
        before = len(verified)
        command = admit()
        assert admit() is command, "an unchanged state is served from the cache"
        return len(verified) == before + 1

    # The first admission provisions; its command is keyed by what it wrote.
    assert changed()
    for name in ("node", "npm"):
        # A pin bump moves the asset digest; the version and URL move with it.
        digest = tool_releases.host_asset(tool_releases.tool_release(name, root))
        text = manifest.read_text(encoding="utf-8")
        assert text.count(digest.sha256) == 1
        replacement = "f" * 64 if digest.sha256 != "f" * 64 else "e" * 64
        manifest.write_text(text.replace(digest.sha256, replacement), encoding="utf-8")
        assert changed(), name
    for name in ("node", "npm"):
        # A re-provision publishes the same bytes as a new file; only its
        # identity (the inode) shows the swap.
        path = attestation(name)
        before = path.stat()
        staged = path.with_name("replacement.json")
        staged.write_bytes(path.read_bytes())
        os.utime(staged, ns=(before.st_atime_ns, before.st_mtime_ns))
        os.replace(staged, path)
        assert changed(), f"{name} re-provisioned"
    # A tree retired between verification and keying is not cached: the next
    # admission verifies (and provisions) again instead of serving it. A pin
    # move makes the lookup miss, so the stand-in runs and then retires.
    text = manifest.read_text(encoding="utf-8")
    assert "f" * 64 in text
    manifest.write_text(text.replace("f" * 64, "d" * 64, 1), encoding="utf-8")
    retire_after_verifying.append("node")
    before = len(verified)
    admit()
    retire_after_verifying.clear()
    admit()
    assert len(verified) == before + 2


def test_admission_provisions_an_absent_native_tool_release(tmp_path) -> None:
    from molt import tool_releases
    from tests.test_tool_releases import _runtime_root

    # Landing 25 (2026-11-07): a moved wasm-tools pin reached the repository but
    # no host had provisioned it, and admission only reported it missing.
    # Offline fixture: real pin metadata and cached archives; provisioning,
    # extraction, attestation and discovery all stay real.
    root = _runtime_root(tmp_path)
    environment = {"PATH": "", "MOLT_TARGET_ROOT": str(tmp_path / "target-root")}
    node = replace(
        {policy.name: policy for policy in PLAN.toolchain_policies}["node"], root=root
    )
    assert node.projection == "tool-release"
    assert tool_releases.discover_pinned_tool("node", root, environ=environment) is None
    unprovisioned = proof_plan.project_toolchains(
        (node,), ("node",), environ=environment, root=root
    )
    assert unprovisioned.missing == (
        "node: python3 -m molt.tool_releases provision node",
    )

    assert (
        proof_plan._provision_tool_releases(
            (node,), ("node",), root=root, environment=environment
        )
        is None
    )
    installed = tool_releases.discover_pinned_tool("node", root, environ=environment)
    assert installed is not None
    assert installed.executable.read_bytes() == b"node runtime"
    projected = proof_plan.project_toolchains(
        (node,), ("node",), environ=environment, root=root
    )
    assert projected.missing == ()
    assert projected.delta["PATH"].split(os.pathsep)[0] == str(
        installed.executable.parent
    )


@pytest.mark.parametrize("retired_installation", ["tool", "runtime"])
def test_a_runtime_tool_is_admitted_by_its_attested_installation(
    tmp_path, monkeypatch, retired_installation
) -> None:
    from molt import tool_releases
    from tests.test_tool_releases import _runtime_root

    # Owning offline fixture: real pin/host-asset metadata and cached archives.
    # Provisioning/extraction, package-tree hashing, both installation receipts,
    # discovery and proof admission's installation-key cache all remain real.
    root = _runtime_root(tmp_path)
    environment = {"PATH": "", "MOLT_TARGET_ROOT": str(tmp_path / "target-root")}
    policies = {policy.name: policy for policy in PLAN.toolchain_policies}
    npm = replace(
        policies["npm"],
        root=root,
        data={**policies["npm"].data, "version_pattern": r"^1\.2\.3$"},
    )
    assert (npm.projection, policies["node"].projection) == (
        "runtime-tool-release",
        "tool-release",
    )
    monkeypatch.setattr(proof_plan, "_RUNTIME_COMMANDS", {})
    original = tool_releases.pinned_command
    calls = []
    discovered = []

    def pinned(tool, repo_root, *, environ, cwd=None, provision=False):
        calls.append(provision)
        command = original(
            tool, repo_root, environ=environ, cwd=cwd, provision=provision
        )
        discovered.append(command)
        return command

    monkeypatch.setattr(tool_releases, "pinned_command", pinned)
    probes = []

    def probe(name, argv, **kwargs):
        probes.append(list(argv))
        return SimpleNamespace(stdout="1.2.3\n", stderr="")

    monkeypatch.setattr(proof_plan.toolchain_probe, "run_toolchain_probe", probe)
    assert (
        proof_plan._provision_tool_releases(
            (npm,), ("npm",), root=root, environment=environment
        )
        is None
    )
    identity = proof_plan._version_fingerprint(
        npm, environment=environment, python_executable=Path(sys.executable)
    )
    projected = proof_plan.project_toolchains(
        (npm,), ("npm",), environ=environment, root=root
    )
    assert calls == [True]
    (command,) = discovered
    assert command.runtime is not None
    assert projected.missing == ()
    assert probes == [[*command.argv, "--version"]]
    assert identity["version"] == "1.2.3"
    assert identity["tree_sha256"] == tool_releases.tree_sha256(
        command.tool.prefix / tool_releases.PACKAGE_DIRNAME
    )
    assert (
        identity["executable_sha256"]
        == hashlib.sha256(command.tool.executable.read_bytes()).hexdigest()
    )
    assert (
        identity["launcher_sha256"]
        == hashlib.sha256(command.runtime.executable.read_bytes()).hexdigest()
    )
    assert (
        identity["path"] == identity["launcher_path"] == str(command.runtime.executable)
    )
    assert identity["content_path"] == str(command.tool.executable)
    for installation in (command.tool, command.runtime):
        assert (installation.prefix / tool_releases.TOOL_ATTESTATION_FILENAME).is_file()

    # Retiring either installation's receipt must invalidate the cached command;
    # projection cannot adopt its executable from PATH or silently reprovision.
    retired = getattr(command, retired_installation)
    receipt = retired.prefix / tool_releases.TOOL_ATTESTATION_FILENAME
    receipt.unlink()
    assert (
        proof_plan._version_fingerprint(
            npm, environment=environment, python_executable=Path(sys.executable)
        )
        is None
    )
    projected = proof_plan.project_toolchains(
        (npm,), ("npm",), environ=environment, root=root
    )
    assert "npm: python3 -m molt.tool_releases provision npm" in projected.missing
    assert calls == [True, False, False]
    assert not receipt.exists()
    assert str(tmp_path) not in projected.delta.get("PATH", "")


def test_compiled_resource_and_wasm_files_have_complete_equipped_owners() -> None:
    resource_file = "tests/test_resource_enforcement_e2e.py"
    wasm_file = "tests/test_wasm_runtime_heavy_regressions.py"
    rows = {command.id: command for command in PLAN.commands}
    for path, expected in (
        (
            resource_file,
            {"native.integration.cli-smoke", "python.unit.compiled-contracts.macos"},
        ),
        (
            wasm_file,
            {
                "wasm.integration.host-boundaries",
                "python.unit.compiled-contracts.macos",
            },
        ),
    ):
        owners = {
            command.id
            for command in PLAN.commands
            if any(arg == path or arg.startswith(path + "::") for arg in command.argv)
        }
        assert owners == expected
        assert all(path in rows[name].argv for name in owners)
        for name in owners:
            argv = rows[name].argv
            pytest_args = argv[argv.index("pytest") + 1 :]
            assert not {"-k", "--deselect", "--ignore"} & set(pytest_args)
            if name != "python.unit.compiled-contracts.macos":
                assert "-m" not in pytest_args
            else:
                assert pytest_args == (
                    "-q",
                    "-n",
                    "auto",
                    "-m",
                    "not slow",
                    "--molt-worker-memory-gb=20.0",
                    resource_file,
                    wasm_file,
                )

    native = rows["native.integration.cli-smoke"]
    assert native.dependencies == ("native.integration.capability-manifest",)
    assert {"python", "uv", "rustc", "cargo", "ld.lld"} <= set(
        PLAN.required_toolchains(native)
    )
    wasm = rows["wasm.integration.host-boundaries"]
    assert set(wasm.dependencies) == {
        "wasm.build.backend",
        "wasm.build.host",
        "wasm.build.shared-runtime",
    }
    assert {"node", "wasm-tools", "wasi-clang", "wasm-ld"} <= set(
        PLAN.required_toolchains(wasm)
    )
    for owner in (native, wasm):
        family = next(family for family in PLAN.families if family.name == owner.family)
        assert {"pre-push", "pr", "main"} == set(owner.data["tiers"])
        assert "pre-push" in family.data["tiers"]
        assert {
            command.id
            for command in PLAN.commands
            if command.family == owner.family and "pre-push" in command.data["tiers"]
        } == {owner.id}

    host = rows["python.unit.compiled-contracts.prepare.macos"]
    resource = rows["python.unit.compiled-contracts.macos"]
    assert resource.dependencies == (host.id,)
    for command in (host, resource):
        assert command.family == "python_unit"
        assert command.data["cell"] == "macos-arm64-py312-compiled"
        assert command.data["resource_class"] == "compiler-build-resource"
        assert {"pre-push", "pr", "main"} == set(command.data["tiers"])
        assert {"rustc", "cargo"} <= set(PLAN.required_toolchains(command))
    assert host.argv == (
        "uv",
        "run",
        "--python",
        "3.12",
        "python",
        "tools/prepare_compiled_contracts.py",
        "--out",
        "proof-results/compiled-contracts/macos",
    )
    assert set(host.toolchains) == {
        "python",
        "uv",
        "rustc",
        "cargo",
        "node",
        "wasm-ld",
        "wasm-tools",
        "wasi-clang",
        "wasm-opt",
    }
    assert set(PLAN.required_toolchains(resource)) <= set(
        PLAN.required_toolchains(host)
    )
    assert proof_plan.cargo_native_units(host.data) == {"target": ["c", "c++"]}
    assert proof_plan.cargo_native_units(resource.data) == {"target": ["c", "c++"]}
    assert set(resource.toolchains) == {
        "python",
        "uv",
        "rustc",
        "cargo",
        "node",
        "wasm-ld",
        "wasm-tools",
        "wasi-clang",
        "wasm-opt",
    }
    assert host.data["timeout_seconds"] == 1200
    assert host.evidence_outputs == ("proof-results/compiled-contracts/macos",)
    assert resource.data["timeout_seconds"] == 600
    assert resource.data["pytest_worker_memory_gb"] == 20.0
    assert resource.argv[-2:] == (resource_file, wasm_file)
    policies = {policy.name: policy.max_parallel for policy in PLAN.resource_policies}
    assert policies["compiler-build-resource"] == 1
    assert policies["python-tests"] == 2
    family = next(family for family in PLAN.families if family.name == "python_unit")
    assert family.data["timeout_minutes"] == 43
    assert family.data["job_reserve_seconds"] == 60
    # Independent compiler work occupies the dedicated runner cell. Its
    # memory slice covers that cell alone; unrelated unit slots cannot divide it.
    for cell, expected in (
        ("linux-x86_64-py312-unit", 2400),
        ("macos-arm64-py312-unit", 2400),
        ("macos-arm64-py312-compiled", 1800),
    ):
        envelope = PLAN.timeout_envelope("python_unit", matrix_cell=cell)
        assert envelope.projected_makespan_seconds == expected
        assert envelope.projected_makespan_seconds + 60 <= 43 * 60
    compiled = proof_plan._topological_commands(
        PLAN, family="python_unit", matrix_cell="macos-arm64-py312-compiled"
    )
    assert {command.id for command in compiled} == {host.id, resource.id}


def test_mac_compiled_coordinate_provisions_its_exact_wasm_tools_before_admission() -> (
    None
):
    job = proof_plan._workflow_job_block(
        (PLAN.path.parent.parent / ".github/workflows/ci.yml").read_text(
            encoding="utf-8"
        ),
        "python-unit",
    )
    assert job is not None
    assert "timeout-minutes: 43" in job
    steps = job.split("      - ")
    admission = next(
        index for index, step in enumerate(steps) if "--run-family python_unit" in step
    )
    required = (
        "uses: ./.github/actions/setup-llvm",
        "uses: ./.github/actions/setup-binaryen",
        "python -m molt.tool_releases provision wasm-tools",
    )
    for requirement in required:
        matching = [
            (index, step) for index, step in enumerate(steps) if requirement in step
        ]
        assert len(matching) == 1
        index, step = matching[0]
        assert index < admission
        assert "if: matrix.cell == 'macos-arm64-py312-compiled'" in step
        if requirement.endswith("setup-llvm"):
            assert "profile: wasm" in step and 'wasi: "true"' in step
            assert "profile: full" not in step

    node_steps = [
        (index, step)
        for index, step in enumerate(steps)
        if "python -m molt.tool_releases provision node" in step
    ]
    assert len(node_steps) == 1
    index, node_step = node_steps[0]
    assert index < admission
    assert "if: contains(matrix.toolchains, 'node')" in node_step
    assert "matrix.cell ==" not in node_step
    rows = {command.id: command for command in PLAN.commands}
    for command_id in (
        "python.unit.surface-contracts",
        "python.unit.surface-contracts.macos",
    ):
        command = rows[command_id]
        assert set(command.toolchains) == {"python", "uv", "node"}
        assert "tests/test_generate_worker.py" in command.argv
        assert not command.dependencies
    for command_id in ("python.unit.surface-wasm", "python.unit.surface-wasm.macos"):
        command = rows[command_id]
        # Linked-WASM programs validate with the pinned wasm-tools; admission
        # provisions each declared pinned release on every cell, so no
        # workflow step is cell-specific for it.
        assert set(command.toolchains) == {"python", "uv", "node", "wasm-tools"}
        assert command.data["pytest_worker_memory_gb"] >= 4.0
        assert not command.dependencies


def test_compiled_preparation_directory_survives_merged_receipt_transport(
    tmp_path: Path,
) -> None:
    command = next(
        row
        for row in PLAN.commands
        if row.id == "python.unit.compiled-contracts.prepare.macos"
    )
    relative = "proof-results/compiled-contracts/macos"
    assert command.evidence_outputs == (relative,)
    producer = tmp_path / "producer"
    directory = producer / relative
    directory.mkdir(parents=True)
    source = b"print('independent preparation input')\n"
    (directory / "child-policy.py").write_bytes(source)
    (directory / "child-policy.build.json").write_text(
        '{"status":"ok","data":{"output":"native-program"}}\n', encoding="utf-8"
    )
    (directory / "host.stdout.log").write_bytes(b"")
    evidence = proof_receipts.snapshot_evidence_output(producer, relative)
    files = {item["path"]: item for item in evidence["files"]}
    assert files["child-policy.py"]["sha256"] == hashlib.sha256(source).hexdigest()
    assert files["child-policy.py"]["size"] == len(source)
    assert files["host.stdout.log"]["size"] == 0

    # Multi-path uploads retain the common root; three cell receipts remain
    # distinct after download-artifact merges their proof-receipt-* artifacts.
    downloaded = tmp_path / "proof-receipts"
    receipts = downloaded / "proof-receipts"
    receipts.mkdir(parents=True)
    cells = PLAN.family_cells("python_unit")
    assert set(cells) == {
        "linux-x86_64-py312-unit",
        "macos-arm64-py312-unit",
        "macos-arm64-py312-compiled",
    }
    assert command.data["cell"] == "macos-arm64-py312-compiled"
    for cell in cells:
        (receipts / f"python-unit-{cell}.json").write_text("{}\n", encoding="utf-8")
    shutil.copytree(directory, downloaded / relative)
    assert {path.name for path in receipts.glob("python-unit-*.json")} == {
        f"python-unit-{cell}.json" for cell in cells
    }
    assert (
        proof_receipts._verify_receipt_evidence(
            command.id, command, [evidence], downloaded
        )
        == []
    )
    (downloaded / relative / "child-policy.py").write_bytes(source + b"# changed\n")
    assert proof_receipts._verify_receipt_evidence(
        command.id, command, [evidence], downloaded
    ) == [f"{command.id}: downloaded evidence bytes do not match receipt: {relative}"]


@pytest.mark.parametrize(
    "selected", [None, Path("python"), Path("relative/bin/python")]
)
def test_environment_fingerprint_requires_an_exact_prepared_entrypoint(
    tmp_path, monkeypatch, selected
):
    policy = proof_plan.ToolchainPolicy(
        "source-interpreter",
        {
            "executable": "{python}",
            "python_identity_role": "environment",
            "version_args": ["--version"],
            "version_pattern": "^Python",
        },
        tmp_path,
    )
    monkeypatch.setattr(
        proof_plan,
        "_find_tool",
        lambda *args: pytest.fail("unbound Python reached PATH discovery"),
    )
    with pytest.raises(ValueError, match="environment Python"):
        proof_plan._version_fingerprint(
            policy, environment=os.environ, python_executable=selected
        )


@pytest.mark.parametrize(
    ("event_name", "expected_tier"),
    [("pull_request", "pr"), ("pull_request_target", "pr"), ("push", "main")],
)
def test_selection_cli_derives_artifact_tier_from_supported_event(
    tmp_path, monkeypatch, event_name, expected_tier
):
    plan, expected = _selection_artifact_fixture()
    api = _selection_api(plan)
    environ = {
        "GITHUB_RUN_ID": "42",
        "GITHUB_RUN_ATTEMPT": "2",
        "GITHUB_EVENT_NAME": event_name,
    }
    # Exercise the real tier owner with explicit input, without changing the
    # process environment or duplicating its event mapping in a fake API.
    api.active_tier = lambda: proof_plan.active_tier(environ)
    install_module_view(monkeypatch, "os", os, proof_plan_cli, environ=environ)
    expected["tier"] = expected_tier
    expected["github_context"]["event_name"] = event_name
    path = tmp_path / "selection.json"
    assert (
        proof_plan_cli.main(
            api,
            [
                "--selection-output",
                str(path),
                "--receipt-dir",
                str(tmp_path / "receipts"),
                "--path",
                "owned.py",
            ],
        )
        == 0
    )
    assert json.loads(path.read_text(encoding="utf-8")) == expected


@pytest.mark.parametrize(
    "fault",
    [
        None,
        "wrong-tested-source",
        "missing-proof",
        "receipt-command",
        "transfer-source-mutation",
        "final-read-source-mutation",
        "zip-traversal",
    ],
)
def test_ci_selection_transport_joins_real_selection_zip_and_receipt_owners(
    tmp_path, monkeypatch, fault
):
    import io
    import zipfile

    from tools import ci_proof_evidence

    plan, payload = _selection_artifact_fixture()
    api = _selection_api(plan)
    repo = tmp_path / "checkout"
    repo.mkdir()
    source = repo / "non-authority.py"
    original_source = b"VALUE = 1\n"
    source.write_bytes(original_source)
    # Explicit source observations use real fixture bytes. The authority digest
    # stays fixed, so an authority-only closing fence cannot satisfy this test.
    api._source_tree_changes = lambda: (
        () if source.read_bytes() == original_source else (" M non-authority.py",)
    )
    install_module_view(
        monkeypatch,
        "os",
        os,
        ci_proof_evidence,
        environ={"MOLT_EXT_ROOT": str(tmp_path / "artifacts")},
    )
    run = {
        "databaseId": 42,
        "attempt": 2,
        "event": "pull_request",
        "status": "completed",
        "conclusion": "success",
        # GitHub's PR head is not the merge checkout actually tested by CI.
        "headSha": "d" * 40,
    }
    assert payload["source_commit"] != run["headSha"]
    if fault == "wrong-tested-source":
        payload["source_commit"] = run["headSha"]

    def make_zip(members):
        stream = io.BytesIO()
        with zipfile.ZipFile(stream, "w", compression=zipfile.ZIP_STORED) as archive:
            for name, contents in members.items():
                archive.writestr(name, contents)
        return stream.getvalue()

    selection_members = {"selection.json": json.dumps(payload).encode("utf-8")}
    if fault == "zip-traversal":
        selection_members["../escape.py"] = b"must not be published"
    archives = {101: make_zip(selection_members)}
    receipt_members = {}
    expected_commands = ("python.static.ty", "python.static.stdlib-intrinsics")
    assert tuple(command.id for command in plan.commands) == expected_commands
    for index, command in enumerate(plan.commands):
        evidence_root = tmp_path / f"declared-evidence-{index}"
        receipt = _receipt_for(command, evidence_root)
        receipt.update(
            source_commit="a" * 40,
            source_tree="b" * 40,
            authority_sha256="c" * 64,
        )
        if fault == "receipt-command" and index == 0:
            receipt["commands"][0]["argv"] = ["not-the-declared-command"]
        receipt_members[f"receipt-{index}.json"] = json.dumps(receipt).encode("utf-8")
        for relative in command.evidence_outputs:
            assert relative not in receipt_members
            receipt_members[relative] = (evidence_root / relative).read_bytes()
    archives[102] = make_zip(receipt_members)
    artifact_ids = [101] if fault == "missing-proof" else [101, 102]
    artifacts = [
        {
            "id": artifact_id,
            "name": (
                "proof-selection-2" if artifact_id == 101 else "proof-receipt-static"
            ),
            "expired": False,
            "digest": "sha256:" + hashlib.sha256(archives[artifact_id]).hexdigest(),
            "workflow_run": {"id": 42, "head_sha": run["headSha"]},
        }
        for artifact_id in artifact_ids
    ]
    downloaded = []
    observed_runs = []

    def inventory(argv, **kwargs):
        assert argv == [
            "gh",
            "api",
            "--paginate",
            "--slurp",
            "repos/{owner}/{repo}/actions/runs/42/artifacts?per_page=100",
        ]
        assert kwargs["cwd"] == repo
        return json.dumps([{"artifacts": artifacts}])

    def download(argv, **kwargs):
        artifact_id = artifact_ids[len(downloaded)]
        assert argv == [
            "gh",
            "api",
            f"repos/{{owner}}/{{repo}}/actions/artifacts/{artifact_id}/zip",
        ]
        assert kwargs["cwd"] == repo
        assert kwargs["check"] is True and kwargs["text"] is False
        assert kwargs["capture_output"] is True
        kwargs["stdout_capture_path"].write_bytes(archives[artifact_id])
        kwargs["stderr_capture_path"].write_bytes(b"")
        downloaded.append(artifact_id)
        if artifact_id == 102 and fault == "transfer-source-mutation":
            source.write_bytes(b"VALUE = 2\n")
        return subprocess.CompletedProcess(argv, 0, b"", b"")

    def read_run(run_id):
        assert run_id == 42
        observed_runs.append(run_id)
        if fault == "final-read-source-mutation":
            source.write_bytes(b"VALUE = 2\n")
        return dict(run)

    # Only remote inventory, archive transport, and run observation are faked.
    # Extraction, selection reconstruction, exact source/context checks, receipt
    # discovery, command/toolchain verification and both source fences are real.
    result = ci_proof_evidence.verify_run(
        run,
        repo_root=repo,
        commands=SimpleNamespace(check_output=inventory, run=download),
        read_run=read_run,
        proof_api=api,
    )
    if fault is None:
        assert result.status == "verified", result.errors
        assert result.errors == ()
        assert result.receipt_artifacts == 1
        assert downloaded == [101, 102]
        assert observed_runs == [42]
        assert source.read_bytes() == original_source
        assert result.evidence_dir is not None
        evidence = Path(result.evidence_dir)
        assert (
            json.loads(
                (evidence / "selection" / "101" / "selection.json").read_text(
                    encoding="utf-8"
                )
            )
            == payload
        )
        for index in range(len(expected_commands)):
            assert (evidence / "receipts" / "102" / f"receipt-{index}.json").is_file()
    elif fault == "wrong-tested-source":
        assert result.status == "unavailable"
        assert any("source_commit" in error for error in result.errors)
        assert downloaded == [101] and observed_runs == []
    elif fault == "missing-proof":
        assert result.status == "failed"
        assert result.errors == tuple(
            f"{command_id}: required executable receipt is missing"
            for command_id in expected_commands
        )
        assert downloaded == [101] and observed_runs == [42]
    elif fault == "receipt-command":
        assert result.status == "failed"
        assert result.errors == (
            "python.static.ty: receipt command does not match authority",
        )
        assert downloaded == [101, 102] and observed_runs == [42]
    elif fault == "zip-traversal":
        assert result.status == "unavailable"
        assert result.errors == ("archive member path escapes extraction root",)
        assert downloaded == [101] and observed_runs == []
        assert not list(tmp_path.rglob("escape.py"))
    else:
        assert result.status == "unavailable"
        assert any("source" in error for error in result.errors)
        assert downloaded == [101, 102]
        assert observed_runs == ([42] if fault == "final-read-source-mutation" else [])
        assert source.read_bytes() == b"VALUE = 2\n"


def test_host_error_abi_laws_have_binary_execution_ownership() -> None:
    command = next(
        command
        for command in PLAN.commands
        if command.id == "rust.test.compiler-authorities"
    )
    assert command.family == "rust"
    assert "--bins" in command.argv
    targets = {
        command.argv[index + 1]
        for index, argument in enumerate(command.argv[:-1])
        if argument == "--test"
    }
    assert "host_diagnostics" in targets
    from tools import molt_dev_policy

    rule = next(
        rule
        for rule in molt_dev_policy.GateConfig.load(PLAN.path).rules
        if rule.name == "wasm-host"
    )
    gate = next(gate for gate in rule.gates if "cargo test" in gate)
    assert "--bin molt-wasm-host" in gate
    assert "--test host_diagnostics" in gate
    assert "--no-fail-fast" in gate.split(" -- ", 1)[0].split()
    # No legacy name filter may omit the admission tests or filter the CLI
    # integration producer down to a zero-test success.
    assert gate.split(" -- ", 1)[1].split() == [
        "--nocapture",
        "--test-threads=1",
    ]
    packages = {
        command.argv[index + 1]
        for index, argument in enumerate(command.argv[:-1])
        if argument == "-p"
    }
    assert "molt-wasm-host" in packages
    assert "c" in proof_plan.cargo_native_units(command.data)["target"]
    selection = PLAN.select(["runtime/molt-wasm-host/src/socket_host/tests.rs"])
    assert "rust" in {family.name for family in selection.selected}


@pytest.mark.parametrize("value", [False, 0, "private", "SHARED", [], {}])
def test_local_cargo_target_access_rejects_unknown_effects(value):
    rule = {
        "name": "effects",
        "toolchains": ["python", "cargo"],
        "gates": [],
        "cargo_target_access": value,
    }
    with pytest.raises(ValueError, match="cargo_target_access"):
        proof_plan.local_gate_commands(
            {"rule": [rule]},
            memory_units=proof_plan.PytestMemoryUnits((), root=proof_plan.ROOT),
        )


def test_local_cargo_target_effects_preserve_tools_commands_and_projection():
    from tools.proof_plan import CargoTargetAccess

    targets = ["tests/test_proof_plan.py"]
    base = {
        "name": "effects",
        "toolchains": ["python", "cargo"],
        "gates": ["cargo check"],
        "pytest": targets,
        "pytest_select": [
            {"all": True, "targets": targets, "cargo_target_access": "isolated"}
        ],
    }
    units = proof_plan.PytestMemoryUnits((), root=proof_plan.ROOT)
    before = proof_plan.local_gate_commands({"rule": [base]}, memory_units=units)
    after = proof_plan.local_gate_commands(
        {"rule": [{**base, "pytest_cargo_target_access": "none"}]}, memory_units=units
    )
    assert {key: (row.command, row.toolchains) for key, row in before.items()} == {
        key: (row.command, row.toolchains) for key, row in after.items()
    }
    assert [row.cargo_target_access for row in after.values()] == [
        CargoTargetAccess.SHARED,
        CargoTargetAccess.NONE,
        CargoTargetAccess.ISOLATED,
    ]
    with pytest.raises(ValueError, match="explicit cargo"):
        proof_plan.local_gate_commands(
            {"rule": [{**base, "toolchains": ["python"]}]}, memory_units=units
        )
    projection = json.loads(gen_proof_plan._json_projection(PLAN))["local"]
    assert (
        projection["cargo_target_access"]["local.frontend-ir-assembly.pytest"]
        == "isolated"
    )
    assert projection["cargo_target_access"]["local.frontend-ir-assembly.0"] == "shared"
    for rule in ("rust-test-changed", "rust-clippy-changed"):
        access = CargoTargetAccess(projection["cargo_target_access"][f"local.{rule}.0"])
        assert access.shares_target and access is CargoTargetAccess.SHARED_CHILD
        assert (
            CargoTargetAccess.union([access, CargoTargetAccess.SHARED])
            is CargoTargetAccess.SHARED
        )
    assert (
        projection["cargo_target_access"]["local.frontend-ir-assembly.pytest-select-0"]
        == "none"
    )


def test_local_cargo_target_effects_union_overlapping_requests_and_extra_owners(
    tmp_path,
):
    from tools.molt_dev_policy import GateConfig
    from tools.proof_plan import CargoTargetAccess

    (tmp_path / "tests").mkdir()
    (tmp_path / "tests/test_a.py").write_text("def test_a(): pass\n", encoding="utf-8")
    config = GateConfig.parse(
        "\n".join(
            [
                "[[rule]]",
                'name="reader"',
                'globs=["src/**"]',
                'gates=["same-command"]',
                'toolchains=["python", "cargo"]',
                'cargo_target_access="none"',
                'pytest=["tests/test_a.py"]',
                "[[rule]]",
                'name="writer"',
                'globs=["src/**"]',
                'gates=["same-command"]',
                'toolchains=["python", "cargo"]',
                'pytest=["tests/test_a.py::test_a"]',
            ]
        ),
        "effects",
        root=tmp_path,
    )
    gates, _ = config.select(["src/changed"], extra=["same-command"])
    assert len(gates) == 2
    assert all(gate.cargo_target_access is CargoTargetAccess.SHARED for gate in gates)
    assert gates[1].command[-2:] == ("tests/test_a.py", "tests/test_a.py::test_a")
    assert all(gate.toolchains == ("python", "cargo") for gate in gates)


def test_receipt_projects_admitted_cargo_target_effect():
    from tools import proof_receipts
    from tools.molt_dev_gates import _local_command
    from tools.molt_dev_policy import SelectedGate
    from tools.proof_plan import CargoTargetAccess

    for effect in CargoTargetAccess:
        gate = SelectedGate(
            ("python", "-m", "pytest", "tests/test_fixture.py"),
            ("python", "cargo"),
            pytest=True,
            cargo_target_access=effect,
        )
        command = _local_command(1, gate, "local-fixture", repo=proof_plan.ROOT)
        record = proof_receipts.command_record(command)
        assert record["cargo_target_access"] == effect.value
        assert record["argv"] == ["python", "-m", "pytest", "tests/test_fixture.py"]


def test_local_cargo_target_effect_splits_only_disjoint_requests(tmp_path):
    from tools.molt_dev_policy import GateConfig
    from tools.proof_plan import CargoTargetAccess

    (tmp_path / "tests").mkdir()
    for name in ("reader", "writer"):
        (tmp_path / "tests" / f"test_{name}.py").write_text(
            "def test_case(): pass\n", encoding="utf-8"
        )
    source = "\n".join(
        "\n".join(
            [
                "[[rule]]",
                f'name="{name}"',
                'globs=["src/**"]',
                "gates=[]",
                'toolchains=["python", "cargo"]',
                f'pytest_cargo_target_access="{effect}"',
                f'pytest=["tests/test_{name}.py"]',
            ]
        )
        for name, effect in (("reader", "none"), ("writer", "shared"))
    )
    gates, _ = GateConfig.parse(source, "effects", root=tmp_path).select(
        ["src/changed"]
    )
    assert [gate.command[-1] for gate in gates] == [
        "tests/test_reader.py",
        "tests/test_writer.py",
    ]
    assert [gate.cargo_target_access for gate in gates] == [
        CargoTargetAccess.NONE,
        CargoTargetAccess.SHARED,
    ]
    assert all(gate.toolchains == ("python", "cargo") for gate in gates)


@pytest.mark.parametrize(
    "changed",
    [
        "src/molt/build_record.py",
        "src/molt/input_report.py",
        "src/molt/cli/module_source.py",
        "src/molt/build_output_selection.py",
        "src/molt/cli/build_command.py",
        "src/molt/cli/build_output_layout.py",
        "tests/test_build_record.py",
        "tests/cli/test_build_early_cutoff.py",
        "tests/cli/test_compiler_source_root.py",
        "tests/test_tool_releases.py",
    ],
)
def test_build_early_cutoff_owns_producers_and_fixture_consumers(changed):
    from tools.molt_dev_policy import GateConfig
    from tools.proof_plan import CargoTargetAccess

    config = GateConfig.load(PLAN.path)
    owner = next(rule for rule in config.rules if rule.name == "build-early-cutoff")
    gates, matched = _rule_only(config, owner).select([changed])
    assert matched == [owner]
    assert len(gates) == 1
    gate = gates[0]
    assert gate.command[-9:] == (
        "tests/test_build_record.py",
        "tests/cli/test_build_early_cutoff.py",
        "tests/cli/test_compiler_source_root.py",
        "tests/test_tool_releases.py",
        "tests/cli/test_cli_import_collection.py::test_source_content_sha256_reuses_persistent_hash_after_process_cache_clear",
        "tests/cli/test_cli_import_collection.py::test_source_content_sha256_rehashes_preserved_mtime_content_change",
        "tests/cli/test_cli_import_collection.py::test_source_hash_cache_ignores_device_renumbering",
        "tests/cli/test_cli_import_collection.py::test_source_hash_cache_rehashes_suspicious_or_changed_metadata",
        "tests/cli/test_cli_import_collection.py::test_new_source_hash_namespace_starts_cold",
    )
    assert gate.toolchains == ("python", "cargo", "rustc")
    assert gate.cargo_target_access is CargoTargetAccess.SHARED


@pytest.mark.parametrize("extra", [None, "none", "isolated", "shared", "unknown"])
def test_ci_receipt_omits_undeclared_effect_and_rejects_extraneous_facet(
    tmp_path, extra
):
    command = next(row for row in PLAN.commands if row.id == "python.static.ty")
    plan = replace(PLAN, commands=(command,))
    receipt = _receipt_for(command, tmp_path)
    receipt["authority_sha256"] = proof_plan._authority_sha256(plan)
    record = receipt["commands"][0]
    # This existing fixture spells the independent CI wire contract. Exercise
    # the real serializer too, without deriving the expected field set from it.
    assert "cargo_target_access" not in command.data
    assert "cargo_target_access" not in record
    produced = proof_receipts.command_record(command)
    assert "cargo_target_access" not in produced
    assert produced == {key: record[key] for key in produced}
    record.update(produced)
    path = tmp_path / "receipt.json"
    path.write_text(json.dumps(receipt), encoding="utf-8")
    assert _verify_receipts(plan, ["python_static"], tmp_path) == []

    record["cargo_target_access"] = extra
    path.write_text(json.dumps(receipt), encoding="utf-8")
    assert _verify_receipts(plan, ["python_static"], tmp_path) == [
        "python.static.ty: receipt cargo_target_access does not match authority"
    ]


@pytest.mark.parametrize(
    "facet, accepted",
    [
        ({"cargo_target_access": "none"}, True),
        ({}, False),
        ({"cargo_target_access": None}, False),
        ({"cargo_target_access": "isolated"}, False),
        ({"cargo_target_access": "shared"}, False),
        ({"cargo_target_access": "unknown"}, False),
    ],
)
def test_receipt_declared_effect_requires_exact_value_and_presence(
    tmp_path, facet, accepted
):
    original = next(row for row in PLAN.commands if row.id == "python.static.ty")
    command = replace(original, data={**original.data, "cargo_target_access": "none"})
    plan = replace(PLAN, commands=(command,))
    receipt = _receipt_for(command, tmp_path)
    receipt["authority_sha256"] = proof_plan._authority_sha256(plan)
    receipt["commands"][0].update(facet)
    (tmp_path / "receipt.json").write_text(json.dumps(receipt), encoding="utf-8")
    errors = _verify_receipts(plan, ["python_static"], tmp_path)
    assert errors == (
        []
        if accepted
        else ["python.static.ty: receipt cargo_target_access does not match authority"]
    )


@pytest.mark.parametrize("value", [None, False, 0, "unknown", [], {}])
def test_receipt_refuses_invalid_explicit_effect_declarations(value):
    original = next(row for row in PLAN.commands if row.id == "python.static.ty")
    command = replace(original, data={**original.data, "cargo_target_access": value})
    with pytest.raises((ValueError, TypeError)):
        proof_receipts.command_record(command)


@pytest.mark.parametrize(
    ("field", "value", "reason"),
    [
        ("repair_toolchains", ("no-such-toolchain",), "local repair: "),
        ("repair", ("python -m ruff format {nope}",), "local.repair.0: "),
    ],
)
def test_repair_is_validated_and_projected_as_always_is(field, value, reason):
    # The committed plan's repairs bind and close over declared toolchains.
    assert PLAN.repair and not [error for error in PLAN.validate() if "repair" in error]
    projection = json.loads(gen_proof_plan._json_projection(PLAN))["local"]
    assert projection["repair"] == list(PLAN.repair)
    assert [
        projection["commands"][identifier]
        for identifier in projection["repair_command_ids"]
    ] == list(PLAN.repair)
    # An unbindable template or undeclared toolchain fails like `always`.
    errors = replace(PLAN, **{field: value}).validate()
    assert any(error.startswith(reason) for error in errors), errors


@pytest.mark.parametrize(
    ("host_cpus", "grant"), [(1, None), (2, None), (6, None), (18, None), (18, 6)]
)
def test_executor_shares_one_cpu_budget_across_simultaneous_pytest_sessions(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    host_cpus: int,
    grant: int | None,
):
    from molt import host_capacity

    monkeypatch.setattr(host_capacity, "execution_cpu_count", lambda: host_cpus)
    cpus = min(host_cpus, grant) if grant is not None else host_cpus
    commands = tuple(
        replace(command, data={**command.data, "pytest": ["tests/synthetic.py"]})
        for command in (
            _synthetic_executor_command(f"synthetic.{index}") for index in range(8)
        )
    )
    plan = _synthetic_executor_plan(commands, limits={"resource-a": 4}, max_workers=4)
    barrier = threading.Barrier(min(cpus, 4))
    lock = threading.Lock()
    live = 0
    peak = 0
    allocations: dict[str, int] = {}

    def run(
        _plan: proof_plan.ProofPlan,
        command: proof_plan.ProofCommand,
        _cancel: threading.Event | None,
        allocation: proof_executor.CommandAllocation,
    ) -> dict[str, object]:
        nonlocal live, peak
        assert allocation.pytest_cpus is not None
        with lock:
            assert allocation.pytest_cpus >= 1
            live += allocation.pytest_cpus
            peak = max(peak, live)
            assert live <= cpus
            allocations[command.id] = allocation.pytest_cpus
        barrier.wait(timeout=30)
        with lock:
            live -= allocation.pytest_cpus
        return _successful_synthetic_record(command)

    receipt_path = tmp_path / "receipt.json"
    assert (
        _execute_synthetic_policy_commands(
            plan, commands, receipt_path, run, granted_cpus=grant
        )
        == 0
    )
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert peak == cpus
    assert receipt["execution"]["pytest_cpu_budget"] == cpus
    assert {
        row["id"]: row["pytest_cpu_share"] for row in receipt["commands"]
    } == allocations
    assert live == 0


@pytest.mark.parametrize("blocked_by_dependency", [True, False])
def test_a_ready_pytest_gate_does_not_share_cpus_with_an_unadmitted_peer(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, blocked_by_dependency: bool
) -> None:
    from molt import host_capacity

    monkeypatch.setattr(host_capacity, "execution_cpu_count", lambda: 24)
    first = _synthetic_executor_command("synthetic.front")
    second = _synthetic_executor_command(
        "synthetic.next", dependencies=[first.id] if blocked_by_dependency else []
    )
    commands = tuple(
        replace(command, data={**command.data, "pytest": ["tests/synthetic.py"]})
        for command in (first, second)
    )
    plan = _synthetic_executor_plan(commands, limits={"resource-a": 2})
    workers: list[int | None] = []

    def run(
        _plan: proof_plan.ProofPlan,
        command: proof_receipts.ReceiptCommand,
        _cancel: threading.Event | None,
        allocation: proof_executor.CommandAllocation,
    ) -> dict[str, object]:
        workers.append(allocation.pytest_cpus)
        return _successful_synthetic_record(command)

    gib = 1024**3
    assert (
        _execute_synthetic_policy_commands(
            plan,
            commands,
            tmp_path / "receipt.json",
            run,
            granted_memory_bytes=18 * gib,
            distribute_spare_memory=True,
            _pytest_worker_bytes=lambda _command: gib,
            _pytest_memory_floor=lambda _command: (
                0 if blocked_by_dependency else 10 * gib
            ),
        )
        == 0
    )
    assert workers == [18, 18]


@pytest.mark.parametrize("second_status", ["success", "failure"])
def test_executor_retries_only_proven_launch_infrastructure_once(
    tmp_path, second_status
):
    import errno
    from molt.process_spawn import ProcessLaunchError

    command = _synthetic_executor_command("synthetic.retry")
    plan = _synthetic_executor_plan((command,), limits={"resource-a": 1})
    attempts = []

    def run(_plan, command, cancel, allocation):
        attempts.append(allocation.attempt)
        if allocation.attempt == 1:
            failure = ProcessLaunchError(
                command.argv, OSError(errno.EAGAIN, "resource unavailable")
            )
            failure.cleanup_closed = (
                True  # The spawn authority's no-child finalizer proof.
            )
            raise failure
        return {
            **_successful_synthetic_record(command),
            "status": second_status,
            "returncode": 0 if second_status == "success" else 6,
        }

    receipt_path = tmp_path / "receipt.json"
    result = _execute_synthetic_policy_commands(plan, (command,), receipt_path, run)
    assert result == (0 if second_status == "success" else 6)
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    assert attempts == [1, 2]
    record = receipt["commands"][0]
    assert [row["status"] for row in record["attempts"]] == ["failure", second_status]
    assert record["attempts"][0]["launch_failure"]["payload_started"] is False
    assert record["infrastructure_retry"] == "launch_resource_unavailable"


@pytest.mark.parametrize(
    "failure",
    [
        {"timed_out": True},
        {"infrastructure_failure": {"phase": "temporary_artifact_custody"}},
        {"child_returncode": 1},
    ],
)
def test_executor_does_not_retry_timeout_product_or_unresolved_custody(
    tmp_path, failure
):
    command = _synthetic_executor_command("synthetic.no-retry")
    plan = _synthetic_executor_plan((command,), limits={"resource-a": 1})
    attempts = []

    def run(_plan, command, cancel, allocation):
        attempts.append(allocation.attempt)
        return {
            **_successful_synthetic_record(command),
            "status": "failure",
            "returncode": 124,
            "guard_outcome": failure,
        }

    assert (
        _execute_synthetic_policy_commands(
            plan, (command,), tmp_path / "receipt.json", run
        )
        == 124
    )
    assert attempts == [1]


@pytest.mark.parametrize("stop", ["cancel", "source-change"])
def test_infrastructure_retry_cannot_cross_cancellation_or_source_identity(
    tmp_path, stop
):
    import errno
    from molt.process_spawn import ProcessLaunchError

    command = _synthetic_executor_command("synthetic.interrupted-retry")
    plan = _synthetic_executor_plan((command,), limits={"resource-a": 1})
    attempts = []
    dirty = False

    def run(_plan, command, cancel, allocation):
        nonlocal dirty
        attempts.append(allocation.attempt)
        if stop == "cancel":
            cancel.set()
        else:
            dirty = True
        failure = ProcessLaunchError(
            command.argv, OSError(errno.EAGAIN, "resource unavailable")
        )
        failure.cleanup_closed = True
        raise failure

    assert (
        _execute_synthetic_policy_commands(
            plan,
            (command,),
            tmp_path / "receipt.json",
            run,
            _source_tree_changes=lambda: ("changed.py",) if dirty else (),
        )
        == 2
    )
    assert attempts == [1]


def test_a_gate_binds_its_landing_mode_only_when_one_is_given() -> None:
    """`{landing_mode}` lets a gate narrow presubmit; postsubmit binds the
    other mode, and a binding without a mode refuses rather than guessing."""
    upstream = "a" * 40
    command = "python tools/check_changed_clippy.py --base {integration_upstream_commit} --mode {landing_mode}"
    for mode in proof_plan.LANDING_MODES:
        assert (
            proof_plan.bind_local_gate_command(
                command, upstream_commit=upstream, landing_mode=mode
            )
            == f"python tools/check_changed_clippy.py --base {upstream} --mode {mode}"
        )
    with pytest.raises(ValueError, match="no landing mode"):
        proof_plan.bind_local_gate_command(command, upstream_commit=upstream)
    assert proof_plan.local_gate_template_error("tool --mode={landing_mode}") == (
        "landing mode placeholder must be a whole argument"
    )


def test_compiler_cache_covers_every_rust_proof_family(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    """Every proof command that runs Cargo selects the one pinned kache."""
    import shutil
    import tempfile

    from tests.kache_test_support import (
        isolate_compiler_cache_environment,
        provision_fixture_kache,
    )

    isolate_compiler_cache_environment(monkeypatch, tmp_path)
    tools, executable = provision_fixture_kache(monkeypatch, tmp_path)
    monkeypatch.setenv(RUST_COMPILER_CACHE_ENV, "kache")
    root = Path(tempfile.mkdtemp(prefix="mk-", dir="/tmp" if os.name != "nt" else None))
    try:
        monkeypatch.setenv("MOLT_EXT_ROOT", str(root))
        monkeypatch.setenv("MOLT_TARGET_ROOT", str(tools))
        rust_commands = [
            command
            for command in PLAN.commands
            if {"rustc", "cargo"}.issubset(command.toolchains)
        ]
        assert {command.family for command in rust_commands} >= {
            "llvm",
            "rust",
            "python_unit",
            "repository_tests",
            "wasm",
        }
        for command in rust_commands:
            environment, applied = proof_plan._command_environment(
                PLAN, command, 30, environment=dict(os.environ), memory_limit=None
            )
            assert environment["RUSTC_WRAPPER"] == str(executable), command.id
            assert "rust-compiler-cache-kache" in applied, command.id
    finally:
        shutil.rmtree(root, ignore_errors=True)


def test_command_cache_mode_off_runs_rustc_directly(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    for name in CARGO_WRAPPER_ENV_NAMES:
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("CARGO_INCREMENTAL", "1")
    template = next(
        command for command in PLAN.commands if command.id == "wasm.build.host"
    )
    command = replace(
        template,
        data={**template.data, "env": {RUST_COMPILER_CACHE_ENV: "off"}},
    )

    environment, applied = proof_plan._command_environment(
        PLAN, command, 30, environment=dict(os.environ), memory_limit=None
    )

    assert "RUSTC_WRAPPER" not in environment
    assert environment["CARGO_INCREMENTAL"] == "1"
    assert applied == ()
