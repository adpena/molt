from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
from dataclasses import replace
from pathlib import Path

import pytest

from molt import verified_subset as authority
from tools import cpython_regrtest, verified_subset
from tools.compat import comparison, test_policy
from tests.process_guard_common import current_thread_only, install_module_view
from tests.python_environment_test_support import create_test_venv
from tests.tools.verified_subset_fixtures import synthetic_validation


SOURCE_SHA = "1" * 40
SHA256 = "2" * 64


@pytest.mark.parametrize("remove_no_bytecode_flag", [False, True])
def test_reference_identity_startup_preserves_disposable_site_sources(
    tmp_path, monkeypatch, remove_no_bytecode_flag
):
    """An actual isolated probe must not rewrite its admitted site inputs."""
    environment = tmp_path / "environment"
    executable = create_test_venv(environment)
    site = environment / (
        "Lib/site-packages"
        if os.name == "nt"
        else f"lib/python{sys.version_info.major}.{sys.version_info.minor}/site-packages"
    )
    (site / "readonly_startup.py").write_text("value = 271\n", encoding="utf-8")
    (site / "readonly_startup.pth").write_text(
        "import readonly_startup\n", encoding="utf-8"
    )
    before = {
        path.name: (path.read_bytes(), path.stat().st_mtime_ns)
        for path in site.iterdir()
    }
    install_module_view(
        monkeypatch, "sys", sys, verified_subset, executable=str(executable)
    )
    monkeypatch.setenv("PYTHONDONTWRITEBYTECODE", "1")
    monkeypatch.setenv("PYTHONPYCACHEPREFIX", str(tmp_path / "external-cache"))
    from molt import process_guard

    original = process_guard.run_completed_command
    observed = []

    def run_probe(command, **kwargs):
        if remove_no_bytecode_flag and observed:
            command = [argument for argument in command if argument != "-B"]
        prefix = Path(command[command.index("-X") + 1].removeprefix("pycache_prefix="))
        result = original(command, **kwargs)
        observed.append((prefix, bool(list(prefix.rglob("*.pyc")))))
        return result

    monkeypatch.setattr(process_guard, "run_completed_command", run_probe)
    coordinate = replace(
        authority.verified_subset_coordinates()[0],
        python=f"{sys.version_info.major}.{sys.version_info.minor}",
        reference_python=f"{sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}",
    )
    identity = verified_subset._reference_python_identity(coordinate)
    assert identity["version"] == coordinate.reference_python
    assert not list(site.rglob("*.pyc"))
    assert len(observed) == 2
    assert observed[0][1] is False
    assert observed[1][1] is remove_no_bytecode_flag
    assert all(not prefix.exists() for prefix, _ in observed)
    assert {
        path.name: (path.read_bytes(), path.stat().st_mtime_ns)
        for path in site.iterdir()
        if path.is_file()
    } == before


def _one_test_projection(
    coordinate: authority.VerifiedSubsetCoordinate,
    *,
    expected_failure: bool = False,
) -> test_policy.CoordinateProjection:
    test = test_policy.ProjectedTest(
        path="tests/differential/basic/arith.py",
        source_sha256=SHA256,
        applicable=True,
        exclusion_reason=None,
        verification_scope=test_policy.CPYTHON_EQUIVALENCE_SCOPE,
        expect_molt_fail=expected_failure,
        expected_failure_reason="compiler_gap" if expected_failure else None,
    )
    return test_policy.CoordinateProjection(
        python=coordinate.python,
        platform=coordinate.platform,
        arch=coordinate.arch,
        backend=coordinate.backend,
        tests=(test,),
    )


def _outcome(
    coordinate: authority.VerifiedSubsetCoordinate,
    *,
    expected_failure: bool = False,
) -> dict[str, object]:
    return {
        "backend": coordinate.backend,
        "backend_returncode": 1 if expected_failure else 0,
        "backend_status": "fail" if expected_failure else "pass",
        "backend_stderr_sha256": SHA256,
        "backend_stdout_sha256": SHA256,
        "comparison_law": comparison.COMPARISON_LAW_VERSION,
        "compiler_target_python": coordinate.python,
        "cpython_returncode": 0,
        "cpython_stderr_sha256": SHA256,
        "cpython_stdout_sha256": SHA256,
        "expect_molt_fail": expected_failure,
        "expected_failure_reason": "compiler_gap" if expected_failure else None,
        "path": "tests/differential/basic/arith.py",
        "raw_status": "fail" if expected_failure else "pass",
        "reason_tag": "xfail" if expected_failure else None,
        "resolved_status": "pass",
    }


def _raw_result_fixture(
    outcome: dict[str, object],
    *,
    compiler_target_python: str,
) -> tuple[dict[str, object], tuple[dict[str, object], dict[str, object]]]:
    summary = {
        "item_results": [
            {"path": outcome["path"], "status": outcome["resolved_status"]}
        ]
    }
    test_row = {
        "record_type": "test",
        "file": outcome["path"],
        "raw_status": outcome["raw_status"],
        "resolved_status": outcome["resolved_status"],
        "reason_tag": outcome["reason_tag"],
        "expect_molt_fail": outcome["expect_molt_fail"],
        "expected_failure_reason": outcome["expected_failure_reason"],
        "cpython_returncode": outcome["cpython_returncode"],
        "cpython_stdout_sha256": outcome["cpython_stdout_sha256"],
        "cpython_stderr_sha256": outcome["cpython_stderr_sha256"],
        "comparison_law": outcome["comparison_law"],
        "compiler_target_python": compiler_target_python,
    }
    backend_row = {
        "record_type": "backend",
        "file": outcome["path"],
        "backend": outcome["backend"],
        "raw_status": outcome["backend_status"],
        "expect_molt_fail": False,
        "returncode": outcome["backend_returncode"],
        "stdout_sha256": outcome["backend_stdout_sha256"],
        "stderr_sha256": outcome["backend_stderr_sha256"],
    }
    return summary, (test_row, backend_row)


def _execution(coordinate: authority.VerifiedSubsetCoordinate) -> dict[str, object]:
    backend: dict[str, object] = {"backend": coordinate.backend, "runner": "process"}
    if coordinate.backend == "wasm":
        backend = {
            "backend": "wasm",
            "binary_name": "node",
            "binary_sha256": SHA256,
            "runner": "node-wasi",
            "version": "v24.16.0",
        }
    runner_arch = "ARM64" if coordinate.arch in {"arm64", "aarch64"} else "X64"
    runner_os = {"linux": "Linux", "macos": "macOS", "windows": "Windows"}[
        coordinate.platform
    ]
    version_info = [
        *(int(part) for part in coordinate.reference_python.split(".")),
        "final",
        0,
    ]
    return {
        "backend": backend,
        "profiles": verified_subset.execution_profiles(
            coordinate.build_profile, backend=coordinate.backend
        ),
        "ci": {
            "job": "coordinate",
            "provider": "github-actions",
            "run_attempt": "1",
            "run_id": "42",
            "runner_arch": runner_arch,
            "runner_label": coordinate.runner,
            "runner_os": runner_os,
            "source_sha": SOURCE_SHA,
            "workflow_ref": "molt/verified-subset.yml@refs/heads/main",
        },
        "host": {
            "arch": coordinate.arch,
            "platform": coordinate.platform,
            "pointer_bits": 64,
        },
        "python": {
            "abi_flags": "",
            "cache_tag": f"cpython-{coordinate.python.replace('.', '')}",
            "command_executable": "python",
            "executable_name": "python",
            "executable_sha256": SHA256,
            "gil_disabled": False,
            "hexversion": 0,
            "implementation": "CPython",
            "pointer_bits": 64,
            "version": coordinate.reference_python,
            "version_info": version_info,
        },
        "rust": {
            "binary_name": "rustc",
            "binary_sha256": SHA256,
            "commit_date": "2026-01-01",
            "commit_hash": SHA256,
            "host": coordinate.rust_target,
            "llvm_version": "21.1.0",
            "release": "1.96.1",
        },
    }


def _write_receipts(
    root: Path, monkeypatch: pytest.MonkeyPatch, *, build_profile: str | None = None
) -> tuple[Path, ...]:
    policy = authority.load_verified_subset_policy()
    inputs = list(verified_subset.verified_subset_authority_files(policy))
    monkeypatch.setattr(
        verified_subset,
        "validate_manifest",
        lambda **_kwargs: synthetic_validation(
            verified_subset.ROOT, _one_test_projection
        ),
    )
    paths: list[Path] = []
    for coordinate in authority.verified_subset_coordinates(policy):
        if build_profile is not None and coordinate.build_profile != build_profile:
            continue
        projection = _one_test_projection(coordinate)
        results = [_outcome(coordinate)]
        path = root / f"{coordinate.id}.json"
        payload = verified_subset.release_receipt.build_receipt(
            kind=verified_subset.release_receipt.KIND_VERIFIED_SUBSET,
            source_sha=SOURCE_SHA,
            status=verified_subset.release_receipt.STATUS_PASS,
            argv=[
                "run",
                "--coordinate",
                coordinate.id,
                "--receipt",
                str(path),
                "--source-sha",
                SOURCE_SHA,
            ],
            tool_path=verified_subset.ROOT / "tools" / "verified_subset.py",
            facts=verified_subset._receipt_facts(
                coordinate=coordinate,
                policy=policy,
                projection=projection,
                results=results,
                execution=_execution(coordinate),
            ),
            input_paths=inputs,
            repo_root=verified_subset.ROOT,
            generated_at="2026-09-03T00:00:00Z",
        )
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(payload), encoding="utf-8")
        paths.append(path)
    return tuple(paths)


def test_policy_generates_exact_version_host_backend_closure() -> None:
    policy = authority.load_verified_subset_policy()
    coordinates = authority.verified_subset_coordinates(policy)

    assert policy.python_versions == ("3.12", "3.13", "3.14", "3.15")
    # Each reference is an exact patch release on its own line, and it is the
    # release whose source the regrtest/source authority pins for that line.
    sources = {
        source.python: source.tag.removeprefix("v")
        for source in cpython_regrtest.load_cpython_sources().values()
    }
    assert policy.reference_cpython == tuple(
        sources[line] for line in policy.python_versions
    )
    assert all(
        reference.rpartition(".")[0] == line and reference.rpartition(".")[2].isdigit()
        for reference, line in zip(
            policy.reference_cpython, policy.python_versions, strict=True
        )
    )
    assert policy.backends == ("llvm", "native", "wasm")
    assert policy.abi == "cpython-language"
    assert policy.concurrency == "gil"
    assert len(coordinates) == 144
    assert {
        (
            coordinate.python,
            coordinate.platform,
            coordinate.arch,
            coordinate.backend,
            coordinate.build_profile,
        )
        for coordinate in coordinates
    } == {
        (python, target["platform"], target["arch"], backend, profile)
        for python in policy.python_versions
        for target in authority.RELEASE_TARGETS
        for backend in policy.backends
        for profile in policy.build_profiles
    }
    assert len({coordinate.id for coordinate in coordinates}) == 144
    # Admission, pinned release facts and their semantic join must each
    # invalidate a receipt when changed; no one file substitutes for the others.
    assert {
        "src/molt/target_python.py",
        "src/molt/target_python_policy.py",
        "src/molt/_python_release_generated.py",
    } <= {
        path.relative_to(verified_subset.ROOT).as_posix()
        for path in verified_subset.verified_subset_authority_files(policy)
    }


def test_policy_file_does_not_redeclare_fixed_coordinate_authorities(
    tmp_path: Path,
) -> None:
    default = authority.load_verified_subset_policy()
    root = tmp_path / "repo"
    config = root / "config"
    suite = root / "suite"
    config.mkdir(parents=True)
    suite.mkdir()
    policy_path = config / "verified_subset.toml"
    document = (
        'schema = "molt.verified-subset.v3"\n'
        'build_profiles = ["dev", "release"]\n'
        'excluded_verification_scopes = ["capability_policy", '
        '"dynamic_execution_policy"]\n'
        "differential_suites = [\n"
        '  { cpython_equivalence_floor = 1, path = "suite", '
        "recursive = false },\n"
        "]\n"
    )
    policy_path.write_text(document, encoding="utf-8")

    loaded = authority.load_verified_subset_policy(policy_path)
    assert loaded.abi == "cpython-language"
    assert loaded.concurrency == "gil"
    assert loaded.backends == ("llvm", "native", "wasm")

    policy_path.write_text(document + 'fallback_policy = "error"\n', encoding="utf-8")
    with pytest.raises(ValueError, match="schema or keys are not exact"):
        authority.load_verified_subset_policy(policy_path)
    # Reference patches derive from the pinned source releases; a restated
    # copy is refused rather than compared.
    restated = (
        document + f"reference_cpython = {json.dumps(default.reference_cpython)}\n"
    )
    policy_path.write_text(restated, encoding="utf-8")
    with pytest.raises(ValueError, match="schema or keys are not exact"):
        authority.load_verified_subset_policy(policy_path)


def test_policy_owns_one_deduplicated_basic_and_stdlib_source_closure() -> None:
    policy = authority.load_verified_subset_policy()
    inventory = verified_subset.validate_manifest().inventory
    files = inventory.files
    independently_expanded = tuple(
        sorted(
            path.resolve()
            for suite in policy.suites
            for path in (
                (verified_subset.ROOT / suite.path).rglob("*.py")
                if suite.recursive
                else (verified_subset.ROOT / suite.path).glob("*.py")
            )
        )
    )

    assert files == independently_expanded
    assert files == tuple(sorted(set(files)))
    sources = inventory.sources
    for suite in policy.suites:
        prefix = f"{suite.path}/"
        equivalence_count = sum(
            source.path.startswith(prefix)
            and source.metadata.verification_scope
            == test_policy.CPYTHON_EQUIVALENCE_SCOPE
            for source in sources
        )
        assert equivalence_count >= suite.cpython_equivalence_floor


def test_physical_suite_collection_ignores_generated_lane_manifests(
    tmp_path: Path,
) -> None:
    root = tmp_path / "repo"
    suite = root / "suite"
    nested = suite / "nested"
    nested.mkdir(parents=True)
    first = suite / "first.py"
    second = nested / "second.py"
    first.write_text("print('first')\n", encoding="utf-8")
    second.write_text("print('second')\n", encoding="utf-8")
    (suite / "TESTS.txt").write_text("suite/first.py\n", encoding="utf-8")

    assert test_policy.collect_physical_test_files(
        (("suite", False),), repo_root=root
    ) == (first.resolve(),)
    assert test_policy.collect_physical_test_files(
        (("suite", True),), repo_root=root
    ) == (first.resolve(), second.resolve())


def test_physical_suite_collection_rejects_portable_identity_collisions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = tmp_path / "repo"
    suite = root / "suite"
    suite.mkdir(parents=True)
    (suite / "first.py").write_text("print('first')\n", encoding="utf-8")
    (suite / "second.py").write_text("print('second')\n", encoding="utf-8")
    monkeypatch.setattr(test_policy, "portable_path_identity", lambda _path: "same")

    with pytest.raises(ValueError, match="collide on portable filesystems"):
        test_policy.collect_physical_test_files((("suite", False),), repo_root=root)


def test_suite_equivalence_floor_fails_closed_on_evidence_contraction(
    tmp_path: Path,
) -> None:
    policy = _small_policy(tmp_path)
    suites = (
        replace(
            policy.suites[0],
            cpython_equivalence_floor=(policy.suites[0].cpython_equivalence_floor + 1),
        ),
        *policy.suites[1:],
    )

    with pytest.raises(ValueError, match="contracted below its CPython-equivalence"):
        verified_subset.validate_suite_equivalence_floors(
            replace(policy, suites=suites),
            test_policy.load_test_inventory(policy.suite_selectors, repo_root=tmp_path),
        )


def test_coordinate_projection_excludes_inapplicable_and_policy_scope_rows() -> None:
    policy = authority.load_verified_subset_policy()
    coordinate = next(
        item
        for item in authority.verified_subset_coordinates(policy)
        if item.id == "windows-x86_64-py312-cpython-language-gil-wasm-dev"
    )
    validation = verified_subset.validate_manifest()
    projection = validation.projection(coordinate)

    assert len(projection.tests) == len(validation.inventory.files)
    assert len(projection.applicable) + len(projection.excluded) == len(
        projection.tests
    )
    assert set(projection.expected_failures).issubset(projection.applicable)
    assert all(
        test.verification_scope == test_policy.CPYTHON_EQUIVALENCE_SCOPE
        for test in projection.applicable
    )
    assert any(
        test.exclusion_reason
        == "verified-subset scope exclusion: dynamic_execution_policy"
        for test in projection.excluded
    )


def test_excluded_scope_is_typed_and_distinct_from_conformance_debt(
    tmp_path: Path,
) -> None:
    root = tmp_path / "repo"
    source = root / "tests" / "differential" / "basic" / "capability.py"
    source.parent.mkdir(parents=True)
    source.write_text(
        "# MOLT_META: verified_subset_scope=capability_policy "
        "expect_fail=molt expect_fail_reason=requires_ffi "
        "expect_molt_returncode=1 expect_molt_stdout_sha256="
        + "0" * 64
        + " expect_molt_error=none\n",
        encoding="utf-8",
    )

    prepared = test_policy.load_test_sources((source,), repo_root=root)
    projection = test_policy.project_prepared_coordinate(
        prepared,
        python="3.12",
        platform="linux",
        arch="x86_64",
        backend="native",
        excluded_verification_scopes=frozenset({"capability_policy"}),
    )

    assert prepared[0].metadata.verification_scope == "capability_policy"
    assert projection.applicable == ()
    assert projection.expected_failures == ()
    assert projection.excluded[0].exclusion_reason == (
        "verified-subset scope exclusion: capability_policy"
    )


@pytest.mark.parametrize(
    "metadata, message",
    [
        (
            "verified_subset_scope=unknown expect_fail=molt",
            "must be one of",
        ),
        (
            "verified_subset_scope=capability_policy",
            "must remain an explicit expected divergence",
        ),
        (
            "verified_subset_scope=capability_policy,dynamic_execution_policy "
            "expect_fail=molt",
            "must select exactly one",
        ),
    ],
)
def test_verification_scope_metadata_fails_closed(
    tmp_path: Path, metadata: str, message: str
) -> None:
    root = tmp_path / "repo"
    source = root / "case.py"
    source.parent.mkdir(parents=True)
    source.write_text(f"# MOLT_META: {metadata}\n", encoding="utf-8")

    with pytest.raises(ValueError, match=message):
        test_policy.load_test_sources((source,), repo_root=root)


def test_projection_refuses_excluding_cpython_equivalence_scope() -> None:
    coordinate = authority.verified_subset_coordinates()[0]
    with pytest.raises(ValueError, match="cannot be excluded"):
        test_policy.project_prepared_coordinate(
            (),
            python=coordinate.python,
            platform=coordinate.platform,
            arch=coordinate.arch,
            backend=coordinate.backend,
            excluded_verification_scopes=frozenset(
                {test_policy.CPYTHON_EQUIVALENCE_SCOPE}
            ),
        )


@pytest.mark.parametrize("backend", ["llvm", "native", "wasm"])
def test_run_differential_suites_uses_projected_file_schedule(
    backend: str,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    policy = authority.load_verified_subset_policy()
    coordinate = next(
        item
        for item in authority.verified_subset_coordinates(policy)
        if item.python == "3.14" and item.backend == backend
    )
    projection = _one_test_projection(coordinate)
    captured: dict[str, object] = {}
    monkeypatch.setenv("MOLT_CAPABILITY_TIER", "full")
    monkeypatch.setenv("MOLT_DIFF_CAPABILITIES", "all")
    monkeypatch.setenv("MOLT_CAPABILITIES", "all")
    monkeypatch.setattr(
        verified_subset, "require_current_host", lambda _coordinate: None
    )

    def fake_guarded_completed_process(cmd, **kwargs):
        captured["cmd"] = cmd
        captured["kwargs"] = kwargs
        return subprocess.CompletedProcess(cmd, 0, stdout=None, stderr=None)

    monkeypatch.setattr(
        verified_subset.harness_memory_guard,
        "guarded_completed_process",
        fake_guarded_completed_process,
    )
    summary = tmp_path / "summary.json"
    results = tmp_path / "results.jsonl"
    schedule = tmp_path / "schedule.txt"
    verified_subset.run_differential_suites(
        coordinate,
        projection=projection,
        results_path=results,
        schedule_path=schedule,
        summary_path=summary,
    )

    assert schedule.read_text(encoding="utf-8") == (
        "tests/differential/basic/arith.py\n"
    )
    cmd = captured["cmd"]
    assert cmd[-2:] == ["--files-from", str(schedule)]
    assert cmd[cmd.index("--target") + 1] == backend
    assert cmd[cmd.index("--python-version") + 1] == coordinate.reference_python
    assert cmd[cmd.index("--molt-target-python") + 1] == coordinate.python
    assert coordinate.reference_python != coordinate.python
    env = captured["kwargs"]["env"]
    assert env["MOLT_DIFF_RESULTS_JSONL"] == str(results)
    assert env["MOLT_DIFF_PYTHON"] == verified_subset.sys.executable
    assert env["MOLT_CAPABILITY_TIER"] == "none"
    assert "MOLT_DIFF_CAPABILITIES" not in env
    assert "MOLT_CAPABILITIES" not in env


def test_applicable_expected_failure_can_never_pass_release_conformance() -> None:
    policy = authority.load_verified_subset_policy()
    coordinate = authority.verified_subset_coordinates(policy)[0]
    projection = _one_test_projection(coordinate, expected_failure=True)
    results = [_outcome(coordinate, expected_failure=True)]

    assert not verified_subset.outcomes_pass(results)
    assert projection.closure_record()["expected_failures"] == 1


def test_raw_result_rows_are_joined_with_summary_and_backend(
    tmp_path: Path,
) -> None:
    policy = authority.load_verified_subset_policy()
    coordinate = authority.verified_subset_coordinates(policy)[0]
    projection = _one_test_projection(coordinate)
    outcome = _outcome(coordinate)
    summary, rows = _raw_result_fixture(
        outcome,
        compiler_target_python=coordinate.python,
    )
    results_path = tmp_path / "results.jsonl"
    results_path.write_text(
        "".join(f"{json.dumps(row)}\n" for row in rows),
        encoding="utf-8",
    )

    assert verified_subset._result_outcomes(
        summary=summary,
        results_path=results_path,
        projection=projection,
        coordinate=coordinate,
    ) == [outcome]


def test_raw_result_rows_reject_compiler_target_coordinate_mismatch(
    tmp_path: Path,
) -> None:
    coordinate = authority.verified_subset_coordinates()[0]
    projection = _one_test_projection(coordinate)
    outcome = _outcome(coordinate)
    summary, rows = _raw_result_fixture(
        outcome,
        compiler_target_python="3.99",
    )
    results_path = tmp_path / "results.jsonl"
    results_path.write_text(
        "".join(f"{json.dumps(row)}\n" for row in rows),
        encoding="utf-8",
    )

    with pytest.raises(ValueError, match="compiler target Python drifted"):
        verified_subset._result_outcomes(
            summary=summary,
            results_path=results_path,
            projection=projection,
            coordinate=coordinate,
        )


def test_verify_receipts_requires_every_passing_coordinate_once(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _write_receipts(tmp_path, monkeypatch)
    verified_subset.verify_receipt_closure(
        receipt_root=tmp_path,
        source_sha=SOURCE_SHA,
    )


def test_verify_receipts_byte_verifies_common_inputs_once(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    paths = _write_receipts(tmp_path, monkeypatch)
    original = verified_subset.release_receipt.validate_receipt
    verify_inputs_calls: list[bool] = []
    validations = []
    captures = []
    capture = verified_subset.validate_manifest

    def recording_capture(**kwargs):
        validation = capture(**kwargs)
        captures.append(validation)
        return validation

    def recording_validate_receipt(*args, **kwargs):
        verify_inputs_calls.append(kwargs["verify_inputs"])
        validations.append(kwargs["verified_subset_validation"])
        return original(*args, **kwargs)

    monkeypatch.setattr(
        verified_subset.release_receipt,
        "validate_receipt",
        recording_validate_receipt,
    )
    monkeypatch.setattr(verified_subset, "validate_manifest", recording_capture)

    verified_subset.verify_receipt_closure(
        receipt_root=tmp_path,
        source_sha=SOURCE_SHA,
    )

    assert len(verify_inputs_calls) == len(paths)
    assert verify_inputs_calls == [True, *([False] * (len(paths) - 1))]
    assert len(captures) == 1
    assert all(validation is captures[0] for validation in validations)


@pytest.mark.parametrize(
    ("field", "replacement"),
    [("sha256", "3" * 64), ("size", 0), ("path", "tools/other.py")],
)
def test_verify_receipts_rejects_late_common_input_record_tamper(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    field: str,
    replacement: object,
) -> None:
    paths = _write_receipts(tmp_path, monkeypatch)
    late_path = sorted(paths)[1]
    payload = json.loads(late_path.read_text(encoding="utf-8"))
    payload["inputs"][0][field] = replacement
    late_path.write_text(json.dumps(payload), encoding="utf-8")

    with pytest.raises(ValueError, match="common input records differ"):
        verified_subset.verify_receipt_closure(
            receipt_root=tmp_path,
            source_sha=SOURCE_SHA,
        )


def test_validation_projects_once_per_coordinate_from_one_inventory(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _small_policy(tmp_path)
    load_inventory = test_policy.load_test_inventory
    project = test_policy.project_prepared_coordinate
    inventories = []
    sources_used = []

    def capture(*args, **kwargs):
        inventory = load_inventory(*args, **kwargs)
        inventories.append(inventory)
        return inventory

    def project_once(sources, **kwargs):
        sources_used.append(sources)
        return project(sources, **kwargs)

    monkeypatch.setattr(test_policy, "load_test_inventory", capture)
    monkeypatch.setattr(test_policy, "project_prepared_coordinate", project_once)
    validation = verified_subset.validate_manifest(repo_root=tmp_path)
    for coordinate in validation.coordinates:
        assert validation.projection(coordinate) is validation.projection(coordinate)
    assert len(inventories) == 1
    assert len(sources_used) == len(validation.coordinates)
    assert all(sources is inventories[0].sources for sources in sources_used)


def _small_policy(root: Path) -> authority.VerifiedSubsetPolicy:
    suite = root / "suite"
    suite.mkdir(parents=True)
    (suite / "first.py").write_text("print(1)\n", encoding="utf-8")
    default = authority.load_verified_subset_policy()
    config = root / "config"
    config.mkdir()
    path = config / "verified_subset.toml"
    path.write_text(
        'schema = "molt.verified-subset.v3"\n'
        'build_profiles = ["dev", "release"]\n'
        f"excluded_verification_scopes = {json.dumps(default.excluded_verification_scopes)}\n"
        'differential_suites = [{path="suite", recursive=false, cpython_equivalence_floor=1}]\n',
        encoding="utf-8",
    )
    return authority.load_verified_subset_policy(path)


@pytest.mark.parametrize("mutation", ["add", "delete", "content", "metadata"])
def test_validation_does_not_reuse_stale_source_generations(
    tmp_path: Path,
    mutation: str,
) -> None:
    _small_policy(tmp_path)
    second = tmp_path / "suite" / "second.py"
    second.write_text("print(2)\n", encoding="utf-8")
    before = verified_subset.validate_manifest(repo_root=tmp_path)
    if mutation == "add":
        (second.parent / "third.py").write_text("print(3)\n", encoding="utf-8")
    elif mutation == "delete":
        second.unlink()
    elif mutation == "content":
        second.write_text("print(4)\n", encoding="utf-8")
    else:
        second.write_text("# MOLT_META: min_py=3.14\nprint(2)\n", encoding="utf-8")
    with pytest.raises(ValueError, match="changed|unavailable|could not"):
        before.verify_unchanged()
    after = verified_subset.validate_manifest(repo_root=tmp_path)
    after.verify_unchanged()
    assert before.inventory.sources != after.inventory.sources
    assert before.projections != after.projections


def test_validation_is_bound_to_root_and_exact_coordinate(tmp_path: Path) -> None:
    root = tmp_path / "first"
    _small_policy(root)
    validation = verified_subset.validate_manifest(repo_root=root)
    other = tmp_path / "second"
    _small_policy(other)
    with pytest.raises(ValueError, match="different source root"):
        validation.require_root(other)
    coordinate = validation.coordinates[0]
    with pytest.raises(ValueError, match="outside the captured"):
        validation.projection(replace(coordinate, reference_python="3.12.999"))
    assert verified_subset.validate_manifest(repo_root=other).repo_root == other


def test_policy_capture_parses_and_hashes_one_byte_generation(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    expected = _small_policy(tmp_path)
    path = tmp_path / "config" / "verified_subset.toml"
    capture = authority.capture_stable_regular_file
    reads = []

    def counted(path, **kwargs):
        identity, raw = capture(path, **kwargs)
        reads.append(raw)
        return identity, raw

    monkeypatch.setattr(authority, "capture_stable_regular_file", counted)
    policy, identity = authority.capture_verified_subset_policy(path)
    assert policy == expected
    assert len(reads) == 1
    assert identity.sha256 == hashlib.sha256(reads[0]).hexdigest()
    reads.clear()
    assert authority.load_verified_subset_policy(path) == expected
    assert len(reads) == 1


def test_validation_rejects_policy_generation_drift(tmp_path: Path) -> None:
    _small_policy(tmp_path)
    validation = verified_subset.validate_manifest(repo_root=tmp_path)
    path = tmp_path / "config" / "verified_subset.toml"
    path.write_text(
        path.read_text(encoding="utf-8") + "\n# changed\n", encoding="utf-8"
    )
    with pytest.raises(ValueError, match="policy.*changed"):
        validation.verify_unchanged()
    fresh = verified_subset.validate_manifest(repo_root=tmp_path)
    assert validation.policy == fresh.policy
    assert validation.policy_identity.sha256 != fresh.policy_identity.sha256
    fresh.verify_unchanged()


@pytest.mark.parametrize("when", ["before", "during"])
def test_coordinate_execution_rejects_source_generation_drift(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    when: str,
) -> None:
    _small_policy(tmp_path)
    validation = verified_subset.validate_manifest(repo_root=tmp_path)
    coordinate = validation.coordinates[0]
    source = tmp_path / "suite" / "first.py"
    runs = []
    monkeypatch.setattr(verified_subset, "ROOT", tmp_path)
    monkeypatch.setattr(
        verified_subset.release_receipt,
        "prepare_receipt_destination",
        lambda **_kwargs: None,
    )
    monkeypatch.setattr(verified_subset, "_load_summary", lambda _path: {})
    monkeypatch.setattr(
        verified_subset, "_result_outcomes", lambda **_kwargs: [_outcome(coordinate)]
    )

    def run(*_args, **_kwargs):
        runs.append(True)
        source.write_text("print(2)\n", encoding="utf-8")
        return subprocess.CompletedProcess([], 0)

    monkeypatch.setattr(verified_subset, "run_differential_suites", run)
    if when == "before":
        source.write_text("print(2)\n", encoding="utf-8")
    with pytest.raises(ValueError, match="changed"):
        verified_subset._run_coordinate(
            coordinate=coordinate,
            validation=validation,
            raw_argv=[],
            receipt_path=None,
            source_sha=None,
        )
    assert bool(runs) == (when == "during")


def test_verify_receipts_rejects_duplicate_coordinate(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    paths = _write_receipts(tmp_path, monkeypatch)
    paths[-1].write_bytes(paths[0].read_bytes())
    with pytest.raises(ValueError, match="duplicated"):
        verified_subset.verify_receipt_closure(
            receipt_root=tmp_path,
            source_sha=SOURCE_SHA,
        )


def test_verify_receipts_rejects_failed_coordinate(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    paths = _write_receipts(tmp_path, monkeypatch)
    payload = json.loads(paths[0].read_text(encoding="utf-8"))
    payload["status"] = verified_subset.release_receipt.STATUS_FAIL
    paths[0].write_text(json.dumps(payload), encoding="utf-8")
    with pytest.raises(ValueError, match="receipt status must be PASS"):
        verified_subset.verify_receipt_closure(
            receipt_root=tmp_path,
            source_sha=SOURCE_SHA,
        )


@pytest.mark.parametrize("profile", ["dev", "release"])
@pytest.mark.parametrize("backend", ["native", "llvm", "wasm"])
def test_profiles_are_explicit_and_ambient_overrides_do_not_change_selection(
    monkeypatch, profile, backend
):
    for name in (
        "MOLT_RUNTIME_BUILD_PROFILE",
        "MOLT_RELEASE_CARGO_PROFILE",
        "MOLT_DIFF_BUILD_PROFILE",
        "MOLT_DIFF_STDLIB_PROFILE",
    ):
        monkeypatch.setenv(name, "invalid")
    monkeypatch.setenv("CARGO_PROFILE_RELEASE_OUTPUT_DEBUG_ASSERTIONS", "false")
    env = verified_subset._profile_environment(profile, backend=backend)
    assert "CARGO_PROFILE_RELEASE_OUTPUT_DEBUG_ASSERTIONS" not in env
    assert "MOLT_RUNTIME_BUILD_PROFILE" not in env
    assert "MOLT_DIFF_STDLIB_PROFILE" not in env
    expected = (
        "dev-fast"
        if profile == "dev"
        else "wasm-release"
        if backend == "wasm"
        else "release-output"
    )
    assert (
        verified_subset.execution_profiles(profile, backend=backend)["runtime"]
        == expected
    )


def test_invalid_build_profile_fails_closed():
    with pytest.raises(ValueError, match="build profile"):
        verified_subset.execution_profiles("relase", backend="wasm")


def test_invalid_profile_backend_fails_closed():
    with pytest.raises(ValueError, match="backend"):
        verified_subset.execution_profiles("release", backend="unknown")


def test_receipt_closure_rejects_a_different_requested_build_profile(
    tmp_path, monkeypatch
):
    _write_receipts(tmp_path, monkeypatch, build_profile="dev")
    with pytest.raises(ValueError, match="profile differs"):
        verified_subset.verify_receipt_closure(
            receipt_root=tmp_path, source_sha=SOURCE_SHA, build_profile="release"
        )


def test_generated_theorem_programs_are_required_without_counting_package_fixture():
    validation = verified_subset.validate_manifest()
    suite = next(
        item
        for item in validation.policy.suites
        if item.path.endswith("generated_from_proofs")
    )
    assert suite.cpython_equivalence_floor == 3
    generated = [
        source
        for source in validation.inventory.sources
        if "/generated_from_proofs/" in source.path
    ]
    assert sum(source.metadata.source_role == "program" for source in generated) == 3
    assert sum(source.metadata.source_role == "fixture" for source in generated) == 1
    for projection in validation.projections:
        programs = [
            test
            for test in projection.applicable
            if "/generated_from_proofs/" in test.path
        ]
        assert len(programs) == 3
        fixture = next(
            test
            for test in projection.excluded
            if test.path.endswith("generated_from_proofs/__init__.py")
        )
        assert fixture.exclusion_reason == "inert fixture source"


@pytest.mark.parametrize("backend", ["llvm", "native"])
def test_process_backend_identity_never_probes_node(backend, monkeypatch):
    coordinate = next(
        cell
        for cell in authority.verified_subset_coordinates()
        if cell.backend == backend
    )

    def unexpected_probe(*args, **kwargs):
        raise AssertionError("process backend must not use Node identity")

    # A tripwire must catch this call from any module, so it stays process-wide.
    # Only this thread meets the fake; other threads reach the real function.
    monkeypatch.setattr(
        shutil, "which", current_thread_only(unexpected_probe, shutil.which)
    )
    assert verified_subset._backend_identity(coordinate) == {
        "backend": backend,
        "runner": "process",
    }


def test_backend_identity_rejects_unknown_backend_before_probe(monkeypatch):
    coordinate = replace(authority.verified_subset_coordinates()[0], backend="unknown")

    def unexpected_probe(*args, **kwargs):
        raise AssertionError("unknown backend must fail before tool discovery")

    # A tripwire must catch this call from any module, so it stays process-wide.
    # Only this thread meets the fake; other threads reach the real function.
    monkeypatch.setattr(
        shutil, "which", current_thread_only(unexpected_probe, shutil.which)
    )
    with pytest.raises(ValueError, match="unsupported verified-subset backend"):
        verified_subset._backend_identity(coordinate)


@pytest.mark.parametrize("profile", [None, "dev", "release"])
def test_receipt_closure_accepts_exact_selected_profile(
    tmp_path, monkeypatch, capsys, profile
):
    paths = _write_receipts(tmp_path, monkeypatch, build_profile=profile)
    assert len(paths) == (144 if profile is None else 72)
    args = [
        "verify-receipts",
        "--receipt-root",
        str(tmp_path),
        "--source-sha",
        SOURCE_SHA,
    ]
    if profile is not None:
        args.extend(["--build-profile", profile])
    assert verified_subset.main(args) == 0
    assert capsys.readouterr().out == (
        f"verified subset receipts: OK source_sha={SOURCE_SHA} "
        f"coordinates={len(paths)}\n"
    )


@pytest.mark.parametrize("profile", ["dev", "release"])
def test_selected_profile_closure_rejects_missing_receipt(
    tmp_path, monkeypatch, profile
):
    paths = _write_receipts(tmp_path, monkeypatch, build_profile=profile)
    paths[-1].unlink()
    with pytest.raises(ValueError, match="count is not exact"):
        verified_subset.verify_receipt_closure(
            receipt_root=tmp_path, source_sha=SOURCE_SHA, build_profile=profile
        )


@pytest.mark.parametrize("profile", ["dev", "release"])
def test_selected_profile_closure_rejects_duplicate_receipt(
    tmp_path, monkeypatch, profile
):
    paths = _write_receipts(tmp_path, monkeypatch, build_profile=profile)
    paths[-1].write_bytes(paths[0].read_bytes())
    with pytest.raises(ValueError, match="duplicated"):
        verified_subset.verify_receipt_closure(
            receipt_root=tmp_path, source_sha=SOURCE_SHA, build_profile=profile
        )


def test_selected_profile_closure_rejects_unfiltered_tree(tmp_path, monkeypatch):
    _write_receipts(tmp_path, monkeypatch)
    with pytest.raises(ValueError, match="extra files"):
        verified_subset.verify_receipt_closure(
            receipt_root=tmp_path, source_sha=SOURCE_SHA, build_profile="dev"
        )
