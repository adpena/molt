from __future__ import annotations

from molt._wasm_abi_generated import compiled_execution_symbol

from molt.compilation_target import admit_target

from tests.cli.native_link_test_support import transport_codegen_binding

from collections.abc import Collection
import copy
import hashlib
import io
import json
import os
import struct
from weakref import ref
from pathlib import Path
from types import SimpleNamespace

import msgpack
import pytest

from molt.backend_protocol import BACKEND_DAEMON_PROTOCOL_VERSION
from molt.cli import native_symbol_inspection
from molt.cli.backend_ir_transport import (
    BackendIrLease,
    BackendIrProgram,
    _bin_header,
)
from molt.cli.cache_keys import FunctionDigests
from molt.cli.function_records import FunctionDigestSeed, function_body_digest
from molt.msgpack_framing import container_header

from molt.cli import backend_cache, backend_execution, build_output_layout, factgraph
from molt.cli.backend_artifact_contract import resolve_backend_artifact_contract
from molt.native_target import NativeArtifactKind


def _program(functions, **header):
    """An addressed program whose digests the transport computes itself."""
    return BackendIrProgram({"functions": functions, **header}, FunctionDigests())


_DOMAIN = b"molt.function-body.msgpack.v1\0"


def _lease(program, shipped=None):
    output = io.BytesIO()
    program.write(output, shipped)
    return output.getvalue()


@pytest.mark.parametrize("kind", list(NativeArtifactKind))
@pytest.mark.parametrize("probe", [False, True])
def test_native_output_kind_is_explicit_in_full_and_probe_requests(
    tmp_path, kind, probe
):
    contract = resolve_backend_artifact_contract(
        target=admit_target("x86_64-pc-windows-msvc" or "native"),
        emit_mode="obj" if kind is NativeArtifactKind.OBJECT else "bin",
    )
    stdlib_key = "stdlib-key" if kind is NativeArtifactKind.ARCHIVE else None
    payload, error = backend_execution._backend_daemon_compile_request_bytes(
        ir_path=None if probe else Path("backend-ir.msgpack"),
        probe_function_digests=("ab" * 32) if probe else None,
        backend_output=Path("arbitrary.filename"),
        artifact_contract=contract,
        cache_key="same-key",
        function_cache_key="function-key",
        stdlib_object_cache_key=stdlib_key,
        config_digest="config",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        native_runtime_codegen_binding=transport_codegen_binding(
            tmp_path / "runtime-transport"
        )
        if contract.native_job_kind is not None
        else None,
        request_environment=os.environ,
    )
    assert error is None
    assert payload is not None
    request = json.loads(payload)
    assert request["version"] == BACKEND_DAEMON_PROTOCOL_VERSION
    job = request["jobs"][0]
    assert ("probe_cache_only" in job) is probe
    assert ("ir_path" in job) is not probe
    assert job.get("function_digests") == (("ab" * 32) if probe else None)
    assert "ir" not in job
    assert job["native_output_kind"] == kind.value
    assert job["target_triple"] == contract.target_triple
    for field, base in (
        ("cache_key", "same-key"),
        ("function_cache_key", "function-key"),
    ):
        assert job[field] == backend_cache._backend_artifact_source_key(
            base, artifact_contract=contract, stdlib_object_cache_key=stdlib_key
        )


@pytest.mark.parametrize("target", ["wasm", "wasm-freestanding"])
@pytest.mark.parametrize("probe", [False, True])
def test_wasm_requests_are_native_object_jobs_for_a_wasm32_triple(
    target: str, probe: bool, tmp_path: Path
) -> None:
    contract = resolve_backend_artifact_contract(
        target=admit_target(target), emit_mode="wasm"
    )
    payload, error = backend_execution._backend_daemon_compile_request_bytes(
        ir_path=None if probe else Path("backend-ir.msgpack"),
        probe_function_digests="" if probe else None,
        backend_output=Path("output.wasm"),
        artifact_contract=contract,
        cache_key="same-key",
        function_cache_key="function-key",
        config_digest="config",
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        native_runtime_codegen_binding=transport_codegen_binding(
            tmp_path / "runtime-transport"
        ),
        request_environment=os.environ,
    )
    assert error is None
    assert payload is not None
    request = json.loads(payload)
    assert request["version"] == BACKEND_DAEMON_PROTOCOL_VERSION
    job = request["jobs"][0]
    assert job["native_output_kind"] == "object"
    assert "is_wasm" not in job
    assert job["target_triple"] == (
        "wasm32-unknown-unknown" if target == "wasm-freestanding" else "wasm32-wasip1"
    )
    for field, base in (
        ("cache_key", "same-key"),
        ("function_cache_key", "function-key"),
    ):
        assert job[field] == backend_cache._backend_artifact_source_key(
            base, artifact_contract=contract, stdlib_object_cache_key=None
        )
    assert not any(key.startswith("wasm_") for key in job)
    assert ("probe_cache_only" in job) is probe
    assert ("ir_path" in job) is not probe
    assert job.get("function_digests") == ("" if probe else None)
    assert "ir" not in job


@pytest.mark.parametrize(
    "target,emit",
    [
        ("native", "obj"),
        ("native", "bin"),
        ("wasm", "wasm"),
        ("wasm-freestanding", "wasm"),
    ],
)
def test_daemon_probe_and_full_request_preserve_cache_setup_contract(
    tmp_path, monkeypatch, target, emit
):
    contract = resolve_backend_artifact_contract(
        target=admit_target(target), emit_mode=emit
    )
    output = tmp_path / "output_with_unrelated.suffix"
    output.write_bytes(b"existing output; transport fixture only")
    jobs = []
    leases = []

    def request(socket_path, payload, **kwargs):
        job = json.loads(payload)["jobs"][0]
        jobs.append(job)
        if job.get("probe_cache_only"):
            assert job["function_digests"] == ""
            return {
                "ok": True,
                "jobs": [
                    {
                        "ok": True,
                        "needs_ir": True,
                        "missing_functions": [],
                        "output_written": False,
                    }
                ],
            }, None
        lease = Path(job["ir_path"])
        assert msgpack.unpackb(lease.read_bytes(), raw=False) == {
            "function_bodies": [],
            "function_digests": b"",
        }
        leases.append(lease)
        import hashlib

        def identity(data):
            return {"sha256": hashlib.sha256(data).hexdigest(), "size": len(data)}

        output.write_bytes(b"emitted transport fixture output")
        return {
            "ok": True,
            "jobs": [
                {
                    "ok": True,
                    "cached": False,
                    "output_written": True,
                    "origin": {
                        "schema": "molt.backend-emission-origin.v1",
                        "producer": {"kind": "daemon", "process_id": 42, "scope": None},
                        "input": {
                            "schema": "molt.addressed-program-input.v1",
                            "lease": identity(lease.read_bytes()),
                            "function_digests": "",
                        },
                        "output": identity(output.read_bytes()),
                        "codegen": {"kind": "in-process", "process_id": 42},
                    },
                }
            ],
        }, None

    monkeypatch.setattr(backend_execution, "_backend_daemon_request_bytes", request)
    result = backend_execution._compile_with_backend_daemon(
        tmp_path / "daemon.sock",
        project_root=tmp_path,
        program=_program([]),
        backend_output=output,
        artifact_contract=contract,
        cache_key="same-key",
        function_cache_key="function-key",
        config_digest=None,
        timeout=None,
        native_runtime_codegen_binding=transport_codegen_binding(
            tmp_path / "runtime-transport"
        )
        if contract.native_job_kind is not None
        else None,
        request_environment=os.environ,
    )
    assert result.ok, result.error
    assert len(jobs) == 2
    assert len(leases) == 1 and not leases[0].exists()
    for job in jobs:
        assert "is_wasm" not in job
        assert job["target_triple"] == contract.target_triple
        assert job.get("native_output_kind") == (
            contract.native_job_kind.value
            if contract.native_job_kind is not None
            else None
        )
        for field, base in (
            ("cache_key", "same-key"),
            ("function_cache_key", "function-key"),
        ):
            assert job[field] == backend_cache._backend_artifact_source_key(
                base, artifact_contract=contract, stdlib_object_cache_key=None
            )


def _needs(missing):
    return {
        "ok": True,
        "jobs": [
            {
                "ok": True,
                "needs_ir": True,
                "missing_functions": missing,
                "output_written": False,
            }
        ],
    }


_COMPILED = {
    "ok": True,
    "jobs": [{"ok": True, "cached": False, "output_written": True}],
}
_CACHED = {
    "ok": True,
    "jobs": [
        {"ok": True, "cached": True, "cache_tier": "module", "output_written": True}
    ],
}


@pytest.mark.parametrize(
    "replies,expected_shipped,expected_error",
    [
        # A warm artifact cache: one probe, no lease.
        ([_CACHED], [], None),
        # The store lacks one body; the lease ships exactly that body.
        ([_needs([1]), _COMPILED], [[1]], None),
        # Every body is resident; the lease ships none.
        ([_needs([]), _COMPILED], [[]], None),
        # A cold daemon receives one complete lease and its caller can retire the bodies.
        ([_needs([0, 1, 2]), _COMPILED], [[0, 1, 2]], None),
        # A body was evicted after the probe; the second lease ships every body.
        ([_needs([1]), _needs([0]), _COMPILED], [[1], [0, 1, 2]], None),
        # A complete lease cannot miss: a daemon that still asks is an error.
        (
            [_needs([1]), _needs([0]), _needs([0])],
            [[1], [0, 1, 2]],
            "lacks function bodies after a complete IR lease",
        ),
        # Positions must name the program's functions.
        ([_needs([3])], [], "lacks valid missing_functions"),
        ([_needs(None)], [], "lacks valid missing_functions"),
    ],
)
def test_daemon_client_ships_only_the_bodies_the_daemon_lacks(
    tmp_path, monkeypatch, replies, expected_shipped, expected_error
):
    contract = resolve_backend_artifact_contract(
        target=admit_target("wasm"), emit_mode="wasm"
    )

    class Body(dict):
        pass

    functions = [
        Body(name=f"f{index}", ops=[{"kind": "ret_void"}]) for index in range(3)
    ]
    program = _program(functions)
    residents = tuple(ref(function) for function in functions)
    bodies = [msgpack.packb(function, use_bin_type=True) for function in functions]
    pending = list(replies)
    shipped = []

    def request(socket_path, payload, **kwargs):
        job = json.loads(payload)["jobs"][0]
        if job.get("probe_cache_only"):
            assert job["function_digests"] == program.digest_hex()
        else:
            lease = msgpack.unpackb(Path(job["ir_path"]).read_bytes(), raw=False)
            assert lease["function_digests"] == bytes.fromhex(program.digest_hex())
            positions = [bodies.index(body) for body in lease["function_bodies"]]
            shipped.append(positions)
            if len(positions) == len(bodies):
                assert all(body() is None for body in residents)
            else:
                assert all(body() is not None for body in residents)
        import copy
        import hashlib

        reply = copy.deepcopy(pending.pop(0))
        row = reply["jobs"][0]
        if not row.get("needs_ir"):
            emitted = b"independent emitted bytes"
            (tmp_path / "output.wasm").write_bytes(emitted)
            consumed = (
                Path(job["ir_path"]).read_bytes()
                if "ir_path" in job
                else b"original lease"
            )
            digests = (
                msgpack.unpackb(consumed, raw=False)["function_digests"].hex()
                if "ir_path" in job
                else ""
            )
            row["origin"] = {
                "schema": "molt.backend-emission-origin.v1",
                "producer": {"kind": "daemon", "process_id": 73, "scope": None},
                "input": {
                    "schema": "molt.addressed-program-input.v1",
                    "lease": {
                        "sha256": hashlib.sha256(consumed).hexdigest(),
                        "size": len(consumed),
                    },
                    "function_digests": digests,
                },
                "output": {
                    "sha256": hashlib.sha256(emitted).hexdigest(),
                    "size": len(emitted),
                },
                "codegen": {"kind": "in-process", "process_id": 73},
            }
        return reply, None

    monkeypatch.setattr(backend_execution, "_backend_daemon_request_bytes", request)
    result = backend_execution._compile_with_backend_daemon(
        tmp_path / "daemon.sock",
        project_root=tmp_path,
        program=program,
        backend_output=tmp_path / "output.wasm",
        artifact_contract=contract,
        cache_key="module-key",
        function_cache_key=None,
        config_digest=None,
        timeout=None,
        native_runtime_codegen_binding=transport_codegen_binding(
            tmp_path / "runtime-transport"
        ),
        request_environment=os.environ,
    )
    assert not pending, "every scripted reply is consumed"
    assert shipped == expected_shipped
    if expected_error is None:
        assert result.ok, result.error
        assert result.full_request_sent is bool(expected_shipped)
    else:
        assert not result.ok
        assert expected_error in (result.error or "")
    assert not list((tmp_path).rglob("*.msgpack")), "every lease is released"


@pytest.mark.parametrize("target", ["mlir"])
def test_daemon_rejects_text_contract_before_ir_lease_or_transport(
    tmp_path, monkeypatch, target
):
    contract = resolve_backend_artifact_contract(
        target=admit_target(target), emit_mode="bin"
    )

    def forbidden(*args, **kwargs):
        pytest.fail("text output must not reach daemon lease creation or transport")

    monkeypatch.setattr(backend_execution, "_write_backend_ir_lease", forbidden)
    monkeypatch.setattr(backend_execution, "_backend_daemon_request_bytes", forbidden)
    payload, error = backend_execution._backend_daemon_compile_request_bytes(
        ir_path=Path("backend-ir.msgpack"),
        backend_output=tmp_path / "output",
        artifact_contract=contract,
        cache_key="same-key",
        function_cache_key=None,
        config_digest=None,
        skip_module_output_if_synced=False,
        skip_function_output_if_synced=False,
        request_environment=os.environ,
    )
    assert payload is None
    assert error is not None and "supports only native or WASM" in error
    result = backend_execution._compile_with_backend_daemon(
        tmp_path / "daemon.sock",
        project_root=tmp_path,
        program=_program([]),
        backend_output=tmp_path / "output",
        artifact_contract=contract,
        cache_key="same-key",
        function_cache_key=None,
        config_digest=None,
        timeout=None,
        request_environment=os.environ,
    )
    assert not result.ok
    assert result.error == error


@pytest.mark.parametrize("kind", list(NativeArtifactKind))
def test_native_subprocess_uses_same_explicit_kind(kind):
    command = factgraph.backend_command_prefix(
        backend_bin=Path("molt-backend"),
        native_output_kind=kind,
        target_triple="aarch64-apple-darwin",
    )
    assert command[-2:] == ["--native-output-kind", kind.value]


@pytest.mark.parametrize(
    "target,emit,suffix",
    [
        ("x86_64-pc-windows-msvc", "bin", ".lib"),
        ("x86_64-pc-windows-msvc", "obj", ".obj"),
        ("aarch64-apple-darwin", "bin", ".a"),
        ("aarch64-apple-darwin", "obj", ".o"),
        ("x86_64-unknown-linux-gnu", "bin", ".a"),
        ("mlir", "bin", ".mlir"),
        ("wasm", "wasm", ".wasm"),
        ("wasm-freestanding", "wasm", ".wasm"),
    ],
)
def test_native_output_filename_matches_requested_format(
    tmp_path, target, emit, suffix
):
    layout = build_output_layout._resolve_build_output_layout(
        target=admit_target(target),
        trusted=False,
        require_linked=False,
        linked=False,
        linked_output=None,
        emit=emit,
        output=None,
        emit_ir=None,
        artifacts_root=tmp_path / "artifacts",
        bin_root=tmp_path / "bin",
        output_root=tmp_path / "output",
        output_base="program",
        out_dir_path=None,
        project_root=tmp_path,
    )
    assert layout.output_artifact.suffix == suffix
    assert (
        build_output_layout._backend_artifact_suffix(
            target=admit_target(target),
            emit_mode=layout.emit_mode,
        )
        == suffix
    )


def test_object_request_keeps_complete_stdlib_in_compilation_unit():
    native = admit_target("native")
    for emit_mode, split in (("obj", False), ("bin", True)):
        contract = resolve_backend_artifact_contract(target=native, emit_mode=emit_mode)
        assert (
            backend_cache._native_stdlib_object_split_enabled(
                target=native, artifact_contract=contract, emit_mode=emit_mode
            )
            is split
        )
    # A wasm32 application object links with its shared stdlib archive.
    wasm = admit_target("wasm")
    wasm_object = resolve_backend_artifact_contract(target=wasm, emit_mode="wasm")
    assert backend_cache._native_stdlib_object_split_enabled(
        target=wasm, artifact_contract=wasm_object, emit_mode="wasm"
    )


def test_archive_internal_references_resolve_against_included_members(monkeypatch):
    definitions = {"pyinit.sys", "molt_sys_helper"}
    monkeypatch.setattr(
        native_symbol_inspection,
        "_native_object_global_symbol_sets",
        lambda path, *, target_triple=None: (
            {compiled_execution_symbol(name) for name in definitions},
            {compiled_execution_symbol("molt_sys_helper"), "molt_runtime_external"},
        ),
    )
    monkeypatch.setattr(
        backend_cache,
        "_read_shared_stdlib_partition_functions",
        lambda path: definitions,
    )
    assert (
        backend_cache._shared_stdlib_native_symbol_closure_issue(
            Path("stdlib.a"), stdlib_modules={"sys"}
        )
        is None
    )


def test_missing_archive_member_definition_remains_a_closure_error(monkeypatch):
    monkeypatch.setattr(
        native_symbol_inspection,
        "_native_object_global_symbol_sets",
        lambda path, *, target_triple=None: (
            {compiled_execution_symbol("pyinit.sys")},
            {compiled_execution_symbol("molt_sys_helper")},
        ),
    )
    monkeypatch.setattr(
        backend_cache,
        "_read_shared_stdlib_partition_functions",
        lambda path: {"pyinit.sys", "molt_sys_helper"},
    )
    issue = backend_cache._shared_stdlib_native_symbol_closure_issue(
        Path("stdlib.a"), stdlib_modules={"sys"}
    )
    assert issue is not None
    assert "missing partition definitions: molt_sys_helper" in issue


def test_failed_ir_lease_write_leaves_no_partial_lease(tmp_path, monkeypatch):
    monkeypatch.setenv("MOLT_EXT_ROOT", str(tmp_path / "artifacts"))
    good = backend_execution._write_backend_ir_lease(
        tmp_path / "project", _program([])
    ).path
    lease_dir = good.parent
    assert msgpack.unpackb(good.read_bytes(), raw=False) == {
        "function_bodies": [],
        "function_digests": b"",
    }

    class Unencodable:
        pass

    # A seeded digest admits the program without encoding it, so the first
    # body streams out before the encoder meets the bad value.
    bad = {"name": Unencodable()}
    program = BackendIrProgram(
        {"functions": [{"name": "main"}, bad]},
        FunctionDigests([FunctionDigestSeed(bad, b"\0" * 32)]),
    )
    with pytest.raises(TypeError):
        backend_execution._write_backend_ir_lease(tmp_path / "project", program)
    assert sorted(lease_dir.iterdir()) == [good]


@pytest.mark.parametrize(
    "count,map_header,array_header",
    [
        (15, b"\x8f", b"\x9f"),
        (16, b"\xde\x00\x10", b"\xdc\x00\x10"),
        (65535, b"\xde\xff\xff", b"\xdc\xff\xff"),
        (65536, b"\xdf\x00\x01\x00\x00", b"\xdd\x00\x01\x00\x00"),
    ],
)
def test_binary_ir_container_headers_follow_messagepack_boundaries(
    count, map_header, array_header
):
    assert container_header(count, array=False) == map_header
    assert container_header(count, array=True) == array_header
    # The reference encoder frames containers of the same size identically.
    assert msgpack.packb({str(i): 0 for i in range(count)}).startswith(map_header)
    assert msgpack.packb([0] * count).startswith(array_header)


@pytest.mark.parametrize("length", [0, 255, 256, 65535, 65536])
def test_binary_ir_bin_headers_follow_messagepack_boundaries(length):
    payload = b"\x07" * length
    assert _bin_header(length) + payload == msgpack.packb(payload, use_bin_type=True)


def test_binary_ir_function_values_preserve_exact_f64_bits():
    bit_patterns = [
        "0000000000000000",  # positive zero
        "8000000000000000",  # negative zero
        "3ff0000000000001",  # a finite value requiring all 64 bits
        "7ff0000000000000",  # positive infinity
        "fff0000000000000",  # negative infinity
        "7ff8000000000001",  # distinct quiet NaN payloads
        "fff8000000000042",
        "7ff0000000000001",  # signaling NaN and subnormal payloads
        "0000000000000001",
    ]
    values = [struct.unpack(">d", bytes.fromhex(bits))[0] for bits in bit_patterns]
    function = {
        "name": "main",
        "ops": [{"kind": "const_float", "f_value": value} for value in values],
    }
    decoded = msgpack.unpackb(_lease(_program([function])), raw=False)
    (body,) = decoded["function_bodies"]
    decoded_values = [op["f_value"] for op in msgpack.unpackb(body)["ops"]]
    assert [struct.pack(">d", value).hex() for value in decoded_values] == bit_patterns
    # Independent encoder agreement also rejects f32 or JSON float projection.
    canonical = {
        "name": "main",
        "ops": [{"f_value": value, "kind": "const_float"} for value in values],
    }
    assert body == msgpack.packb(canonical, use_bin_type=True, use_single_float=False)
    assert decoded["function_digests"] == hashlib.sha256(_DOMAIN + body).digest()


def test_binary_ir_lease_ships_selected_bodies_without_mutating_source():
    functions = [
        {
            "name": f"function_{index}",
            "ops": [{"args": [index], "kind": "ret"}],
            "params": ["value"],
        }
        for index in range(4)
    ]
    ir = {
        "functions": functions,
        "code_slots": {"function_0": 0},
        "module_registry": None,
        "profile": {"enabled": True, "label": "é"},
        "runtime_feedback": {"not": "a backend input"},
    }
    before = copy.deepcopy(ir)
    program = BackendIrProgram(ir, FunctionDigests())
    writes = []

    class RecordingHandle:
        def write(self, data):
            assert isinstance(data, bytes)
            writes.append(data)
            return len(data)

    program.write(RecordingHandle(), [3, 1, 1])
    encoded = b"".join(writes)
    decoded = msgpack.unpackb(encoded, raw=False)
    assert ir == before
    # Sorted keys; only the header fields the backend admits travel.
    assert list(decoded) == [
        "code_slots",
        "function_bodies",
        "function_digests",
        "module_registry",
        "profile",
    ]
    assert decoded["code_slots"] == before["code_slots"]
    assert decoded["profile"] == before["profile"]
    bodies = [msgpack.packb(f, use_bin_type=True) for f in functions]
    expected_digests = [hashlib.sha256(_DOMAIN + body).digest() for body in bodies]
    assert decoded["function_digests"] == b"".join(expected_digests)
    assert program.digest_hex() == b"".join(expected_digests).hex()
    # Program order ships each selected body once, as its exact bytes.
    assert decoded["function_bodies"] == [bodies[1], bodies[3]]
    assert function_body_digest(decoded["function_bodies"][0]) == expected_digests[1]
    # One body (or the 32-byte-per-function digest list) is resident at a
    # time, never the whole document.
    largest = max(32 * len(functions), *(len(body) for body in bodies))
    assert max(map(len, writes)) == largest < len(encoded)
    with pytest.raises(ValueError, match="outside the program"):
        program.write(RecordingHandle(), [4])


def test_ir_leases_are_exclusive_and_preserve_an_existing_owner(tmp_path, monkeypatch):
    monkeypatch.setenv("MOLT_EXT_ROOT", str(tmp_path / "artifacts"))
    project = tmp_path / "project"
    empty = {"function_bodies": [], "function_digests": b""}
    first = backend_execution._write_backend_ir_lease(project, _program([])).path
    second = backend_execution._write_backend_ir_lease(project, _program([])).path
    assert first != second
    assert first.suffix == second.suffix == ".msgpack"
    assert msgpack.unpackb(first.read_bytes(), raw=False) == empty
    assert msgpack.unpackb(second.read_bytes(), raw=False) == empty
    original = first.read_bytes()
    first_uuid = first.stem.rsplit("-", 1)[1]
    monkeypatch.setattr(
        backend_execution.uuid, "uuid4", lambda: SimpleNamespace(hex=first_uuid)
    )
    with pytest.raises(FileExistsError):
        backend_execution._write_backend_ir_lease(
            project, _program([{"name": "other"}])
        )
    assert first.read_bytes() == original
    assert set(first.parent.iterdir()) == {first, second}


def test_partial_ir_write_failure_releases_only_its_lease(tmp_path, monkeypatch):
    monkeypatch.setenv("MOLT_EXT_ROOT", str(tmp_path / "artifacts"))
    project = tmp_path / "project"
    good = backend_execution._write_backend_ir_lease(project, _program([])).path
    original = good.read_bytes()

    def fail_after_write(self, handle, shipped=None):
        handle.write(b"\x82\xaffunction_bodies\x91")
        raise OSError("injected write failure")

    monkeypatch.setattr(BackendIrProgram, "write", fail_after_write)
    with pytest.raises(OSError, match="injected write failure"):
        backend_execution._write_backend_ir_lease(project, _program([{"name": "main"}]))
    assert good.read_bytes() == original
    assert list(good.parent.iterdir()) == [good]


@pytest.mark.parametrize("cached", [False, True])
@pytest.mark.parametrize(
    "fault",
    [
        None,
        "missing",
        "schema",
        "pid_bool",
        "producer_kind",
        "scope_noncanonical",
        "extra",
        "input_size_bool",
        "assembly_swap",
        "assembly_duplicate",
        "assembly_uppercase",
        "assembly_schema",
        "legacy_full_frame",
        "output_sha",
        "output_size",
        "input_swap",
        "lease_header_swap",
        "output_swap",
        "synced_missing",
    ],
)
def test_daemon_origin_is_checked_at_actual_output_consumer(
    tmp_path, monkeypatch, cached, fault
):
    import hashlib
    import json
    from molt.backend_protocol import BackendEmissionOrigin

    output = tmp_path / "program.wasm"
    origins = []

    def identity(data):
        return {"sha256": hashlib.sha256(data).hexdigest(), "size": len(data)}

    prior_input = b"a different original MessagePack frame"

    def request(_socket, data, **_kwargs):
        job = json.loads(data)["jobs"][0]
        if not cached and job.get("probe_cache_only"):
            return {
                "ok": True,
                "jobs": [
                    {
                        "ok": True,
                        "needs_ir": True,
                        "missing_functions": [],
                        "output_written": False,
                    }
                ],
            }, None
        consumed = prior_input if cached else Path(job["ir_path"]).read_bytes()
        output.write_bytes(b"independently emitted artifact")
        origin = {
            "schema": "molt.backend-emission-origin.v1",
            "producer": {"kind": "daemon", "process_id": 73, "scope": None},
            "input": {
                "schema": "molt.addressed-program-input.v1",
                "lease": identity(consumed),
                "function_digests": msgpack.unpackb(consumed, raw=False)[
                    "function_digests"
                ].hex()
                if "ir_path" in job
                else "",
            },
            "output": identity(output.read_bytes()),
            "codegen": {"kind": "in-process", "process_id": 73},
        }
        origins.append(origin.copy())
        if fault == "schema":
            origin["schema"] = "unadmitted"
        if fault == "producer_kind":
            origin["producer"]["kind"] = "one-shot"
        if fault == "scope_noncanonical":
            origin["producer"]["scope"] = "A" * 64
        if fault == "pid_bool":
            origin["producer"]["process_id"] = True
        if fault == "extra":
            origin["compiled_with_verified"] = True
        if fault == "input_size_bool":
            origin["input"]["lease"]["size"] = True
        if fault == "output_sha":
            origin["output"]["sha256"] = "0" * 64
        if fault == "output_size":
            origin["output"]["size"] += 1
        if fault == "input_swap":
            origin["input"]["lease"] = identity(b"wrong input")
        if fault == "assembly_swap":
            origin["input"]["function_digests"] = "a" * 64
        if fault == "assembly_duplicate":
            origin["input"]["function_digests"] = "a" * 128
        if fault == "assembly_uppercase":
            origin["input"]["function_digests"] = "A" * 64
        if fault == "assembly_schema":
            origin["input"]["schema"] = "unadmitted"
        if fault == "legacy_full_frame":
            origin["input"] = identity(consumed)
        if fault == "output_swap":
            output.write_bytes(b"substituted artifact")
        if fault == "synced_missing":
            output.unlink()
        row = {
            "id": "job0",
            "ok": True,
            "cached": cached,
            "cache_tier": "module" if cached else None,
            "output_written": fault != "synced_missing",
            "origin": origin,
        }
        if fault == "missing":
            del row["origin"]
        return {"ok": True, "jobs": [row]}, None

    if fault == "lease_header_swap":
        publish = backend_execution._write_backend_ir_lease

        def substitute_lease(
            project: Path,
            program: BackendIrProgram,
            shipped: Collection[int] | None,
            *,
            bind_input: bool,
        ) -> BackendIrLease:
            lease = publish(project, program, shipped, bind_input=bind_input)
            payload = msgpack.unpackb(lease.path.read_bytes(), raw=False)
            payload["profile"] = {"version": "replaced"}
            lease.path.write_bytes(msgpack.packb(payload, use_bin_type=True))
            return lease

        monkeypatch.setattr(
            backend_execution, "_write_backend_ir_lease", substitute_lease
        )

    monkeypatch.setattr(backend_execution, "_backend_daemon_request_bytes", request)
    result = backend_execution._compile_with_backend_daemon(
        tmp_path / "daemon.sock",
        project_root=tmp_path,
        program=_program([]),
        backend_output=output,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("wasm"), emit_mode="wasm"
        ),
        cache_key="index" if cached else None,
        function_cache_key=None,
        config_digest=None,
        timeout=1.0,
        request_environment=os.environ,
        native_runtime_codegen_binding=transport_codegen_binding(tmp_path / "runtime"),
    )
    # Cached inputs describe the retained origin, not an unconsumed current
    # request. These observations do not establish semantic equivalence or E2.
    accepted = (
        fault is None
        or cached
        and fault
        in {
            "input_swap",
            "assembly_swap",
            "lease_header_swap",
        }
    )
    assert result.ok is accepted, result.error
    if fault == "lease_header_swap" and not cached:
        assert (
            result.error
            == "backend daemon origin names different addressed input assembly"
        )
    if accepted:
        assert isinstance(result.origin, BackendEmissionOrigin)
        assert result.origin.producer.process_id == 73
        assert (
            result.origin.output_sha256
            == hashlib.sha256(output.read_bytes()).hexdigest()
        )
        if cached and fault is None:
            assert (
                result.origin.input.lease_sha256
                == hashlib.sha256(prior_input).hexdigest()
            )
    else:
        assert result.origin is None
        assert result.error


@pytest.mark.parametrize("cached", [False, True])
@pytest.mark.parametrize(
    "fault",
    [
        None,
        "missing_worker",
        "extra_worker",
        "reordered_workers",
        "substituted_member",
        "member_name",
        "worker_pid_bool",
        "worker_schema",
        "worker_scope",
        "worker_extra",
        "empty_workers",
        "in_process_pid",
        "codegen_extra",
    ],
)
def test_daemon_origin_native_workers_follow_actual_archive_members(
    tmp_path, monkeypatch, cached, fault
):
    import hashlib
    from tests.cli.native_link_test_support import static_archive_bytes

    def identity(data):
        return {"sha256": hashlib.sha256(data).hexdigest(), "size": len(data)}

    objects = [b"first independently emitted object", b"second distinct native object"]
    output = tmp_path / "program.a"

    def request(_socket, data, **_kwargs):
        job = json.loads(data)["jobs"][0]
        if not cached and job.get("probe_cache_only"):
            return {
                "ok": True,
                "jobs": [
                    {
                        "ok": True,
                        "needs_ir": True,
                        "missing_functions": [],
                        "output_written": False,
                    }
                ],
            }, None
        consumed = (
            b"original archive input" if cached else Path(job["ir_path"]).read_bytes()
        )
        # Independently frame two archive members, using the existing archive fixture.
        members = []
        for index, obj in enumerate(objects):
            name = f"molt_{index:08}.o/".encode().ljust(16)
            if fault == "member_name" and index == 1:
                name = b"different.o/".ljust(16)
            if fault == "substituted_member" and index == 1:
                obj = b"different member content"
            framed = static_archive_bytes(obj)
            members.append(name + framed[24:])
        output.write_bytes(b"!<arch>\n" + b"".join(members))
        workers = [
            {
                "schema": "molt.native-worker-origin.v2",
                "scope": None,
                "process_id": 80 + index,
                "input": identity(f"worker job {index}".encode()),
                "output": identity(obj),
            }
            for index, obj in enumerate(objects)
        ]
        if fault == "missing_worker":
            workers.pop()
        if fault == "extra_worker":
            workers.append(copy.deepcopy(workers[-1]))
        if fault == "reordered_workers":
            workers.reverse()
        if fault == "worker_pid_bool":
            workers[0]["process_id"] = True
        if fault == "worker_scope":
            workers[0]["scope"] = "a" * 64
        if fault == "worker_schema":
            workers[0]["schema"] = "unadmitted"
        if fault == "worker_extra":
            workers[0]["verified"] = True
        if fault == "empty_workers":
            workers.clear()
        codegen = {"kind": "native-workers", "workers": workers}
        if fault == "in_process_pid":
            codegen = {"kind": "in-process", "process_id": 999}
        if fault == "codegen_extra":
            codegen["verified"] = True
        origin = {
            "schema": "molt.backend-emission-origin.v1",
            "producer": {"kind": "daemon", "process_id": 73, "scope": None},
            "input": {
                "schema": "molt.addressed-program-input.v1",
                "lease": identity(consumed),
                "function_digests": msgpack.unpackb(consumed, raw=False)[
                    "function_digests"
                ].hex()
                if "ir_path" in job
                else "",
            },
            "output": identity(output.read_bytes()),
            "codegen": codegen,
        }
        return {
            "ok": True,
            "jobs": [
                {
                    "id": "job0",
                    "ok": True,
                    "cached": cached,
                    "cache_tier": "function" if cached else None,
                    "output_written": True,
                    "origin": origin,
                }
            ],
        }, None

    monkeypatch.setattr(backend_execution, "_backend_daemon_request_bytes", request)
    result = backend_execution._compile_with_backend_daemon(
        tmp_path / "daemon.sock",
        project_root=tmp_path,
        program=_program([]),
        backend_output=output,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("native"), emit_mode="bin"
        ),
        cache_key=None,
        function_cache_key="index" if cached else None,
        config_digest=None,
        timeout=1.0,
        request_environment=os.environ,
        native_runtime_codegen_binding=transport_codegen_binding(tmp_path / "runtime"),
    )
    assert result.ok is (fault is None), result.error
    if fault is None:
        assert result.origin is not None
        assert [worker.process_id for worker in result.origin.codegen.workers] == [
            80,
            81,
        ]
        assert [worker.output_sha256 for worker in result.origin.codegen.workers] == [
            hashlib.sha256(obj).hexdigest() for obj in objects
        ]
        # Publication may expose this observation but must never upgrade it to admission.
        from molt.cli.build_results import _observed_build_toolchain

        observation = _observed_build_toolchain(
            backend_bin=None,
            runtime_lib=None,
            output=output,
            emission_origin=result.origin,
        )
        assert observation["compiled_with_verified"] is False
        assert observation["emission_origin"] == result.origin.payload()
        from tools.perf_authority import scoreboard_observed_toolchain_problems

        # Even intact origin, forged summary and omitted cell observations cannot
        # substitute for the independent compiler/runtime used-byte authority.
        for facts in (observation, {**observation, "compiled_with_verified": True}, {}):
            board = {
                "scoreboard": {
                    "bench.py": {
                        "native": {"native": {"release": {"build_observation": facts}}}
                    }
                }
            }
            expected = (
                "cell compiler/runtime used-byte admission receipt is unavailable"
                if facts
                else "cell build-toolchain observation is missing"
            )
            assert expected in scoreboard_observed_toolchain_problems(board)
    else:
        assert result.origin is None
        assert result.error


@pytest.mark.parametrize("tier", ["module", "function"])
@pytest.mark.parametrize(
    "fault",
    [
        None,
        "missing_path",
        "missing_file",
        "substitution",
        "unrequested_skip",
        "wrong_tier",
    ],
)
def test_daemon_origin_synced_output_uses_retained_artifact(
    tmp_path, monkeypatch, tier, fault
):
    import hashlib

    temporary = tmp_path / "never-written.wasm"
    retained = tmp_path / "retained.wasm"
    emitted = b"original cached wasm bytes"
    retained.write_bytes(emitted)

    def identity(data):
        return {"sha256": hashlib.sha256(data).hexdigest(), "size": len(data)}

    def request(_socket, _data, **_kwargs):
        if fault == "missing_file":
            retained.unlink()
        if fault == "substitution":
            retained.write_bytes(b"substituted bytes")
        return {
            "ok": True,
            "jobs": [
                {
                    "id": "job0",
                    "ok": True,
                    "cached": True,
                    "cache_tier": ("function" if tier == "module" else "module")
                    if fault == "wrong_tier"
                    else tier,
                    "output_written": False,
                    "origin": {
                        "schema": "molt.backend-emission-origin.v1",
                        "producer": {"kind": "daemon", "process_id": 73, "scope": None},
                        "input": {
                            "schema": "molt.addressed-program-input.v1",
                            "lease": identity(b"original input"),
                            "function_digests": "",
                        },
                        "output": identity(emitted),
                        "codegen": {"kind": "in-process", "process_id": 73},
                    },
                }
            ],
        }, None

    monkeypatch.setattr(backend_execution, "_backend_daemon_request_bytes", request)
    result = backend_execution._compile_with_backend_daemon(
        tmp_path / "daemon.sock",
        project_root=tmp_path,
        program=_program([]),
        backend_output=temporary,
        synced_output=None if fault == "missing_path" else retained,
        artifact_contract=resolve_backend_artifact_contract(
            target=admit_target("wasm"), emit_mode="wasm"
        ),
        cache_key="module" if tier == "module" else None,
        function_cache_key="function" if tier == "function" else None,
        skip_module_output_if_synced=tier == "module" and fault != "unrequested_skip",
        skip_function_output_if_synced=tier == "function"
        and fault != "unrequested_skip",
        config_digest=None,
        timeout=1.0,
        request_environment=os.environ,
        native_runtime_codegen_binding=transport_codegen_binding(tmp_path / "runtime"),
    )
    assert result.ok is (fault is None), result.error
    assert not temporary.exists()
    assert (result.origin is not None) is (fault is None)
