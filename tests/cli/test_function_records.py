from __future__ import annotations

from dataclasses import fields
import hashlib
import io
import json
import os
from pathlib import Path
import struct
from typing import Any

import msgspec
import pytest

from molt.cli import function_records as records
from molt.cli.cache_keys import FunctionDigests
from molt.frontend._types import SimpleIROp


def _function() -> dict[str, Any]:
    return {
        "name": "pyinit.fixture",
        "params": [],
        "return_abi": "void",
        "ops": [{"kind": "ret_void"}],
    }


def _wire(metadata: bytes, body: bytes, digest: bytes) -> bytes:
    # Independent persisted wire fixture, not the production record constructor.
    return msgspec.msgpack.encode(
        ["molt.lowering-record.v2", metadata, [[body, digest, None]]]
    )


def _digest(body: bytes) -> bytes:
    return hashlib.sha256(b"molt.function-body.msgpack.v1\0" + body).digest()


def test_backend_transports_have_canonical_bytes_after_record_hydration() -> None:
    import msgpack

    from molt.cli import cache_keys
    from molt.cli.backend_ir_transport import BackendIrProgram

    cold = _function()
    encoded, _seeds = records.encode_lowering_record(b"header", [cold])
    hydrated, _seeds = records.decode_function_records(
        records.decode_lowering_record(encoded)
    )
    expected_text = (
        '{"functions":[{"name":"pyinit.fixture","ops":[{"kind":"ret_void"}],'
        '"params":[],"return_abi":"void"}],"profile":"dev"}'
    )
    # A separately implemented codec receives an independently ordered literal:
    # the lease ships the exact body and names it by its digest.
    expected_body = msgpack.packb(json.loads(expected_text)["functions"][0])
    expected_binary = msgpack.packb(
        {
            "function_bodies": [expected_body],
            "function_digests": _digest(expected_body),
            "profile": "dev",
        },
        use_bin_type=True,
    )
    for function in (cold, hydrated[0], dict(reversed(cold.items()))):
        for ir in (
            {"profile": "dev", "functions": [function]},
            {"functions": [function], "profile": "dev"},
        ):
            assert cache_keys._backend_ir_text(ir) == expected_text
            streamed = io.StringIO()
            cache_keys._write_backend_ir_text(streamed, ir)
            assert streamed.getvalue() == expected_text
            binary = io.BytesIO()
            BackendIrProgram(ir, cache_keys.FunctionDigests()).write(binary)
            assert binary.getvalue() == expected_binary


def test_addressed_lease_ships_verified_bytes_only_for_the_surviving_body(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from molt.cli.backend_ir_transport import BackendIrProgram

    original = _function()
    encoded = records.encode_function_body(original)
    digest = records.function_body_digest(encoded)
    corrupt = encoded[:-1] + bytes([encoded[-1] ^ 1])
    with pytest.raises(ValueError, match="wire body digest mismatch"):
        FunctionDigests([records.FunctionWireSeed(original, digest, encoded=corrupt)])

    changed = {**original, "ops": [{"kind": "ret_void"}]}
    expected = records.encode_function_body(changed)
    owner = FunctionDigests(
        [records.FunctionWireSeed(original, digest, encoded=encoded)]
    )
    seen: list[dict[str, object]] = []
    encode = records.encode_function_body

    def observe(function: dict[str, Any]) -> bytes:
        seen.append(function)
        return encode(function)

    monkeypatch.setattr(records, "encode_function_body", observe)
    program = BackendIrProgram({"functions": [original, changed]}, owner)
    output = io.BytesIO()
    program.write(output)
    wire = msgspec.msgpack.decode(output.getvalue())
    assert wire["function_bodies"] == [encoded, expected]
    assert wire["function_digests"] == digest + records.function_body_digest(expected)
    assert seen and all(function is changed for function in seen)


def test_cold_and_cached_source_owner_keep_the_same_executable_bytes() -> None:
    source = _function()
    sibling = {**source, "name": "py.m.sibling"}
    owners = records.source_wire_owners(
        {source["name"]: {"source_callable_body": True}, sibling["name"]: {}}
    )
    payload, cold = records.encode_lowering_record(
        b"", [source, sibling], wire_owners=owners
    )
    _, warm = records.decode_function_records(
        records.decode_lowering_record(payload), wire_owners=owners
    )
    encoded = records.encode_function_body(source)
    for admitted in (cold, warm):
        assert isinstance(admitted[0], records.FunctionWireSeed)
        assert admitted[0].encoded == encoded
        assert type(admitted[1]) is records.FunctionDigestSeed


def test_body_digest_domain_matches_the_backend_receiver() -> None:
    # runtime/molt-ir/src/addressed_program_tests.rs pins the same literals,
    # each computed by CPython's hashlib over the domain tag and the body.
    assert records.function_body_digest(b"").hex() == (
        "46cfe5b141fcf8a66c1b639d1f1efba63937ab8eee486e4ea0e917a05d1d0703"
    )
    assert records.function_body_digest(b"\x80").hex() == (
        "1b33b063cec4aa779ba4e30be9dec72b994a45727639f5f1bb35caa322a19f96"
    )


def test_record_roundtrip_preserves_rich_opaque_metadata_and_exact_body() -> None:
    function = _function()
    metadata = b'{"__integer_bytes__":[255,0],"text":"\\ud800"}\n'
    encoded, seeds = records.encode_lowering_record(metadata, [function])
    assert seeds[0].function is function
    raw = msgspec.msgpack.decode(encoded)
    assert raw[0] == "molt.lowering-record.v2"
    assert raw[1] == metadata
    body, digest, control = raw[2][0]
    assert control is None
    assert digest == _digest(body) == seeds[0].digest
    assert msgspec.msgpack.decode(body) == function
    view = records.decode_lowering_record(encoded)
    assert view.metadata == metadata
    decoded, decoded_seeds = records.decode_function_records(view)
    assert decoded == [function]
    assert decoded[0] is not function
    assert decoded[0]["ops"] is not function["ops"]
    assert decoded_seeds[0].function is decoded[0]
    assert decoded_seeds[0].digest == digest
    assert [field.name for field in fields(records.FunctionDigestSeed)] == [
        "function",
        "digest",
        "control",
    ]


def test_header_admission_does_not_materialize_or_validate_body(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    class UnexpectedDecoder:
        def decode(self, _value: object) -> object:
            pytest.fail("body materialized before source/context admission")

    monkeypatch.setattr(records, "_BODY_DECODER", UnexpectedDecoder())
    # Even malformed bytes are opaque until the admitted header's next phase.
    view = records.decode_lowering_record(_wire(b"source-header", b"\xc1", b"bad"))
    assert view.metadata == b"source-header"
    assert len(view.functions) == 1
    assert isinstance(view.functions[0], msgspec.Raw)


def test_body_is_decoded_once_after_exact_digest_verification(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original = records._BODY_DECODER
    calls: list[bytes] = []

    class ObservedDecoder:
        def decode(self, body: bytes) -> dict[str, Any]:
            calls.append(body)
            return original.decode(body)

    monkeypatch.setattr(records, "_BODY_DECODER", ObservedDecoder())
    body = msgspec.msgpack.encode(_function())
    with pytest.raises(ValueError, match="digest"):
        records.decode_function_records(
            records.decode_lowering_record(_wire(b"", body, b"x" * 32))
        )
    assert calls == []
    functions, seeds = records.decode_function_records(
        records.decode_lowering_record(_wire(b"", body, _digest(body)))
    )
    assert calls == [body]
    assert seeds[0].function is functions[0]


@pytest.mark.parametrize(
    "defect", ["version", "missing", "extra", "metadata", "trailing"]
)
def test_frame_shape_and_version_refused(defect: str) -> None:
    raw: list[Any] = ["molt.lowering-record.v2", b"", []]
    if defect == "version":
        raw[0] = "molt.lowering-record.v1"
    elif defect == "missing":
        raw.pop()
    elif defect == "extra":
        raw.append(None)
    elif defect == "metadata":
        raw[1] = "not bytes"
    encoded = msgspec.msgpack.encode(raw)
    if defect == "trailing":
        encoded += b"\xc0"
    with pytest.raises(ValueError):
        records.decode_lowering_record(encoded)


@pytest.mark.parametrize(
    "defect",
    ["hash", "short-hash", "invalid", "trailing", "list", "key", "record-extra"],
)
def test_function_record_corruption_refused(defect: str) -> None:
    body = msgspec.msgpack.encode(_function())
    if defect == "invalid":
        body = b"\xc1"
    elif defect == "trailing":
        body += b"\xc0"
    elif defect == "list":
        body = msgspec.msgpack.encode([])
    elif defect == "key":
        body = msgspec.msgpack.encode({1: "not a string key"})
    digest = _digest(body)
    if defect == "hash":
        digest = bytes([digest[0] ^ 1]) + digest[1:]
    elif defect == "short-hash":
        digest = digest[:-1]
    encoded = _wire(b"", body, digest)
    if defect == "record-extra":
        encoded = msgspec.msgpack.encode(
            ["molt.lowering-record.v2", b"", [[body, digest, None, None]]]
        )
    view = records.decode_lowering_record(encoded)
    with pytest.raises(ValueError):
        records.decode_function_records(view)


def test_pure_literals_and_key_order_have_one_exact_encoding() -> None:
    first: dict[str, Any] = {
        "name": "literals",
        "params": [],
        "ops": [
            {"kind": "const_float", "f_value": -0.0},
            {"kind": "const_float", "f_value": 0.0},
            {"kind": "const_float", "f_value": "NaN"},
            {"kind": "const_float", "f_value": "Infinity"},
            {"kind": "const_float", "f_value": "-Infinity"},
            {"kind": "const_bigint", "value": [0, 255, 128]},
            {"kind": "const_str", "value": [237, 160, 128]},
            {"kind": "const", "value": 1},
            {"kind": "const_float", "f_value": 1.0},
        ],
    }
    second = {
        "ops": [dict(reversed(list(op.items()))) for op in first["ops"]],
        "params": [],
        "name": "literals",
    }
    encoded = records.encode_function_body(first)
    assert encoded == records.encode_function_body(second)
    decoded = msgspec.msgpack.decode(encoded)
    assert json.dumps(decoded, sort_keys=True) == json.dumps(first, sort_keys=True)
    assert struct.pack("!d", decoded["ops"][0]["f_value"]) == struct.pack("!d", -0.0)
    assert type(decoded["ops"][7]["value"]) is int
    assert type(decoded["ops"][8]["f_value"]) is float
    assert records.function_body_digest(encoded) == _digest(encoded)
    assert records.function_body_digest(encoded) != hashlib.sha256(encoded).digest()


def test_seed_hit_and_copy_on_write_share_one_digest_owner(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv("MOLT_VERIFY_FUNCTION_DIGESTS", raising=False)
    original = _function()
    _, seeds = records.encode_lowering_record(b"", [original])
    changed = {**original, "ops": [{"kind": "const", "value": 1}]}
    equal_but_distinct = dict(original)
    calls: list[dict[str, Any]] = []
    encode = records.encode_function_body

    def observed(function: dict[str, Any]) -> bytes:
        calls.append(function)
        return encode(function)

    monkeypatch.setattr(records, "encode_function_body", observed)
    owner = FunctionDigests(seeds)
    assert owner.digest(original) == seeds[0].digest
    assert owner.digest(original) == seeds[0].digest
    assert calls == []
    assert owner.digest(changed) != seeds[0].digest
    assert owner.digest(changed) == owner.digest(changed)
    assert owner.digest(equal_but_distinct) == seeds[0].digest
    assert len(calls) == 2
    assert calls[0] is changed and calls[1] is equal_but_distinct


@pytest.mark.parametrize("verify", [False, True])
def test_all_seed_shapes_are_checked_before_owner_publication(
    monkeypatch: pytest.MonkeyPatch,
    verify: bool,
) -> None:
    monkeypatch.setenv("MOLT_VERIFY_FUNCTION_DIGESTS", "1" if verify else "0")
    function = _function()
    good = records.FunctionDigestSeed(function, b"x" * 32)
    bad = records.FunctionDigestSeed(function, b"short")
    owner = FunctionDigests.__new__(FunctionDigests)

    def unexpected(_function: object) -> bytes:
        pytest.fail("debug encoding started before all seed shapes were admitted")

    monkeypatch.setattr(records, "encode_function_body", unexpected)
    with pytest.raises(ValueError, match="invalid function digest seed"):
        owner.__init__([good, bad])
    assert not hasattr(owner, "_by_identity")


def test_conflicting_seed_identity_refused() -> None:
    function = _function()
    with pytest.raises(ValueError, match="conflicting"):
        FunctionDigests(
            [
                records.FunctionDigestSeed(function, b"x" * 32),
                records.FunctionDigestSeed(function, b"y" * 32),
            ]
        )


def test_debug_seed_verification_reencodes_once_and_refuses_stale_body(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("MOLT_VERIFY_FUNCTION_DIGESTS", "1")
    function = _function()
    _, seeds = records.encode_lowering_record(b"", [function])
    encode = records.encode_function_body
    calls: list[dict[str, Any]] = []

    def observed(value: dict[str, Any]) -> bytes:
        calls.append(value)
        return encode(value)

    monkeypatch.setattr(records, "encode_function_body", observed)
    owner = FunctionDigests(seeds)
    assert len(calls) == 1 and calls[0] is function
    owner.digest(function)
    assert len(calls) == 1
    function["ops"] = [{"kind": "const", "value": 7}]
    with pytest.raises(ValueError, match="verification failed"):
        FunctionDigests(seeds)


def test_debug_wire_seed_verifies_values_without_requiring_python_field_order(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("MOLT_VERIFY_FUNCTION_DIGESTS", "1")
    function = _function()
    encoded = msgspec.msgpack.encode(
        {key: function[key] for key in sorted(function, reverse=True)}
    )
    assert encoded != records.encode_function_body(function)
    digest = records.function_body_digest(encoded)
    seed = records.FunctionWireSeed(function, digest, encoded=encoded)
    assert FunctionDigests([seed]).encoded_body(function) == encoded
    function["ops"] = [{"kind": "const", "value": 7}]
    with pytest.raises(ValueError, match="verification failed"):
        FunctionDigests([seed])


@pytest.mark.parametrize(
    ("field", "wire_value", "live_value", "has_same_bits"),
    [
        ("f_value", 0.0, -0.0, False),
        ("value", 1, True, False),
        (
            "f_value",
            struct.unpack(">d", bytes.fromhex("7ff8000000000001"))[0],
            struct.unpack(">d", bytes.fromhex("7ff8000000000001"))[0],
            True,
        ),
        (
            "f_value",
            struct.unpack(">d", bytes.fromhex("7ff8000000000001"))[0],
            struct.unpack(">d", bytes.fromhex("7ff8000000000002"))[0],
            False,
        ),
    ],
)
def test_debug_wire_seed_preserves_scalar_encoding(
    monkeypatch: pytest.MonkeyPatch,
    field: str,
    wire_value: float | int | bool,
    live_value: float | int | bool,
    has_same_bits: bool,
) -> None:
    monkeypatch.setenv("MOLT_VERIFY_FUNCTION_DIGESTS", "1")
    function = _function()
    function["ops"] = [{"kind": "const", field: wire_value}]
    encoded = records.encode_function_body(function)
    function["ops"][0][field] = live_value
    seed = records.FunctionWireSeed(
        function, records.function_body_digest(encoded), encoded=encoded
    )
    if has_same_bits:
        assert FunctionDigests([seed]).encoded_body(function) == encoded
    else:
        with pytest.raises(ValueError, match="verification failed"):
            FunctionDigests([seed])


def test_body_control_facts_travel_with_the_record_and_bind_to_their_body() -> None:
    from molt.cli.chain_control import body_function_controls, chain_control

    init = {
        "name": "pyinit.fixture",
        "params": [],
        "return_abi": "void",
        "ops": [
            {"kind": "if", "args": ["c"]},
            {"kind": "call_internal", "s_value": "chunk"},
            {"kind": "end_if"},
            {"kind": "ret_void"},
        ],
    }
    other = {"name": "py.fixture.f", "params": [], "ops": [{"kind": "ret_void"}]}
    controls = body_function_controls("fixture", [init, other])
    assert controls == [chain_control(init["ops"]), None]
    encoded, seeds = records.encode_lowering_record(b"", [init, other], controls)
    assert [seed.control for seed in seeds] == controls
    _, decoded_seeds = records.decode_function_records(
        records.decode_lowering_record(encoded)
    )
    assert [seed.control for seed in decoded_seeds] == controls

    # Facts that describe a different op count than their body are refused.
    raw = msgspec.msgpack.decode(encoded)
    body, digest, control = raw[2][0]
    control[0] += 1
    tampered = msgspec.msgpack.encode([raw[0], raw[1], [[body, digest, control]]])
    with pytest.raises(ValueError, match="control facts"):
        records.decode_function_records(records.decode_lowering_record(tampered))
    with pytest.raises(ValueError, match="align"):
        records.encode_lowering_record(b"", [init, other], controls[:1])


def test_published_source_bindings_survive_cold_and_cached_program_assembly() -> None:
    from molt.cli.function_references import FunctionReferenceIndex
    from molt.cli.frontend_integration import _plan_module_code_slots
    from molt.cli.static_module_cells import _symbol_references
    from molt.source_callable_bodies import (
        PublishedSourceFunction,
        SourceModuleBodyFacts,
    )

    name = "py.fixture.call"
    # Even a string literal can name a function of interest to the cell planner.
    ops: list[SimpleIROp] = [
        {"kind": "trace_enter_slot", "s_value": name, "value": 1},
        {"kind": "const_str", "out": "v0", "s_value": "other", "source_line": 9},
        {"kind": "trace_exit"},
        {"kind": "ret", "args": ["v0"]},
    ]
    editable = {"name": name, "module": "fixture", "params": [], "ops": ops}
    facts = SourceModuleBodyFacts(
        1,
        4,
        tuple(sorted({op["kind"] for op in ops})),
        ((0, "trace_enter_slot", None, name), (1, "const_str", 9, "other")),
    )
    source = PublishedSourceFunction(
        {k: v for k, v in editable.items() if k != "ops"},
        msgspec.Raw(msgspec.msgpack.encode(ops, order="sorted")),
        facts,
    )
    owners = {name}
    encoded, cold = records.encode_lowering_record(b"", [source], wire_owners=owners)
    _, warm = records.decode_function_records(
        records.decode_lowering_record(encoded), wire_owners=owners
    )
    for seed in (cold[0], warm[0]):
        function = seed.function
        assert isinstance(function, PublishedSourceFunction)
        assert records.encode_function_body(function) == records.encode_function_body(
            editable
        )
        assert _plan_module_code_slots("fixture", [function], owners, ())[1] == {
            name: None
        }
        assert _symbol_references([function], {"other", name}) == _symbol_references(
            [editable], {"other", name}
        )
        assert (
            FunctionReferenceIndex([function]).closure()
            == FunctionReferenceIndex([editable]).closure()
        )
        assert function.opaque
        encoded_owner = FunctionDigests([seed])
        assert encoded_owner.encoded_body(function) == records.encode_function_body(
            editable
        )
        replacement = {**function, "return_abi": "exception"}
        assert isinstance(replacement["ops"], list)
        replacement["ops"] = [*replacement["ops"][:-1], {"kind": "ret_void"}]
        assert encoded_owner.encoded_body(replacement) != records.encode_function_body(
            editable
        )
        assert encoded_owner.digest(replacement) == _digest(
            records.encode_function_body(replacement)
        )


def test_published_source_record_rejects_reassigned_assembly_observations() -> None:
    from molt.source_callable_bodies import (
        PublishedSourceFunction,
        SourceModuleBodyFacts,
    )

    ops = [
        {"kind": "trace_enter_slot", "s_value": "f", "value": 0},
        {"kind": "ret_void"},
    ]
    facts = SourceModuleBodyFacts(
        0, 2, ("ret_void", "trace_enter_slot"), ((0, "trace_enter_slot", None, "f"),)
    )
    row = PublishedSourceFunction(
        {"name": "f"}, msgspec.Raw(msgspec.msgpack.encode(ops, order="sorted")), facts
    )
    encoded, _ = records.encode_lowering_record(b"", [row], wire_owners={"f"})
    poisoned = msgspec.msgpack.decode(encoded)
    poisoned[2][0][3][0][2].append("module_get_global")
    with pytest.raises(ValueError, match="assembly facts digest mismatch"):
        records.decode_function_records(
            records.decode_lowering_record(msgspec.msgpack.encode(poisoned)),
            wire_owners={"f"},
        )


def test_rust_initializer_receipt_owns_exact_revision_and_execution(
    tmp_path: Path,
) -> None:
    from molt.backend_protocol_generated import (
        ProgramInitializer,
        ProgramInitializerBody,
        ProgramInitializerContext,
        ProgramInitializerReceipt,
        ProgramInitializerResult,
        SyntaxFactsSource,
    )
    from molt.cli.closed_world_bindings import (
        ModuleNamespaceFacts,
        summarize_module_initializer,
    )
    from molt.cli.module_source import _ModuleSourceLease
    from molt.cli.source_body_publication import (
        SourceBodyPublicationError,
        read_module_initializer,
    )
    from molt.cli.static_module_cells import (
        StaticCellPlan,
        propagate_init_once_values,
        prove_resolved_calls,
    )
    from molt.compiler_analysis.python_signature import SignatureWire
    from molt.source_callable_bodies import (
        PublishedSourceFunction,
        SourceInitializerAssembly,
        SourceInitializerDeclaration,
        SourceModuleBodyFacts,
        SourceInitializerFacts,
        SourceInitializerStore,
    )

    path = tmp_path / "fixture.py"
    path.write_text("value = 7\n", encoding="utf-8")
    old_source_key = hashlib.sha256(path.read_bytes()).hexdigest()
    context = ProgramInitializerContext(
        module="fixture",
        symbol="pyinit.fixture",
        function_prefix="py.fixture.",
        filename="fixture.py",
        mode="imported",
        requires_app_bindings=False,
        package_directory=None,
        global_layout=("value",),
        import_hook="observe_frame",
        frame_locals="may_write",
        own_namespace_deletes=(),
    )
    request = ProgramInitializer(
        source=SyntaxFactsSource(
            key=old_source_key,
            path=str(path),
            text=None,
            package=None,
            support_roots=(),
        ),
        context=context,
    )
    producer: SimpleIROp = {"kind": "const", "value": 7, "out": "v2"}
    operations: list[SimpleIROp] = [
        {"kind": "const_str", "s_value": "fixture", "out": "v0"},
        {"kind": "module_new", "args": ["v0"], "out": "v1"},
        producer,
        {"kind": "const_str", "s_value": "value", "out": "v3"},
        {"kind": "module_set_attr", "args": ["v1", "v3", "v2"]},
        {"kind": "call_func", "args": ["v1"], "out": "unused"},
        {"kind": "code_slot_set", "s_value": "pyinit.fixture", "args": ["v1", "v1"]},
        {"kind": "ret_void"},
    ]
    function = _function() | {
        "module": "fixture",
        "source_file": "fixture.py",
        "ops": operations,
    }
    body = records.encode_function_body(function)
    body_digest = records.function_body_digest(body).hex()
    receipt = ProgramInitializerReceipt(
        source_key=old_source_key,
        context=context,
        target_minor=15,
        target_sys_platform="darwin",
    )
    facts = SourceInitializerFacts(
        0,
        len(operations),
        tuple(op["kind"] for op in operations),
        (
            (0, "const_str", None, "fixture"),
            (3, "const_str", None, "value"),
            (6, "code_slot_set", None, "pyinit.fixture"),
        ),
        SourceInitializerAssembly(
            module_object_index=1,
            deletes=frozenset(),
            open_write=None,
            stores=(SourceInitializerStore(4, "value", "v2", None, True, producer),),
        ),
    )
    directory = tmp_path / "module-bodies" / body_digest[:2]
    directory.mkdir(parents=True)
    body_path = directory / f"{body_digest}.msgpack"
    body_path.write_bytes(body)
    result = ProgramInitializerResult(
        publication=receipt,
        bodies=(
            ProgramInitializerBody(
                digest=body_digest,
                assembly=msgspec.msgpack.encode((facts, None)).hex(),
                wire_size=len(body),
            ),
        ),
        source_parsed=False,
        refusal=None,
    )
    source = _ModuleSourceLease.path_backed(path)
    admitted = read_module_initializer(
        tmp_path, request, result, source, target_minor=15, platform="darwin"
    )
    (published,) = admitted["functions"]
    assert isinstance(published, PublishedSourceFunction) and published.opaque
    initializer = summarize_module_initializer("fixture", [published])
    (assignment,) = initializer.stores["value"]
    assert initializer.unconditional(assignment)
    assert initializer.producers["pyinit.fixture", "v2"] == producer
    functions = list(admitted["functions"])
    assert not prove_resolved_calls(
        functions,
        {"fixture": functions.copy()},
        StaticCellPlan(),
        namespaces={"fixture": ModuleNamespaceFacts(frozenset(), None)},
    )
    assert functions[0] is published
    assert published.opaque and published.decode_ns == 0
    assert admitted["function_digest_seeds"][0].encoded == body
    with pytest.raises(
        SourceBodyPublicationError, match="different source or execution"
    ):
        read_module_initializer(
            tmp_path, request, result, source, target_minor=12, platform="darwin"
        )
    from io import BytesIO

    from molt.cli.backend_ir_transport import BackendIrProgram

    header = {**function, "ops": []}
    held_result = msgspec.structs.replace(
        result,
        bodies=(
            msgspec.structs.replace(
                result.bodies[0],
                assembly=msgspec.msgpack.encode((facts, header)).hex(),
                wire_size=None,
            ),
        ),
    )
    reads: list[str] = []

    def materialize(digest: str) -> bytes:
        reads.append(digest)
        return body

    body_path.unlink()
    held = read_module_initializer(
        tmp_path,
        request,
        held_result,
        source,
        target_minor=15,
        platform="darwin",
        materialize=materialize,
    )
    held_function = held["functions"][0]
    seeds = held["function_digest_seeds"]
    program = BackendIrProgram({"functions": [held_function]}, FunctionDigests(seeds))
    untouched = program.positions_to_ship_for_link()
    assert untouched == ()
    lease = BytesIO()
    program.write(lease, shipped=untouched)
    wire = msgspec.msgpack.decode(lease.getvalue())
    assert wire["function_bodies"] == []
    assert wire["function_digests"] == bytes.fromhex(body_digest)
    assert reads == []
    held_function["ops"][0]["s_value"] = "edited"
    edited = FunctionDigests(seeds)
    assert not edited.resident(held_function)
    assert edited.digest(held_function) != bytes.fromhex(body_digest)
    assert reads == [body_digest]
    # Taking the provider's declaration alongside its initializer neither
    # opens the siblings nor substitutes a different paused code owner.
    declared_symbol = "py.fixture.read"
    declared_header = {
        **header,
        "name": declared_symbol,
        "params": ["arg", "opt"],
        "return_abi": "value",
    }
    signature: SignatureWire = {
        "positional": ["arg"],
        "positional_only": 1,
        "keyword_only": ["opt"],
        "positional_defaults": 0,
        "keyword_only_defaults": ["opt"],
        "var_positional": False,
        "var_keyword": False,
    }
    declared_operations: list[SimpleIROp] = [
        {"kind": "const_str", "s_value": "value", "out": "key"},
        {"kind": "module_get_global", "args": ["self_module", "key"], "out": "global"},
        {"kind": "ret", "args": ["global"]},
    ]
    declared_body = records.encode_function_body(
        declared_header | {"ops": declared_operations}
    )
    combined_facts = msgspec.structs.replace(
        facts,
        string_operands=(
            *facts.string_operands,
            (7, "code_slot_set", None, declared_symbol),
        ),
        op_count=facts.op_count + 1,
        initializer=msgspec.structs.replace(
            facts.initializer,
            declarations={
                declared_symbol: SourceInitializerDeclaration(signature, (), ())
            },
        ),
    )
    declaration_facts = SourceModuleBodyFacts(
        0,
        len(declared_operations),
        tuple(op["kind"] for op in declared_operations),
        ((0, "const_str", None, "value"),),
    )
    sibling = ProgramInitializerBody(
        digest=records.function_body_digest(declared_body).hex(),
        assembly=msgspec.msgpack.encode((declaration_facts, declared_header)).hex(),
        wire_size=None,
    )
    combined = msgspec.structs.replace(
        held_result,
        bodies=(
            msgspec.structs.replace(
                held_result.bodies[0],
                assembly=msgspec.msgpack.encode((combined_facts, header)).hex(),
            ),
            sibling,
        ),
    )

    def materialize_declared(digest: str) -> bytes:
        assert digest == sibling.digest
        reads.append(digest)
        return declared_body

    admitted_module = read_module_initializer(
        tmp_path,
        request,
        combined,
        source,
        target_minor=15,
        platform="darwin",
        materialize=materialize_declared,
    )
    assert admitted_module["func_code_ids"] == {"pyinit.fixture": 0, declared_symbol: 1}
    declaration = admitted_module["function_metadata"][declared_symbol][
        "callable_declaration"
    ]
    assert declaration["positional_only"] == ["arg"]
    nested_symbol = "py.fixture.read_make"
    parent_facts = msgspec.structs.replace(
        declaration_facts,
        op_count=declaration_facts.op_count + 1,
        string_operands=(
            *declaration_facts.string_operands,
            (3, "code_slot_set", None, nested_symbol),
        ),
    )
    parent = msgspec.structs.replace(
        sibling,
        assembly=msgspec.msgpack.encode((parent_facts, declared_header)).hex(),
    )
    nested_header = {**declared_header, "name": nested_symbol}
    nested_body = records.encode_function_body(
        nested_header | {"ops": declared_operations}
    )
    nested = ProgramInitializerBody(
        digest=records.function_body_digest(nested_body).hex(),
        assembly=msgspec.msgpack.encode((declaration_facts, nested_header)).hex(),
        wire_size=None,
    )
    all_declarations = msgspec.structs.replace(
        combined_facts,
        initializer=msgspec.structs.replace(
            combined_facts.initializer,
            declarations={
                **combined_facts.initializer.declarations,
                nested_symbol: SourceInitializerDeclaration(signature, (), ()),
            },
        ),
    )
    root = msgspec.structs.replace(
        combined.bodies[0],
        assembly=msgspec.msgpack.encode((all_declarations, header)).hex(),
    )
    before = len(reads)
    # A body can arrive before the enclosing executable that publishes it.
    nested_result = msgspec.structs.replace(combined, bodies=(root, nested, parent))
    admitted_nested = read_module_initializer(
        tmp_path,
        request,
        nested_result,
        source,
        target_minor=15,
        platform="darwin",
        materialize=materialize_declared,
    )
    assert admitted_nested["func_code_ids"] == {
        "pyinit.fixture": 0,
        declared_symbol: 1,
        nested_symbol: 2,
    }
    counts = admitted_nested["source_lowering_counts"]
    assert counts["rust_module_initializers"] == 1
    assert counts["rust_bodies"] == 3
    assert (
        counts["rust_ops"]
        == all_declarations.op_count
        + parent_facts.op_count
        + declaration_facts.op_count
    )
    assert "python_bodies" not in counts
    assert len(reads) == before
    with pytest.raises(SourceBodyPublicationError, match="exact code ownership"):
        read_module_initializer(
            tmp_path,
            request,
            msgspec.structs.replace(nested_result, bodies=(root, nested, sibling)),
            source,
            target_minor=15,
            platform="darwin",
            materialize=materialize_declared,
        )
    variadic = SourceInitializerDeclaration(
        {**signature, "var_positional": True, "var_keyword": True},
        (),
        ("captured",),
        vararg="items",
        varkw="options",
    )
    closure_facts = msgspec.structs.replace(
        combined_facts,
        initializer=msgspec.structs.replace(
            combined_facts.initializer, declarations={declared_symbol: variadic}
        ),
    )
    closure_initializer = msgspec.structs.replace(
        combined.bodies[0],
        assembly=msgspec.msgpack.encode((closure_facts, header)).hex(),
    )
    missing_closure = ["arg", "items", "opt", "options"]
    wrong_order = ["__molt_closure__", "arg", "opt", "items", "options"]
    for params in (missing_closure, wrong_order):
        bad_header = dict(declared_header, params=params)
        bad_body = records.encode_function_body(
            bad_header | {"ops": declared_operations}
        )
        bad_sibling = msgspec.structs.replace(
            sibling,
            digest=records.function_body_digest(bad_body).hex(),
            assembly=msgspec.msgpack.encode((declaration_facts, bad_header)).hex(),
        )
        with pytest.raises(SourceBodyPublicationError, match="supported call shape"):
            read_module_initializer(
                tmp_path,
                request,
                msgspec.structs.replace(
                    combined, bodies=(closure_initializer, bad_sibling)
                ),
                source,
                target_minor=15,
                platform="darwin",
                materialize=lambda _digest: pytest.fail(
                    "read rejected closure operations"
                ),
            )
    closure_header = dict(
        declared_header, params=["__molt_closure__", *missing_closure]
    )
    closure_body = records.encode_function_body(
        closure_header | {"ops": declared_operations}
    )
    closure_sibling = msgspec.structs.replace(
        sibling,
        digest=records.function_body_digest(closure_body).hex(),
        assembly=msgspec.msgpack.encode((declaration_facts, closure_header)).hex(),
    )
    admitted_closure = read_module_initializer(
        tmp_path,
        request,
        msgspec.structs.replace(
            combined, bodies=(closure_initializer, closure_sibling)
        ),
        source,
        target_minor=15,
        platform="darwin",
        materialize=lambda _digest: pytest.fail("read held closure operations"),
    )
    closure_declaration = admitted_closure["function_metadata"][declared_symbol][
        "callable_declaration"
    ]
    assert closure_declaration["positional_only"] == ["arg"]
    assert closure_declaration["freevars"] == ["captured"]
    assert (closure_declaration["vararg"], closure_declaration["varkw"]) == (
        "items",
        "options",
    )
    assert declaration["keyword_defaults"] == ["opt"]
    assert admitted_module["source_lowering_counts"]["rust_bodies"] == 2
    initializer, declared_function = admitted_module["functions"]
    assert initializer.opaque and declared_function.opaque
    assert reads == [body_digest]
    module_functions = [initializer, declared_function]
    modules = {"fixture": module_functions.copy()}
    plan = StaticCellPlan(init_once={"fixture": {}})
    assert not prove_resolved_calls(
        module_functions,
        modules,
        plan,
        namespaces={"fixture": ModuleNamespaceFacts(frozenset(), None)},
    )
    assert propagate_init_once_values(module_functions, modules, plan) == 0
    assert reads == [body_digest]
    assert declared_function["ops"] == declared_operations
    assert initializer.opaque
    assert reads == [body_digest, sibling.digest]
    with pytest.raises(
        SourceBodyPublicationError, match="lost its exact code ownership"
    ):
        read_module_initializer(
            tmp_path,
            request,
            msgspec.structs.replace(combined, bodies=combined.bodies[:1]),
            source,
            target_minor=15,
            platform="darwin",
            materialize=materialize_declared,
        )
    before = path.stat()
    path.write_text("value = 8\n", encoding="utf-8")
    os.utime(path, ns=(before.st_atime_ns, before.st_mtime_ns))
    edited_path = path.stat()
    assert (edited_path.st_size, edited_path.st_mtime_ns) == (
        before.st_size,
        before.st_mtime_ns,
    )
    new_key = hashlib.sha256(path.read_bytes()).hexdigest()
    new_request = msgspec.structs.replace(
        request, source=msgspec.structs.replace(request.source, key=new_key)
    )
    with pytest.raises(
        SourceBodyPublicationError, match="different source or execution"
    ):
        read_module_initializer(
            tmp_path,
            new_request,
            result,
            _ModuleSourceLease.path_backed(path),
            target_minor=15,
            platform="darwin",
        )


def test_opaque_body_stays_closed_without_binding_or_cell_candidates() -> None:
    from molt.cli.closed_world_bindings import (
        ClosedWorldBinder,
        summarize_module_initializer,
    )
    from molt.cli.static_module_cells import InitOnce, _ModuleExecution, init_dominance
    from molt.compiler_analysis.python_import_redirects import NO_IMPORT_REDIRECTS
    from molt.source_callable_bodies import (
        PublishedSourceFunction,
        SourceModuleBodyFacts,
    )

    operations: list[SimpleIROp] = [
        {"kind": "const_str", "s_value": "external", "out": "key"},
        {"kind": "module_get_global", "args": ["module", "key"], "out": "receiver"},
        {
            "kind": "get_attr_generic_obj",
            "args": ["receiver"],
            "s_value": "member",
            "out": "value",
        },
        {"kind": "ret", "args": ["value"]},
    ]
    body = PublishedSourceFunction(
        {"name": "py.provider.read"},
        msgspec.Raw(msgspec.msgpack.encode(operations)),
        SourceModuleBodyFacts(
            0,
            len(operations),
            tuple(operation["kind"] for operation in operations),
            (
                (0, "const_str", None, "external"),
                (2, "get_attr_generic_obj", None, "member"),
            ),
        ),
    )
    initializer = summarize_module_initializer("provider", [body])
    binder = ClosedWorldBinder({"provider": initializer}, {}, {}, NO_IMPORT_REDIRECTS)
    assert binder.bind("provider", body) is None
    assert body.opaque
    execution = _ModuleExecution(
        "provider",
        [body],
        lambda: pytest.fail("computed unused call entries"),
        initializer,
    )
    stable = InitOnce("other", function="pyinit.provider", index=1)
    assert not init_dominance(execution, {"other": stable}).reads
    assert body.opaque
