"""Explicit synthetic receipt inputs; native execution is supplied by integration tests.

The synthetic fixture replaces only runner._COMMANDS.run for exact issued native
verify requests. Python validators, CAS bytes, policy binding, stream hashing and
custody digests remain real. These inputs are never product/native proof receipts.
"""

from __future__ import annotations

from collections.abc import Callable, Iterator, Mapping
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from functools import partial, wraps
import inspect
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sqlite3
import sys
import time
from types import SimpleNamespace
from typing import NoReturn, Protocol

import pytest

from molt.exact_json import canonical_json_sha256
from molt.cli.cargo_environment_inputs import CargoEnvironmentInputs
from molt.process_environment import ProcessEnvironment
from tests.process_guard_common import run_guarded_test_process
from tests.python_environment_test_support import (
    environment_location_manifest,
    realized_environment_manifest,
    runtime_identity_manifest,
)
from tools.proof_queue_pkg import (
    command_admission,
    command_identity,
    custody_cas,
    cargo_output_layout,
    cli,
    guarded_execution,
    supervisor_generation,
    state,
    execution_custody,
    execution_environment,
    execution_receipt_details,
    process_image_capture,
    runner,
    supervisor_custody,
    toolchain_capture,
)


class _VerifiedPrelaunchRefusal(BaseException):
    """The ineligible branch has proved its complete prelaunch contract.

    A ``BaseException`` so that no ``except Exception`` in a test body can
    swallow it and let the body continue past a launch that never happened.
    """

    def __init__(
        self,
        refusals: tuple[
            supervisor_custody.SupervisorPrelaunchRefused
            | execution_custody.LiveCustodyUnavailable,
            ...,
        ],
    ) -> None:
        super().__init__(refusals)
        self.refusals = refusals


def report_refused_cell(
    refusals: tuple[
        supervisor_custody.SupervisorPrelaunchRefused
        | execution_custody.LiveCustodyUnavailable,
        ...,
    ],
) -> NoReturn:
    """End a refused real-execution test as skipped or failed, never passed.

    The payload never ran, so a pass would be vacuous (HF-552). The native
    capability is the one authority for which cells exist: a backend that
    lacks an authority the mode needs declares an unsupported cell, reported
    as a skip with the native reason. A refusal from a backend that holds
    every authority is the host refusing a qualified cell, and fails.
    """
    assert refusals, "a refused cell needs a verified refusal"
    qualified = []
    for refusal in refusals:
        if isinstance(refusal, supervisor_custody.SupervisorPrelaunchRefused):
            if not refusal.missing_authorities:
                qualified.append(str(refusal))
        elif not isinstance(refusal, execution_custody.LiveCustodyUnavailable):
            raise TypeError("unknown prelaunch refusal type")
    if qualified:
        pytest.fail(
            "qualified native process-closure backend refused before launch: "
            + "; ".join(qualified),
            pytrace=False,
        )
    pytest.skip("; ".join(dict.fromkeys(str(refusal) for refusal in refusals)))


def assert_prelaunch_refusal(
    returncode: int, result_path: Path, *, queue_terminal: bool = False
) -> (
    supervisor_custody.SupervisorPrelaunchRefused
    | execution_custody.LiveCustodyUnavailable
    | None
):
    """Validate the exact input-custody or native-process prelaunch refusal."""
    record = json.loads(result_path.read_text(encoding="utf-8"))
    if "live_custody_capability" in record:
        capability = record["live_custody_capability"]
        # The closed decoder rejects an unknown reason code, a foreign or
        # supported platform and any other shape.
        try:
            refusal = execution_custody.LiveCustodyUnavailable.decode(
                capability, expected_platform=sys.platform
            )
        except ValueError as exc:
            raise AssertionError(f"not a live custody refusal: {exc}") from exc
        assert "supervisor_capability" not in record
    else:
        capability = record.get("supervisor_capability")
        if capability is None:
            return None
        envelope = record["envelope"]
        mode = (
            "leaf"
            if envelope["process_closure"]["descendants"] == "forbidden"
            else "declared-tree"
        )
        with pytest.raises(supervisor_custody.SupervisorPrelaunchRefused) as caught:
            supervisor_custody.decode_supervisor_capability(
                capability,
                mode=mode,
                context="prelaunch",
                expected_platform={"win32": "windows", "darwin": "macos"}.get(
                    sys.platform, sys.platform
                ),
            )
        refusal = caught.value
    assert returncode == 2
    assert record["phase"] == "failed"
    assert record["command_started"] is False
    refusal_type = type(refusal)
    assert record["error"] == (
        f"{refusal_type.__module__}.{refusal_type.__qualname__}: {refusal}"
    )
    assert capability["admission"]["state"] == "ineligible"
    assert capability["admission"]["reason"]
    if queue_terminal:
        context = record["receipt_context"]
        assert context["schema"] == state.UNATTESTED_RECEIPT_CONTEXT_SCHEMA
        assert context["status"] == "non-evidence"
        assert context["queue_terminal"]["status"] == "failed"
        assert context["queue_terminal"]["command_returncode"] is None
        assert context["queue_terminal"]["execution_error"] == record["error"]
        assert "terminal_evidence_sha256" not in context
        assert "execution_custody_sha256" not in context
        assert "process_supervisor" not in context
        assert "command_transcript" not in context
    else:
        assert "receipt_context" not in record
    assert "command_returncode" not in record
    assert "live_command_transcript" not in record
    assert "cargo_cache_publication" not in record
    for path in (
        *command_identity.execution_transcript_paths(result_path).values(),
        result_path.with_suffix(".supervisor-policy.json"),
        result_path.with_suffix(".supervisor-receipt.json"),
    ):
        assert not path.exists(), path
    assert not list(result_path.parent.glob("*.events.*.jsonl"))
    return refusal


@contextmanager
def admitted_live_custody(
    monitor: execution_custody.LiveCustodyMonitor,
) -> Iterator[execution_custody.LiveCustodyMonitor]:
    """Arm ``monitor`` for a real-watcher test, or end it as a refused cell.

    On a platform without an admitted watcher the monitor must refuse with
    the typed reason before any watcher thread or fence directory exists;
    the test then skips with that reason and never passes (HF-552).
    """
    try:
        monitor.__enter__()
    except execution_custody.LiveCustodyUnavailable as refusal:
        assert not execution_custody.live_custody_platform_supported(sys.platform)
        assert refusal.reason in execution_custody.LIVE_CUSTODY_REFUSAL_REASONS
        assert monitor._thread is None
        assert monitor._cookie_root is None
        receipt = monitor.receipt()
        assert receipt["state"] == "CREATED" and receipt["stable"] is False
        report_refused_cell((refusal,))
    try:
        yield monitor
    finally:
        monitor.__exit__(None, None, None)


@pytest.fixture
def proof_queue_execution_capability(monkeypatch: pytest.MonkeyPatch) -> None:
    """Keep real execution; a refusal ends the test through the refused cell.

    Refusal replaces success-only assertions with the shared refusal contract,
    then ``report_refused_cell`` skips or fails the test; it never passes.
    Queue calls finish terminal publication before inspection. No host-name
    selection or successful synthetic execution is involved.
    """
    execute = guarded_execution.execute_guarded_request
    queue_main = cli.main
    queue_depth = 0

    def execute_request(request_path: Path) -> int:
        returncode = execute(request_path)
        if queue_depth == 0:
            request = json.loads(request_path.read_text(encoding="utf-8"))
            refusal = assert_prelaunch_refusal(returncode, Path(request["result_path"]))
            if refusal is not None:
                raise _VerifiedPrelaunchRefusal((refusal,))
        return returncode

    def queue_call(argv: list[str]) -> int:
        nonlocal queue_depth
        queue_depth += 1
        try:
            returncode = queue_main(argv)
        finally:
            queue_depth -= 1
        if "--db" not in argv:
            return returncode
        database = Path(argv[argv.index("--db") + 1])
        if not database.exists():
            return returncode
        with sqlite3.connect(database) as connection:
            connection.row_factory = sqlite3.Row
            rows = list(connection.execute("SELECT * FROM proof_runs"))
        refusals: list[
            supervisor_custody.SupervisorPrelaunchRefused
            | execution_custody.LiveCustodyUnavailable
        ] = []
        for row in rows:
            _, result_path = command_identity.execution_record_paths(
                Path(row["log_path"])
            )
            if not result_path.exists():
                continue
            refusal = assert_prelaunch_refusal(
                row["returncode"], result_path, queue_terminal=True
            )
            if refusal is not None:
                assert returncode == 2
                assert row["status"] == "failed"
                context = json.loads(row["receipt_context_json"])
                record = json.loads(result_path.read_text(encoding="utf-8"))
                assert context == record["receipt_context"]
                refusals.append(refusal)
        if refusals:
            assert all(row["status"] != "passed" for row in rows)
            raise _VerifiedPrelaunchRefusal(tuple(refusals))
        return returncode

    monkeypatch.setattr(guarded_execution, "execute_guarded_request", execute_request)
    monkeypatch.setattr(cli, "main", queue_call)


def capability_aware_proof_execution(test: Callable) -> Callable:
    """Run the original body; a verified refusal is a refused cell, not a pass."""

    @wraps(test)
    def run_test(*args: object, **kwargs: object) -> None:
        kwargs.pop("proof_queue_execution_capability")
        try:
            test(*args, **kwargs)
        except _VerifiedPrelaunchRefusal as verified:
            report_refused_cell(verified.refusals)

    signature = inspect.signature(test)
    run_test.__signature__ = signature.replace(
        parameters=[
            *signature.parameters.values(),
            inspect.Parameter(
                "proof_queue_execution_capability", inspect.Parameter.KEYWORD_ONLY
            ),
        ]
    )
    return run_test


def uv_minor_version_link(link: Path, release: Path) -> Path:
    """Link a minor version to its patch release the way uv does (HF-541).

    uv installs ``cpython-3.12.15-<platform>`` and links
    ``cpython-3.12-<platform>`` to it: a directory symlink on POSIX and a
    junction on Windows. A venv made through the link keeps that spelling in
    ``pyvenv.cfg`` and in its interpreter's base selector.
    """
    link.parent.mkdir(parents=True, exist_ok=True)
    if os.name == "nt":
        import _winapi

        _winapi.CreateJunction(str(release), str(link))
    else:
        link.symlink_to(release, target_is_directory=True)
    return link


def create_minor_version_link_venv(root: Path) -> Path:
    """Create a venv whose base selector runs through a uv minor-version link.

    The link names this interpreter's own resolved installation, so the
    fixture copies and writes no installation bytes. Returns the launcher.
    """
    release = Path(sys.base_prefix).resolve(strict=True)
    version = f"{sys.version_info.major}.{sys.version_info.minor}"
    link = uv_minor_version_link(root / "python" / f"cpython-{version}-host", release)
    base = Path(getattr(sys, "_base_executable", None) or sys.executable)
    selector = link / base.resolve(strict=True).relative_to(release)
    environment = root / "venv"
    completed = run_guarded_test_process(
        [str(selector), "-I", "-B", "-m", "venv", "--without-pip", str(environment)],
        timeout=120,
    )
    if completed.returncode != 0:
        raise RuntimeError(f"minor-version link venv failed: {completed.stderr}")
    return environment / ("Scripts/python.exe" if os.name == "nt" else "bin/python")


class ReceiptCustodyFactory(Protocol):
    def __call__(
        self,
        directory: Path,
        toolchains: dict[str, object],
        *,
        nonce: str = "a" * 64,
        descendants: str = "forbidden",
        environment: dict[str, str] | None = None,
        supervisor_artifact_root: Mapping[str, object] | None = None,
    ) -> tuple[dict[str, object], dict[str, object], dict[str, object]]: ...


def synthetic_python_toolchain(directory: Path) -> dict[str, object]:
    """Use validated environment/location shapes and real owned fixture bytes."""
    prefix = directory / "synthetic-python"
    prefix.mkdir(exist_ok=True)
    executable = prefix / "python-fixture.bin"
    executable.write_bytes(b"synthetic interpreter image; never executed\n")
    executable = executable.resolve(strict=True)
    environment = realized_environment_manifest(runtime_identity_manifest(), [])
    location = environment_location_manifest(
        prefix=prefix.resolve(),
        selected_executable=executable,
        base_executable=executable,
        base_executable_selector=executable,
        roots=[prefix.resolve()],
        external_roots=[],
        file_paths=[executable],
    )
    image = process_image_capture.capture_image("python", executable)
    material = {
        "schema": "molt.proof-python-toolchain.v3",
        "identity_kind": "synthetic-test-input",
        "location": location,
        "environment": environment,
        "file_custody": [
            {
                "path": str(executable),
                "size": executable.stat().st_size,
                "sha256": image["sha256"],
            }
        ],
        "process_images": [image],
        "inventory_profile": {"total_s": 0.0},
    }
    return {**material, "identity_sha256": canonical_json_sha256(material)}


def _rehash(
    row: Mapping[str, object],
) -> tuple[str, str | None, int | None, str | None]:
    raw_path = row.get("path")
    expected = row.get("sha256")
    if not isinstance(raw_path, str) or not isinstance(expected, str):
        return str(raw_path), None, None, "malformed-row"
    path = Path(raw_path)
    try:
        stat = path.stat()
        with path.open("rb") as stream:
            actual = hashlib.file_digest(stream, "sha256").hexdigest()
    except OSError as exc:
        return raw_path, None, None, type(exc).__name__
    return raw_path, actual, stat.st_size, None


def scalar_capture_verification(
    reference: Mapping[str, object], *, workers: int, cas_root: Path
) -> dict[str, object]:
    payload = toolchain_capture.load_capture(reference, cas_root=cas_root)
    return _scalar_observations(payload["files"], reference["semantic_sha256"], workers)


def _scalar_observations(
    rows: list[dict[str, object]], capture_digest: object, workers: int
) -> dict[str, object]:
    started = time.perf_counter()
    if workers < 1:
        raise ValueError("toolchain verification workers must be positive")
    with ThreadPoolExecutor(max_workers=workers) as executor:
        actual = list(executor.map(_rehash, rows))
    mismatches: list[dict[str, object]] = []
    bytes_hashed = 0
    for row, (path, digest, size, error) in zip(rows, actual, strict=True):
        assert isinstance(row, Mapping)
        if isinstance(size, int):
            bytes_hashed += size
        expected_size = row.get("size")
        if (
            error is not None
            or digest != row.get("sha256")
            or (isinstance(expected_size, int) and size != expected_size)
        ):
            mismatches.append(
                {
                    "path": path,
                    "expected_sha256": row.get("sha256"),
                    "actual_sha256": digest,
                    "expected_size": expected_size,
                    "actual_size": size,
                    "error": error,
                }
            )
    material = {
        "capture_semantic_sha256": capture_digest,
        "verified_file_count": len(rows),
        "bytes_hashed": bytes_hashed,
        "mismatches": mismatches,
    }
    return {
        "schema": toolchain_capture.VERIFICATION_SCHEMA,
        **material,
        "stable": not mismatches,
        "verification_s": time.perf_counter() - started,
        "identity_sha256": hashlib.sha256(
            json.dumps(material, sort_keys=True, separators=(",", ":")).encode()
        ).hexdigest(),
    }


@pytest.fixture
def synthetic_receipt_custody(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> ReceiptCustodyFactory:
    """No launch/build: fake only exact native verification of issued fixtures."""
    binary = tmp_path / "synthetic-supervisor.bin"
    binary.write_bytes(b"synthetic supervisor image; never executed\n")
    required_environment = {"MOLT_TEST_SUPERVISOR_REQUIRED": "1"}
    issued: dict[str, tuple[tuple[str, ...], bytes, bytes]] = {}

    def issue(command: list[str]) -> None:
        assert command[1:3] == ["run", "--policy"] and command[4] == "--receipt"
        policy_path, receipt_path = Path(command[3]), Path(command[5])
        policy = json.loads(policy_path.read_text(encoding="utf-8"))
        events = b'{"kind":"synthetic-test-event"}\n'
        event_digest = hashlib.sha256(events).hexdigest()
        event_path = receipt_path.with_name(
            f"{receipt_path.name}.events.{event_digest}.jsonl"
        )
        event_path.write_bytes(events)
        receipt = {
            "schema": supervisor_custody.SUPERVISOR_RECEIPT_SCHEMA,
            "complete": True,
            "state": "COMPLETE",
            "root_exit_code": 0,
            # This is the explicitly faked native verifier boundary, not a
            # process observation or an assertion that the synthetic log replays.
            "capability": {
                "schema": supervisor_custody.SUPERVISOR_CAPABILITY_SCHEMA,
                "platform": {"win32": "windows", "darwin": "macos"}.get(
                    sys.platform, sys.platform
                ),
                "mode": policy["mode"],
                "backend": "synthetic-test-backend",
                "admission": {
                    "state": "admitted",
                    "root_stable_process_id": "synthetic:test-root",
                    "root_create_sequence": 1,
                    "initial_image_sequence": 2,
                },
                "pre_entry_exec_authority": True,
                "pre_entry_process_create_authority": True,
                "recursive_descendant_authority": True,
                "required_environment": required_environment,
            },
            "nonce_sha256": hashlib.sha256(policy["nonce"].encode()).hexdigest(),
            "event_log": {
                "schema": supervisor_custody.SUPERVISOR_EVENT_LOG_SCHEMA,
                "file": event_path.name,
                "count": 1,
                "bytes": len(events),
                "sha256": hashlib.sha256(events).hexdigest(),
            },
        }
        supervisor_custody._atomic_json(receipt_path, receipt)
        verify = (command[0], "verify", *command[2:])
        issued[str(receipt_path)] = (
            verify,
            policy_path.read_bytes(),
            receipt_path.read_bytes(),
        )

    def verify(command, *, check, capture_output, text, encoding):
        # The runner decodes the verifier's exact-JSON response as UTF-8 on
        # every console code page; the fake holds that contract explicitly.
        assert check is False and capture_output is True and text is True
        assert encoding == "utf-8"
        assert len(command) == 8 and command[1:3] == ["verify", "--policy"]
        assert command[4] == "--receipt"
        expected = issued.get(command[5])
        assert expected is not None, "unissued synthetic native verification request"
        exact, policy_bytes, receipt_bytes = expected
        assert tuple(command[:6]) == exact and command[6] == "--capture"
        capture = Path(command[7])
        request = json.loads(capture.read_bytes())
        assert request["nonce"] == json.loads(policy_bytes)["nonce"]
        supervisor_custody._atomic_json(
            capture.with_suffix(".result.json"),
            _scalar_observations(
                request["frozen"],
                request["capture_semantic_sha256"],
                request["workers"],
            ),
        )
        unchanged = (Path(command[3]).read_bytes(), Path(command[5]).read_bytes()) == (
            policy_bytes,
            receipt_bytes,
        )
        capability = json.loads(receipt_bytes)["capability"]
        return subprocess.CompletedProcess(
            command,
            0 if unchanged else 1,
            json.dumps(
                {
                    "capability": capability,
                    "receipt_sha256": hashlib.sha256(receipt_bytes).hexdigest(),
                    "receipt_bytes": len(receipt_bytes),
                    "policy_input_sha256": hashlib.sha256(policy_bytes).hexdigest(),
                    "policy_input_bytes": len(policy_bytes),
                    "native_custody_valid": True,
                    "journal_coverage_valid": True,
                }
            ),
            "",
        )

    monkeypatch.setattr(runner, "_COMMANDS", SimpleNamespace(run=verify))
    return partial(
        publish_receipt_custody,
        supervisor_binary=binary,
        execute_supervisor=issue,
        required_environment=required_environment,
    )


def publish_receipt_custody(
    directory: Path,
    toolchains: dict[str, object],
    *,
    supervisor_binary: Path,
    execute_supervisor: Callable[[list[str]], None],
    required_environment: Mapping[str, str] | None = None,
    nonce: str = "a" * 64,
    descendants: str = "forbidden",
    environment: dict[str, str] | None = None,
    supervisor_artifact_root: Mapping[str, object] | None = None,
) -> tuple[dict[str, object], dict[str, object], dict[str, object]]:
    summaries, artifact, telemetry = toolchain_capture.publish_capture(
        directory / "custody-cas", toolchains
    )
    verification = scalar_capture_verification(
        artifact, workers=1, cas_root=directory / "custody-cas"
    )
    binary_artifact = custody_cas.put_file(
        directory / "custody-cas",
        supervisor_binary,
        logical_name=supervisor_binary.name,
        executable=True,
    ).as_dict()
    binary = Path(str(binary_artifact["path"])).resolve(strict=True)
    command = [str(binary), "capability", "leaf"]
    root_role, fixed_images = supervisor_custody._supervisor_fixed_images(
        toolchains,
        {},
        command,
    )
    policy = {
        "schema": supervisor_custody.SUPERVISOR_POLICY_SCHEMA,
        "nonce": nonce,
        "mode": "leaf" if descendants == "forbidden" else "declared-tree",
        "cwd": str(directory.resolve()),
        "command": command,
        "environment": supervisor_custody.bind_required_environment(
            environment or {}, required_environment or {}
        ).child_block(),
        "root_role": root_role,
        "fixed_images": fixed_images,
        "derived_roots": [],
    }
    policy_path = directory / "synthetic-supervisor-policy.json"
    receipt_path = directory / "synthetic-supervisor-receipt.json"
    supervisor_custody.publish_supervisor_policy(policy_path, policy)
    execute_supervisor(
        [
            str(binary),
            "run",
            "--policy",
            str(policy_path),
            "--receipt",
            str(receipt_path),
        ]
    )
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    event_artifact = supervisor_custody._publish_supervisor_event_artifact(
        receipt_path=receipt_path,
        receipt=receipt,
        cas_root=directory / "custody-cas",
    )
    capture = {
        "schema": "molt.proof-toolchain-custody.v1",
        "artifact": artifact,
        "verification": verification,
        "telemetry": {"capture": telemetry},
    }
    toolchain_custody = {
        "capture_semantic_sha256": artifact["semantic_sha256"],
        "verification_identity_sha256": verification["identity_sha256"],
        "identical": True,
    }
    provision_layout = cargo_output_layout.CargoOutputLayout.create(
        result_root=directory, supervisor_artifact_root=supervisor_artifact_root
    )
    provision_target = provision_layout.supervisor_target
    generation_inputs = {
        "profile": "release",
        "synthetic_fixture": True,
        "cargo_environment": CargoEnvironmentInputs.capture(
            ProcessEnvironment({}), (), local_unit_count=1
        ).to_dict(),
    }
    generation = {
        "schema": custody_cas.ARTIFACT_SCHEMA,
        "kind": supervisor_generation.GENERATION_SCHEMA,
        "inputs": generation_inputs,
        "input_sha256": canonical_json_sha256(generation_inputs),
        "build_target_dir": str(provision_target),
        "binary": {
            "sha256": binary_artifact["sha256"],
            "size_bytes": binary_artifact["size_bytes"],
            "name": binary.name,
        },
        "freshness_authority": "cargo-build-locked",
    }
    supervisor = {
        "schema": "molt.proof-process-supervision.v1",
        "binary": command_identity._file_identity(binary),
        "binary_artifact": binary_artifact,
        "policy": command_identity._file_identity(policy_path),
        "receipt": receipt,
        "receipt_file": command_identity._file_identity(receipt_path),
        "event_artifact": event_artifact,
        "supervisor_returncode": 0,
        "required_environment": dict(required_environment or {}),
        "provision_telemetry": {
            "schema": supervisor_generation.PROVISION_SCHEMA,
            "build_target_dir": str(provision_target),
            "build_output_sha256": binary_artifact["sha256"],
            "build_output_size_bytes": binary_artifact["size_bytes"],
            "generation_artifact": custody_cas.put_json(
                directory / "custody-cas", generation
            ).as_dict(),
        },
    }
    return (
        summaries,
        toolchain_custody,
        {
            "capture": capture,
            "supervisor": supervisor,
            "supervisor_artifact_root": provision_layout.supervisor_artifact_root,
        },
    )


def synthetic_live_custody(directory: Path) -> dict[str, object]:
    raw = {
        "schema": execution_custody.LIVE_CUSTODY_RECEIPT_SCHEMA,
        "watch_roots": 0,
        "events": [],
        "apparatus_events": [],
        "errors": [],
        "state": "DRAINED",
        "lifecycle": ["CREATED", "ARMED", "DRAINING", "DRAINED"],
        "stable": True,
    }
    raw["identity_sha256"] = execution_custody.live_custody_identity_sha256(
        events=[],
        apparatus_events=[],
        errors=[],
        state=raw["state"],
        lifecycle=["CREATED", "ARMED", "DRAINING", "DRAINED"],
    )
    return supervisor_custody._publish_live_custody_receipt(
        raw, cas_root=directory / "custody-cas"
    )


def assert_execution_context_rejects_substitutions(
    tmp_path: Path,
    custody_factory: ReceiptCustodyFactory,
) -> None:
    execution_path = tmp_path / "run.execution.json"
    stdout_path = execution_path.with_suffix(".stdout.bin")
    stderr_path = execution_path.with_suffix(".stderr.bin")
    stdout_path.write_bytes(b"1 passed in 0.01s\n")
    stderr_path.write_bytes(b"")
    transcript = {
        "stdout": command_identity._transcript_identity(stdout_path),
        "stderr": command_identity._transcript_identity(stderr_path),
    }
    transcript["identity_sha256"] = hashlib.sha256(
        json.dumps(transcript, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()
    envelope = command_admission.envelope_for_command([sys.executable, "-c", "pass"])
    synthetic_toolchains, compact_custody, v3 = custody_factory(
        tmp_path,
        {"python": synthetic_python_toolchain(tmp_path)},
        environment={"MOLT_TEST_VALUE": "alpha"},
    )
    supervisor_policy_path = Path(str(v3["supervisor"]["policy"]["path"]))
    supervisor_policy = json.loads(supervisor_policy_path.read_text(encoding="utf-8"))
    required_environment = v3["supervisor"]["required_environment"]
    assert isinstance(required_environment, dict)
    context: dict[str, object] = {
        "run_id": "run-one",
        "execution_nonce_sha256": hashlib.sha256(("a" * 64).encode()).hexdigest(),
        "command_envelope": envelope,
        "supervisor_artifact_root": v3["supervisor_artifact_root"],
        "command_transcript": transcript,
        "toolchains": synthetic_toolchains,
        "toolchain_custody": compact_custody,
        "toolchain_capture": v3["capture"],
        "live_input_custody": synthetic_live_custody(tmp_path),
        "child_process_custody": {
            "policy": {"descendants": "forbidden", "derived_roots": []},
            "receipt": {
                "schema": execution_custody.CHILD_CUSTODY_RECEIPT_SCHEMA,
                "broker_complete": True,
                "events": [],
                "errors": [],
                "violations": [],
            },
        },
        "process_supervisor": v3["supervisor"],
        "exact_command_sha256": hashlib.sha256(
            json.dumps(supervisor_policy["command"], separators=(",", ":")).encode()
        ).hexdigest(),
        "execution_environment": {
            "prelaunch": {
                "passed_names": sorted(
                    supervisor_policy["environment"], key=str.casefold
                ),
                **(
                    {
                        "supervisor_owned_names": sorted(
                            required_environment or {}, key=str.casefold
                        )
                    }
                    if required_environment
                    else {}
                ),
                "identity_sha256": "e" * 64,
                "canonical_values_sha256": (
                    execution_environment._canonical_environment_sha256(
                        supervisor_policy["environment"]
                    )
                ),
            },
            "postcompletion_identity_sha256": "e" * 64,
            "identical": True,
            "executable_inputs": {
                "prelaunch": {},
                "postcompletion_sha256": supervisor_custody._canonical_payload_sha256(
                    {}
                ),
                "identical": True,
            },
        },
        "custody_authorities": {
            "prelaunch": [],
            "postcompletion_sha256": supervisor_custody._canonical_payload_sha256([]),
            "identical": True,
        },
        "derived_root_custody": {"prelaunch": [], "policy_roots": []},
        "source_custody": {"row_cwd": supervisor_policy["cwd"]},
    }
    context = execution_receipt_details.compact_context(
        context, cas_root=tmp_path / "custody-cas"
    )
    context["execution_custody_sha256"] = supervisor_custody.execution_custody_sha256(
        context, run_id="run-one", returncode=0
    )
    runner._validated_execution_context(
        context,
        supervisor_artifact_root=context.get("supervisor_artifact_root", {}),
        execution_path=execution_path,
        envelope=envelope,
        run_id="run-one",
        execution_nonce="a" * 64,
        returncode=0,
    )
    expected_supervisor_root = context["supervisor_artifact_root"]
    context["supervisor_artifact_root"] = {
        **expected_supervisor_root,
        "path": str(tmp_path / "substituted-storage"),
    }
    context["execution_custody_sha256"] = supervisor_custody.execution_custody_sha256(
        context, run_id="run-one", returncode=0
    )
    with pytest.raises(ValueError, match="supervisor artifact root substitution"):
        runner._validated_execution_context(
            context,
            execution_path=execution_path,
            envelope=envelope,
            run_id="run-one",
            execution_nonce="a" * 64,
            returncode=0,
            supervisor_artifact_root=expected_supervisor_root,
        )
    context["supervisor_artifact_root"] = expected_supervisor_root
    context["execution_custody_sha256"] = supervisor_custody.execution_custody_sha256(
        context, run_id="run-one", returncode=0
    )
    original_live_custody = context["live_input_custody"]
    for apparatus in (None, "unrecognized-operational-lock"):
        event = {"action": "inotify:0x8", "path": str(tmp_path / ".lock")}
        if apparatus is not None:
            event["apparatus"] = apparatus
        forged = {
            "schema": execution_custody.LIVE_CUSTODY_RECEIPT_SCHEMA,
            "watch_roots": 1,
            "events": [],
            "apparatus_events": [event],
            "errors": [],
            "state": "DRAINED",
            "lifecycle": ["CREATED", "ARMED", "DRAINING", "DRAINED"],
            "stable": True,
        }
        forged["identity_sha256"] = execution_custody.live_custody_identity_sha256(
            events=[],
            apparatus_events=[event],
            errors=[],
            state="DRAINED",
            lifecycle=forged["lifecycle"],
        )
        context["live_input_custody"] = (
            supervisor_custody._publish_live_custody_receipt(
                forged, cas_root=tmp_path / "custody-cas"
            )
        )
        context["execution_custody_sha256"] = (
            supervisor_custody.execution_custody_sha256(
                context, run_id="run-one", returncode=0
            )
        )
        with pytest.raises(
            ValueError, match="environment lock event differs from captured owners"
        ):
            runner._validated_execution_context(
                context,
                supervisor_artifact_root=context.get("supervisor_artifact_root", {}),
                execution_path=execution_path,
                envelope=envelope,
                run_id="run-one",
                execution_nonce="a" * 64,
                returncode=0,
            )
    # A bound but unstable receipt is refused with the input that moved (HF-169).
    moved = {"action": "modified", "path": str(tmp_path / "repo" / "tracked.txt")}
    unstable = {
        "schema": execution_custody.LIVE_CUSTODY_RECEIPT_SCHEMA,
        "watch_roots": 1,
        "events": [moved],
        "apparatus_events": [],
        "errors": [],
        "state": "DRAINED",
        "lifecycle": ["CREATED", "ARMED", "DRAINING", "DRAINED"],
        "stable": False,
    }
    unstable["identity_sha256"] = execution_custody.live_custody_identity_sha256(
        events=[moved],
        apparatus_events=[],
        errors=[],
        state="DRAINED",
        lifecycle=unstable["lifecycle"],
    )
    context["live_input_custody"] = supervisor_custody._publish_live_custody_receipt(
        unstable, cas_root=tmp_path / "custody-cas"
    )
    context["execution_custody_sha256"] = supervisor_custody.execution_custody_sha256(
        context, run_id="run-one", returncode=0
    )
    with pytest.raises(ValueError) as unstable_refusal:
        runner._validated_execution_context(
            context,
            supervisor_artifact_root=context.get("supervisor_artifact_root", {}),
            execution_path=execution_path,
            envelope=envelope,
            run_id="run-one",
            execution_nonce="a" * 64,
            returncode=0,
        )
    assert str(unstable_refusal.value) == (
        "guarded receipt live input custody is unstable: state=DRAINED; "
        f"1 input event(s): modified {moved['path']}"
    )
    context["live_input_custody"] = original_live_custody
    context["execution_custody_sha256"] = supervisor_custody.execution_custody_sha256(
        context, run_id="run-one", returncode=0
    )
    original_verifier = runner._COMMANDS.run
    for substituted_field in ("receipt_sha256", "receipt_bytes"):
        # Preserve the real/issued verifier invocation and valid capability;
        # replace only the byte witness at that external response boundary.
        def mismatched_verifier(command, **kwargs):
            result = original_verifier(command, **kwargs)
            assert result.returncode == 0, result.stderr
            response = json.loads(result.stdout)
            response[substituted_field] = (
                "0" * 64
                if substituted_field == "receipt_sha256"
                else int(response["receipt_bytes"]) + 1
            )
            return subprocess.CompletedProcess(
                result.args, result.returncode, json.dumps(response), result.stderr
            )

        with pytest.MonkeyPatch.context() as patch:
            patch.setattr(runner, "_COMMANDS", SimpleNamespace(run=mismatched_verifier))
            with pytest.raises(ValueError, match="verified different receipt bytes"):
                runner._validated_execution_context(
                    context,
                    supervisor_artifact_root=context.get(
                        "supervisor_artifact_root", {}
                    ),
                    execution_path=execution_path,
                    envelope=envelope,
                    run_id="run-one",
                    execution_nonce="a" * 64,
                    returncode=0,
                )
    supervisor_record = v3["supervisor"]
    original_required_environment = supervisor_record["required_environment"]
    supervisor_record["required_environment"] = {
        "MOLT_SUBSTITUTED_SUPERVISOR_REQUIRED": "1"
    }
    context["execution_custody_sha256"] = supervisor_custody.execution_custody_sha256(
        context, run_id="run-one", returncode=0
    )
    with pytest.raises(ValueError, match="required-environment metadata mismatch"):
        runner._validated_execution_context(
            context,
            supervisor_artifact_root=context.get("supervisor_artifact_root", {}),
            execution_path=execution_path,
            envelope=envelope,
            run_id="run-one",
            execution_nonce="a" * 64,
            returncode=0,
        )
    supervisor_record["required_environment"] = original_required_environment
    environment_prelaunch = context["execution_environment"]["prelaunch"]
    assert isinstance(environment_prelaunch, dict)
    original_supervisor_owned_names = environment_prelaunch.get(
        "supervisor_owned_names"
    )
    environment_prelaunch["supervisor_owned_names"] = [
        "MOLT_SUBSTITUTED_SUPERVISOR_REQUIRED"
    ]
    context["execution_custody_sha256"] = supervisor_custody.execution_custody_sha256(
        context, run_id="run-one", returncode=0
    )
    with pytest.raises(ValueError, match="environment ownership metadata mismatch"):
        runner._validated_execution_context(
            context,
            supervisor_artifact_root=context.get("supervisor_artifact_root", {}),
            execution_path=execution_path,
            envelope=envelope,
            run_id="run-one",
            execution_nonce="a" * 64,
            returncode=0,
        )
    if original_supervisor_owned_names is None:
        environment_prelaunch.pop("supervisor_owned_names")
    else:
        environment_prelaunch["supervisor_owned_names"] = (
            original_supervisor_owned_names
        )
    context["execution_custody_sha256"] = supervisor_custody.execution_custody_sha256(
        context, run_id="run-one", returncode=0
    )
    receipt_path = Path(str(supervisor_record["receipt_file"]["path"]))
    original_receipt_bytes = receipt_path.read_bytes()
    original_policy_bytes = supervisor_policy_path.read_bytes()
    receipt = supervisor_record["receipt"]
    original_admission = receipt["capability"]["admission"]
    receipt["capability"]["admission"] = {"state": "eligible"}
    with pytest.raises(ValueError, match="no complete native process supervisor"):
        runner._validated_execution_context(
            context,
            supervisor_artifact_root=context.get("supervisor_artifact_root", {}),
            execution_path=execution_path,
            envelope=envelope,
            run_id="run-one",
            execution_nonce="a" * 64,
            returncode=0,
        )
    receipt["capability"]["admission"] = original_admission
    receipt["state"], receipt["complete"] = "INCOMPLETE", False
    with pytest.raises(ValueError, match="no complete native process supervisor"):
        runner._validated_execution_context(
            context,
            supervisor_artifact_root=context.get("supervisor_artifact_root", {}),
            execution_path=execution_path,
            envelope=envelope,
            run_id="run-one",
            execution_nonce="a" * 64,
            returncode=0,
        )
    receipt["state"], receipt["complete"] = "COMPLETE", True
    original_exit = receipt["root_exit_code"]
    receipt["root_exit_code"] = 73
    supervisor_custody._atomic_json(receipt_path, receipt)
    supervisor_record["receipt_file"] = command_identity._file_identity(receipt_path)
    with pytest.raises(ValueError, match="receipt failed independent verification"):
        runner._validated_execution_context(
            context,
            supervisor_artifact_root=context.get("supervisor_artifact_root", {}),
            execution_path=execution_path,
            envelope=envelope,
            run_id="run-one",
            execution_nonce="a" * 64,
            returncode=0,
        )
    receipt["root_exit_code"] = original_exit
    # Native publication and Python JSON formatting need not use identical
    # bytes. Restore the issued artifacts, not equivalent reserializations;
    # later substitutions must start from the same content-bound authority.
    custody_cas.atomic_write_bytes(receipt_path, original_receipt_bytes)
    supervisor_record["receipt_file"] = command_identity._file_identity(receipt_path)
    supervisor_policy["environment"]["MOLT_TEST_VALUE"] = "substituted"
    supervisor_custody.publish_supervisor_policy(
        supervisor_policy_path, supervisor_policy
    )
    v3["supervisor"]["policy"] = command_identity._file_identity(supervisor_policy_path)
    with pytest.raises(ValueError, match="policy binding is invalid"):
        runner._validated_execution_context(
            context,
            supervisor_artifact_root=context.get("supervisor_artifact_root", {}),
            execution_path=execution_path,
            envelope=envelope,
            run_id="run-one",
            execution_nonce="a" * 64,
            returncode=0,
        )
    supervisor_policy["environment"]["MOLT_TEST_VALUE"] = "alpha"
    custody_cas.atomic_write_bytes(supervisor_policy_path, original_policy_bytes)
    v3["supervisor"]["policy"] = command_identity._file_identity(supervisor_policy_path)
    event_artifact = v3["supervisor"]["event_artifact"]
    event_artifact["count"] = int(event_artifact["count"]) + 1
    with pytest.raises(ValueError, match="event artifact binding is invalid"):
        runner._validated_execution_context(
            context,
            supervisor_artifact_root=context.get("supervisor_artifact_root", {}),
            execution_path=execution_path,
            envelope=envelope,
            run_id="run-one",
            execution_nonce="a" * 64,
            returncode=0,
        )
    event_artifact["count"] = int(event_artifact["count"]) - 1
    stdout_path.write_bytes(b"substituted\n")
    with pytest.raises(ValueError, match="transcript content substitution"):
        runner._validated_execution_context(
            context,
            supervisor_artifact_root=context.get("supervisor_artifact_root", {}),
            execution_path=execution_path,
            envelope=envelope,
            run_id="run-one",
            execution_nonce="a" * 64,
            returncode=0,
        )
    stdout_path.write_bytes(b"1 passed in 0.01s\n")
    context["execution_custody_sha256"] = "0" * 64
    with pytest.raises(ValueError, match="custody digest mismatch"):
        runner._validated_execution_context(
            context,
            supervisor_artifact_root=context.get("supervisor_artifact_root", {}),
            execution_path=execution_path,
            envelope=envelope,
            run_id="run-one",
            execution_nonce="a" * 64,
            returncode=0,
        )
