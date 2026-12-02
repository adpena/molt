from __future__ import annotations

from tests.runtime_build_identity_helper import runtime_cargo_environment_inputs

from pathlib import Path
import hashlib
from io import BytesIO
import os

import pytest

from molt.cli.static_archive_identity import (
    StaticArchiveMember,
    _static_archive_stream_identity,
    StaticArchiveIdentityError,
    artifact_content_identity,
    capture_archive_artifact_identity,
    static_archive_identity,
    validate_artifact_content_identity,
    visit_static_archive_members,
)
from molt.cli.native_link_manifest import (
    NativeLinkDependencyManifestError,
    read_native_link_dependency_manifest,
    write_native_link_dependency_manifest,
)
from molt.process_environment import ProcessEnvironment
from molt.toolchain_identity import open_stable_regular_file
from molt.cli.link_fingerprints import _link_fingerprint
from molt.cli.runtime_fingerprints import (
    _runtime_artifact_fingerprint_matches,
    _write_runtime_fingerprint,
)
from tests.cli.native_link_test_support import RUNTIME_BUILD_IDENTITY
from tools.native_link_benchmark import collect_input_facts


_SOURCE_FINGERPRINT = {
    "hash": "1" * 64,
    "inputs_digest": "2" * 64,
    "meta_digest": "3" * 64,
    "rustc": "rustc test",
}


@pytest.mark.parametrize("schema", ["bytes", "archive"])
@pytest.mark.parametrize("mutation", ["float", "bool", "negative", "extra", "digest"])
def test_artifact_receipts_reject_resealed_shape_and_numeric_coercion(
    schema: str, mutation: str
) -> None:
    from molt.cli.runtime_fingerprints import _runtime_fingerprint_payload_is_valid

    receipt = (
        {"schema": "molt.artifact-bytes.v1", "sha256": "a" * 64, "size_bytes": 1}
        if schema == "bytes"
        else {
            "schema": "molt.static-archive-semantic.v1",
            "semantic_sha256": "a" * 64,
            "member_count": 1,
            "content_size_bytes": 1,
        }
    )
    assert validate_artifact_content_identity(receipt) == receipt
    count_key = "size_bytes" if schema == "bytes" else "member_count"
    if mutation in {"float", "bool", "negative"}:
        receipt[count_key] = {"float": 1.0, "bool": True, "negative": -1}[mutation]
    elif mutation == "extra":
        receipt["unknown"] = "resealed"
    else:
        receipt["sha256" if schema == "bytes" else "semantic_sha256"] = "A" * 64
    with pytest.raises(StaticArchiveIdentityError, match="artifact content identity"):
        validate_artifact_content_identity(receipt)
    assert not _runtime_fingerprint_payload_is_valid(
        {
            "version": 3,
            **_SOURCE_FINGERPRINT,
            "artifact_content_identity": receipt,
        }
    )


def _header(name: str, size: int, *, timestamp: int) -> bytes:
    fields = (
        name.encode("ascii").ljust(16),
        str(timestamp).encode("ascii").ljust(12),
        b"0".ljust(6),
        b"0".ljust(6),
        b"100644".ljust(8),
        str(size).encode("ascii").ljust(10),
        b"`\n",
    )
    result = b"".join(fields)
    assert len(result) == 60
    return result


def _member(name: str, payload: bytes, *, timestamp: int) -> bytes:
    body = _header(name, len(payload), timestamp=timestamp) + payload
    return body + (b"\n" if len(payload) & 1 else b"")


def _archive(
    path: Path,
    *,
    style: str,
    rustc_id: str,
    timestamp: int = 0,
    symbol_table: bytes = b"derived-symbol-index",
    member_prefix: str = "",
    payloads: tuple[tuple[str, bytes], ...] = (
        ("alpha", b"object-alpha"),
        ("beta", b"object-beta"),
        ("dependency", b"object-dependency"),
    ),
) -> None:
    names = tuple(
        (
            (
                f"{member_prefix}molt_runtime.{token}.{rustc_id}.rcgu.o"
                if style == "coff"
                else (
                    f"{member_prefix}libmolt_runtime.molt_runtime.{rustc_id}"
                    f"-cgu.{index}.rcgu.o"
                )
            )
            if token != "dependency"
            else "dependency.0123456789abcdef-cgu.00.rcgu.o"
        )
        for index, (token, _payload) in enumerate(payloads)
    )
    parts = [b"!<arch>\n"]
    if style in {"gnu", "coff"}:
        parts.append(_member("/", symbol_table, timestamp=timestamp))
        separator = b"/\n" if style == "gnu" else b"\0"
        offsets: list[int] = []
        long_names = bytearray()
        for name in names:
            offsets.append(len(long_names))
            long_names.extend(name.encode("utf-8") + separator)
        parts.append(_member("//", bytes(long_names), timestamp=timestamp))
        for offset, (_token, payload) in zip(offsets, payloads, strict=True):
            parts.append(_member(f"/{offset}", payload, timestamp=timestamp))
    elif style == "bsd":
        parts.append(_member("__.SYMDEF/", symbol_table, timestamp=timestamp))
        for name, (_token, payload) in zip(names, payloads, strict=True):
            encoded_name = name.encode("utf-8")
            parts.append(
                _member(
                    f"#1/{len(encoded_name)}",
                    encoded_name + payload,
                    timestamp=timestamp,
                )
            )
    else:  # pragma: no cover - test helper contract
        raise AssertionError(style)
    path.write_bytes(b"".join(parts))


@pytest.mark.parametrize("suffix", [".a", ".lib", ".o", ".wasm"])
def test_artifact_identity_observes_same_size_preserved_mtime_mutation(
    tmp_path: Path, suffix: str
) -> None:
    path = tmp_path / ("artifact" + suffix)
    before_bytes = b"before"
    after_bytes = b"after!"
    if suffix in {".a", ".lib"}:
        before_bytes = b"!<arch>\n" + _member("object.o/", before_bytes, timestamp=0)
        after_bytes = b"!<arch>\n" + _member("object.o/", after_bytes, timestamp=0)
    path.write_bytes(before_bytes)
    before = artifact_content_identity(path)
    metadata = path.stat()
    path.write_bytes(after_bytes)
    os.utime(path, ns=(metadata.st_atime_ns, metadata.st_mtime_ns))
    assert path.stat().st_size == metadata.st_size
    assert artifact_content_identity(path) != before


@pytest.mark.parametrize("name", ["//", "#1/16777217"])
@pytest.mark.parametrize("reader", ["identity", "visitor"])
def test_archive_name_metadata_is_bounded_before_allocation(
    tmp_path: Path, name: str, reader: str
) -> None:
    path = tmp_path / "oversized.a"
    path.write_bytes(b"!<arch>\n" + _header(name, 16_777_217, timestamp=0))
    with pytest.raises(StaticArchiveIdentityError, match="bounded input limit"):
        if reader == "identity":
            artifact_content_identity(path)
        else:
            visit_static_archive_members(path, visit_member=lambda member, stream: None)


@pytest.mark.parametrize("style", ("coff", "gnu", "bsd"))
def test_semantic_identity_ignores_derived_tables_and_root_rustc_id(
    tmp_path: Path, style: str
) -> None:
    first = tmp_path / f"first-{style}.a"
    second = tmp_path / f"second-{style}.a"
    _archive(first, style=style, rustc_id="1ho179r", timestamp=0)
    _archive(
        second,
        style=style,
        rustc_id="19quida",
        timestamp=1_825_020_000,
        symbol_table=b"different-derived-symbol-index",
    )

    expected_semantics = static_archive_identity(first)
    for path in (first, second):
        raw = path.read_bytes()
        with BytesIO() as staged:
            with open_stable_regular_file(path, label="test archive") as opened:
                identity, semantic = capture_archive_artifact_identity(
                    opened, stage=staged
                )
            assert staged.getvalue() == raw
        assert identity.sha256 == hashlib.sha256(raw).hexdigest()
        assert identity.size == len(raw)
        assert semantic == expected_semantics
    assert first.read_bytes() != second.read_bytes()
    assert static_archive_identity(second) == expected_semantics


@pytest.mark.parametrize("change", ("content", "member", "order"))
def test_semantic_identity_detects_link_relevant_change(
    tmp_path: Path, change: str
) -> None:
    baseline = tmp_path / "baseline.a"
    changed = tmp_path / "changed.a"
    payloads = (
        ("alpha", b"object-alpha"),
        ("beta", b"object-beta"),
        ("dependency", b"object-dependency"),
    )
    _archive(baseline, style="gnu", rustc_id="root123", payloads=payloads)
    if change == "content":
        changed_payloads = (payloads[0], ("beta", b"object-drift"), payloads[2])
    elif change == "member":
        changed_payloads = (payloads[0], payloads[1], ("renamed", payloads[2][1]))
    else:
        changed_payloads = (payloads[1], payloads[0], payloads[2])
    _archive(changed, style="gnu", rustc_id="root123", payloads=changed_payloads)

    assert static_archive_identity(baseline) != static_archive_identity(changed)


def test_byte_artifacts_keep_exact_identity_and_thin_archives_fail_closed(
    tmp_path: Path,
) -> None:
    artifact = tmp_path / "runtime.dll"
    artifact.write_bytes(b"first")
    before = artifact_content_identity(artifact)
    artifact.write_bytes(b"other")
    assert artifact_content_identity(artifact) != before

    thin = tmp_path / "runtime.a"
    thin.write_bytes(b"!<thin>\n")
    with pytest.raises(StaticArchiveIdentityError, match="not self-contained"):
        static_archive_identity(thin)

    malformed = tmp_path / "malformed.lib"
    malformed.write_bytes(b"!<arch>\nnot a complete header")
    with pytest.raises(StaticArchiveIdentityError, match="header is invalid"):
        artifact_content_identity(malformed)


def test_semantic_identity_does_not_normalize_unrelated_or_path_names(
    tmp_path: Path,
) -> None:
    baseline = tmp_path / "baseline.a"
    changed_dependency = tmp_path / "changed-dependency.a"
    path_changed = tmp_path / "path-changed.a"
    _archive(baseline, style="gnu", rustc_id="root123")
    _archive(
        changed_dependency,
        style="gnu",
        rustc_id="root123",
        payloads=(
            ("alpha", b"object-alpha"),
            ("beta", b"object-beta"),
            ("dependency-other", b"object-dependency"),
        ),
    )
    _archive(
        path_changed,
        style="gnu",
        rustc_id="root123",
        member_prefix="path/",
        payloads=(
            ("alpha", b"object-alpha"),
            ("beta", b"object-beta"),
            ("dependency", b"object-dependency"),
        ),
    )

    assert static_archive_identity(changed_dependency) != static_archive_identity(
        baseline
    )
    assert static_archive_identity(path_changed) != static_archive_identity(baseline)


def test_fingerprint_and_manifest_share_semantic_archive_authority(
    tmp_path: Path,
) -> None:
    runtime = tmp_path / "dev-fast" / "libmolt_runtime.a"
    runtime.parent.mkdir()
    fingerprint_path = tmp_path / "runtime.fingerprint.json"
    _archive(runtime, style="coff", rustc_id="first123")
    link_command = ["clang", str(runtime), "-o", "program"]
    initial_link = _link_fingerprint(
        project_root=tmp_path,
        inputs=[runtime],
        link_cmd=link_command,
    )
    assert initial_link is not None
    initial_benchmark = collect_input_facts({"runtime": runtime})
    _write_runtime_fingerprint(
        fingerprint_path,
        dict(_SOURCE_FINGERPRINT),
        artifact=runtime,
        cargo_environment=runtime_cargo_environment_inputs(),
    )
    write_native_link_dependency_manifest(
        "",
        cargo_stderr="note: native-static-libs: -lc\n",
        runtime_lib=runtime,
        cargo_profile="dev-fast",
        target_triple=None,
        runtime_build_identity=RUNTIME_BUILD_IDENTITY,
        cargo_environment=runtime_cargo_environment_inputs(),
    )

    _archive(
        runtime,
        style="coff",
        rustc_id="second99",
        timestamp=42,
        symbol_table=b"regenerated-index",
    )
    scratch = tmp_path / "scratch" / "libmolt_runtime.a"
    scratch.parent.mkdir()
    _archive(scratch, style="coff", rustc_id="third777", timestamp=99)
    assert runtime.read_bytes() != scratch.read_bytes()
    assert artifact_content_identity(runtime) == artifact_content_identity(scratch)
    equivalent_link = _link_fingerprint(
        project_root=tmp_path,
        inputs=[runtime],
        link_cmd=link_command,
        stored_fingerprint=initial_link,
    )
    assert equivalent_link is not None
    assert equivalent_link["hash"] == initial_link["hash"]
    equivalent_benchmark = collect_input_facts({"runtime": runtime})
    assert equivalent_benchmark["fingerprint"] == initial_benchmark["fingerprint"]
    assert _runtime_artifact_fingerprint_matches(
        runtime,
        dict(_SOURCE_FINGERPRINT),
        fingerprint_path,
        environment=ProcessEnvironment(os.environ),
        require_artifact_digest=True,
    )
    read_native_link_dependency_manifest(
        runtime,
        target_triple=None,
        runtime_build_identity=RUNTIME_BUILD_IDENTITY,
    )

    _archive(
        runtime,
        style="coff",
        rustc_id="third456",
        payloads=(
            ("alpha", b"changed-code"),
            ("beta", b"object-beta"),
            ("dependency", b"object-dependency"),
        ),
    )
    assert artifact_content_identity(runtime) != artifact_content_identity(scratch)
    changed_link = _link_fingerprint(
        project_root=tmp_path,
        inputs=[runtime],
        link_cmd=link_command,
        stored_fingerprint=equivalent_link,
    )
    assert changed_link is not None
    assert changed_link["hash"] != equivalent_link["hash"]
    changed_benchmark = collect_input_facts({"runtime": runtime})
    assert changed_benchmark["fingerprint"] != equivalent_benchmark["fingerprint"]
    assert not _runtime_artifact_fingerprint_matches(
        runtime,
        dict(_SOURCE_FINGERPRINT),
        fingerprint_path,
        environment=ProcessEnvironment(os.environ),
        require_artifact_digest=True,
    )
    with pytest.raises(NativeLinkDependencyManifestError, match="digest mismatch"):
        read_native_link_dependency_manifest(
            runtime,
            target_triple=None,
            runtime_build_identity=RUNTIME_BUILD_IDENTITY,
        )


@pytest.mark.parametrize("reader", ["identity", "visitor"])
@pytest.mark.parametrize(
    "body",
    [
        b"incomplete header",
        _header("object.o/", 12, timestamp=0) + b"x" * 11,
        _header("/", 12, timestamp=0) + b"x" * 11,
        _header("object.o/", 1, timestamp=0) + b"x\0",
        _member("/0", b"object", timestamp=0),
        _member("//", b"name/\n", timestamp=0) + _member("/99", b"object", timestamp=0),
        _member("//", b"name/\n", timestamp=0)
        + _member("/bad", b"object", timestamp=0),
        _member("//", b"\xff/\n", timestamp=0) + _member("/0", b"object", timestamp=0),
        _member("#1/10", b"short", timestamp=0),
        _member("#1/1", b"\xffobject", timestamp=0),
        _member("/", b"index", timestamp=0) + b"bad trailing header",
    ],
)
def test_identity_and_shape_visitor_share_strict_archive_envelope(
    tmp_path, reader, body
):
    path = tmp_path / "malformed.a"
    path.write_bytes(b"!<arch>\n" + body)
    visited = []
    with pytest.raises(StaticArchiveIdentityError):
        if reader == "identity":
            static_archive_identity(path)
        else:
            visit_static_archive_members(
                path, visit_member=lambda member, stream: visited.append(member)
            )
    assert visited == [], "framing must be complete before any consumer sees a member"


@pytest.mark.parametrize("magic", [b"!<thin>\n", b"invalid!", b"!<arch>"])
def test_shape_visitor_rejects_thin_and_invalid_containers(tmp_path, magic):
    path = tmp_path / "invalid.a"
    path.write_bytes(magic)
    with pytest.raises(StaticArchiveIdentityError):
        visit_static_archive_members(path, visit_member=lambda member, stream: None)


def test_shape_visitor_keeps_exact_member_extents_and_stable_handle_custody(tmp_path):
    path = tmp_path / "archive.a"
    path.write_bytes(b"!<arch>\n" + _member("object.o/", b"payload", timestamp=0))

    def mutate_during_visit(member: StaticArchiveMember, stream):
        assert member.name == "object.o"
        assert member.content_offset == 68
        assert member.size == 7
        stream.seek(member.content_offset)
        assert stream.read(member.size) == b"payload"
        path.write_bytes(b"changed")

    with pytest.raises(StaticArchiveIdentityError, match="changed"):
        visit_static_archive_members(path, visit_member=mutate_during_visit)


@pytest.mark.parametrize(
    "defect",
    [
        None,
        "wrong-padding",
        "extra-padding",
        "gnu-name",
        "elf-object",
        "retagged-output",
    ],
)
def test_original_worker_bytes_admit_only_documented_darwin_member_padding(
    tmp_path, defect
):
    import hashlib
    from molt.backend_protocol import BackendStdlibOrigin
    from tests.native_artifact_fixtures import native_relocatable_object

    target = (
        "x86_64-unknown-linux-gnu" if defect == "elf-object" else "aarch64-apple-darwin"
    )
    # An independent native fixture with a one-byte body tail makes padding visible.
    original = native_relocatable_object(target_triple=target) + b"x"
    padding = (-len(original)) % 8
    assert padding
    suffix = b"\n" * padding
    if defect == "wrong-padding":
        suffix = b"\0" * padding
    elif defect == "extra-padding":
        suffix += b"\n" * 8
    name = b"molt_00000000.o"
    if defect == "gnu-name":
        member = _member(name.decode() + "/", original + suffix, timestamp=0)
    else:
        # Name padding is NUL; member-data padding is NEWLINE, distinct domains.
        encoded_name = name + b"\0" * 2
        member = _member(
            f"#1/{len(encoded_name)}", encoded_name + original + suffix, timestamp=0
        )
    archive = b"!<arch>\n" + member
    path = tmp_path / "stdlib.a"
    path.write_bytes(archive)

    def content(data):
        return {"sha256": hashlib.sha256(data).hexdigest(), "size": len(data)}

    payload = {
        "schema": "molt.stdlib-archive-origin.v2",
        "content_key": None,
        "output": content(archive),
        "workers": [
            {
                "schema": "molt.native-worker-origin.v2",
                "process_id": 37,
                "scope": "a" * 64,
                "input": content(b"job"),
                "output": content(original),
            }
        ],
    }
    if defect == "retagged-output":
        payload["output"] = content(archive + b"x")
    observation = BackendStdlibOrigin.from_payload(payload)
    if defect:
        with pytest.raises(ValueError):
            observation.verify_output(path)
    else:
        observation.verify_output(path)
        seen = []
        visit_static_archive_members(
            path, visit_member=lambda member, stream: seen.append(member)
        )
        assert seen[0].name_format == "bsd-extended"
        assert seen[0].size == len(original) + padding


def test_full_archive_capture_is_forward_only_with_trailing_gnu_name_table(
    tmp_path: Path,
) -> None:
    # A GNU reference may precede its name table. Derived members and
    # padding still contribute to the physical identity and the staged file.
    data = b"!<arch>\n" + b"".join(
        (
            _member("/", b"index", timestamp=1),
            _member("/0", b"abc", timestamp=2),
            _member("/0", b"", timestamp=3),
            _member("//", b"object-with-a-long-name.o/\n", timestamp=4),
        )
    )
    path = tmp_path / "example.a"
    path.write_bytes(data)
    expected = static_archive_identity(path, visit_member=lambda _member, _stream: None)

    class ForwardOnly(BytesIO):
        def seek(self, offset: int, whence: int = 0) -> int:
            raise AssertionError(f"second archive traversal at {offset} ({whence})")

    staged = bytearray()
    result = _static_archive_stream_identity(
        ForwardOnly(data), archive_size=len(data), whole_update=staged.extend
    )
    assert result == expected
    assert result["member_count"] == 2
    assert result["content_size_bytes"] == 3
    assert bytes(staged) == data


@pytest.mark.parametrize("member", [b"", _member("item/", b"a", timestamp=0)])
def test_forward_capture_rejects_missing_declared_byte_at_header_boundary(
    member: bytes,
) -> None:
    data = b"!<arch>\n" + member
    with pytest.raises(StaticArchiveIdentityError, match="truncated"):
        _static_archive_stream_identity(
            BytesIO(data), archive_size=len(data) + 1, whole_update=bytearray().extend
        )
