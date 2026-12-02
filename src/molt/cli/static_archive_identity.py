from __future__ import annotations

import hashlib
from contextlib import contextmanager, nullcontext
from collections.abc import Generator
from dataclasses import dataclass
from pathlib import Path
import re
from typing import BinaryIO, Callable, Mapping, Literal

from molt.toolchain_identity import (
    StableRegularFileHandle,
    StableRegularFileIdentity,
    StableRegularFileObservation,
    open_stable_regular_file,
    stable_regular_file_handle_identity,
)
from molt.exact_json import string_keyed_mapping
from molt.cli.runtime_identity_schema import RUNTIME_ARTIFACT_METADATA_MAX_BYTES


_ARCHIVE_MAGIC = b"!<arch>\n"
_THIN_ARCHIVE_MAGIC = b"!<thin>\n"
_HEADER_SIZE = 60
_IDENTITY_SCHEMA = "molt.static-archive-semantic.v1"
_BYTE_IDENTITY_SCHEMA = "molt.artifact-bytes.v1"
_DERIVED_MEMBER_NAMES = frozenset(
    {
        "/",
        "//",
        "/SYM64/",
        "__.SYMDEF",
        "__.SYMDEF SORTED",
        "__.SYMDEF_64",
        "__.SYMDEF_64 SORTED",
        "__.LLVM_SYM_TAB",
    }
)
_MSVC_RUST_CGU_RE = re.compile(
    r"^(?P<crate>molt_[A-Za-z0-9_]+)(?:-(?P<file_id>[0-9a-f]+))?\."
    r"(?P<cgu>[0-9a-z]+)\."
    r"(?P<crate_id>[0-9a-z]+)(?P<suffix>\.rcgu\.o)$"
)
_UNIX_RUST_CGU_RE = re.compile(
    r"^(?P<library>lib)?(?P<crate>molt_[A-Za-z0-9_]+)"
    r"(?:-(?P<file_id>[0-9a-f]+))?\.(?P=crate)\."
    r"(?P<crate_id>[0-9a-z]+)(?P<suffix>-cgu\.[0-9]+\.rcgu\.o)$"
)


class StaticArchiveIdentityError(ValueError):
    """The archive is malformed or changed while its semantic identity was read."""


@dataclass(frozen=True, slots=True)
class StaticArchiveMember:
    """One resolved, non-index member in a self-contained archive."""

    name: str
    content_offset: int
    size: int
    name_format: Literal["bsd-extended", "short-or-gnu"]


@dataclass(frozen=True, slots=True)
class StaticArchiveMemberIdentity:
    """Ordered content identity; duplicate member names are not aliases."""

    ordinal: int
    member: StaticArchiveMember
    sha256: str


StaticArchiveMemberVisitor = Callable[[StaticArchiveMember, BinaryIO], None]


def validate_artifact_content_identity(value: object) -> Mapping[str, object]:
    """Admit one exact artifact receipt without Python numeric coercion."""
    receipt = string_keyed_mapping(value)
    if receipt is None:
        raise StaticArchiveIdentityError("artifact content identity must be an object")
    schema = receipt.get("schema")
    if schema == _BYTE_IDENTITY_SCHEMA:
        digest_key = "sha256"
        count_keys = ("size_bytes",)
    elif schema == _IDENTITY_SCHEMA:
        digest_key = "semantic_sha256"
        count_keys = ("member_count", "content_size_bytes")
    else:
        raise StaticArchiveIdentityError(
            "artifact content identity schema is unsupported"
        )
    if set(receipt) != {"schema", digest_key, *count_keys}:
        raise StaticArchiveIdentityError("artifact content identity shape is invalid")
    digest = receipt.get(digest_key)
    if not isinstance(digest, str) or re.fullmatch(r"[0-9a-f]{64}", digest) is None:
        raise StaticArchiveIdentityError("artifact content identity digest is invalid")
    for key in count_keys:
        count = receipt.get(key)
        if type(count) is not int or count < 0:
            raise StaticArchiveIdentityError(
                f"artifact content identity {key} must be a nonnegative integer"
            )
    return dict(receipt)


def _decimal_field(raw: bytes, *, field: str) -> int:
    try:
        value = raw.decode("ascii").strip()
        parsed = int(value) if value else 0
    except (UnicodeDecodeError, ValueError) as exc:
        raise StaticArchiveIdentityError(f"invalid archive {field} field") from exc
    if parsed < 0:
        raise StaticArchiveIdentityError(f"invalid archive {field} field")
    return parsed


def _exact_chunks(stream: BinaryIO, size: int) -> Generator[bytes]:
    if size < 0:
        raise StaticArchiveIdentityError("archive extents overlap")
    remaining = size
    while remaining:
        block = stream.read(min(8 * 1024 * 1024, remaining))
        if not block:
            raise StaticArchiveIdentityError("truncated archive member payload")
        yield block
        remaining -= len(block)


def _hash_exact(
    stream: BinaryIO, size: int, *, whole_update: Callable[[bytes], None] | None = None
) -> str:
    digest = hashlib.sha256()
    for block in _exact_chunks(stream, size):
        digest.update(block)
        if whole_update is not None:
            whole_update(block)
    return digest.hexdigest()


def _read_exact(stream: BinaryIO, size: int) -> bytes:
    if size > RUNTIME_ARTIFACT_METADATA_MAX_BYTES:
        raise StaticArchiveIdentityError(
            "archive name metadata exceeds bounded input limit"
        )
    value = stream.read(size)
    if len(value) != size:
        raise StaticArchiveIdentityError("truncated archive member payload")
    return value


def _long_name(table: bytes, offset: int) -> str:
    if offset < 0 or offset >= len(table):
        raise StaticArchiveIdentityError("archive long-name offset is out of range")
    nul = table.find(b"\0", offset)
    gnu = table.find(b"/\n", offset)
    ends = [end for end in (nul, gnu) if end >= 0]
    end = min(ends) if ends else len(table)
    try:
        name = table[offset:end].decode("utf-8", "strict")
    except UnicodeDecodeError as exc:
        raise StaticArchiveIdentityError("archive member name is not UTF-8") from exc
    if not name:
        raise StaticArchiveIdentityError("archive member name is empty")
    return name


def _canonical_member_name(name: str) -> str:
    prefix, separator, basename = name.rpartition("/")
    preserved_prefix = f"{prefix}{separator}" if separator else ""
    msvc = _MSVC_RUST_CGU_RE.fullmatch(basename)
    if msvc is not None:
        file_id = f"-{msvc['file_id']}" if msvc["file_id"] else ""
        return (
            f"{preserved_prefix}{msvc['crate']}{file_id}.{msvc['cgu']}."
            f"<rustc-crate-id>{msvc['suffix']}"
        )
    unix = _UNIX_RUST_CGU_RE.fullmatch(basename)
    if unix is not None:
        library = unix["library"] or ""
        file_id = "-<rustc-file-id>" if unix["file_id"] else ""
        return (
            f"{preserved_prefix}{library}{unix['crate']}{file_id}."
            f"{unix['crate']}."
            f"<rustc-crate-id>{unix['suffix']}"
        )
    return name


@dataclass(slots=True)
class _ArchiveCapture:
    """Digests in physical member order; GNU name resolution may follow payloads."""

    members: list[str]
    whole: Callable[[bytes], None] | None

    def framing(self, block: bytes) -> None:
        if self.whole is not None:
            self.whole(block)


def _static_archive_stream_members(
    stream: BinaryIO, *, archive_size: int, capture: _ArchiveCapture | None = None
) -> tuple[StaticArchiveMember, ...]:
    """Parse framing, consuming member bytes only for an identity capture."""
    entries: list[tuple[str, int, bool, int]] = []
    long_names: bytes | None = None
    magic = stream.read(len(_ARCHIVE_MAGIC))
    if magic == _THIN_ARCHIVE_MAGIC:
        raise StaticArchiveIdentityError("thin archives are not self-contained")
    if magic != _ARCHIVE_MAGIC:
        raise StaticArchiveIdentityError("static archive magic is invalid")
    if capture is not None:
        capture.framing(magic)
    while True:
        header = stream.read(_HEADER_SIZE)
        if not header:
            if stream.tell() != archive_size:
                raise StaticArchiveIdentityError("truncated archive member payload")
            break
        if len(header) != _HEADER_SIZE or header[58:60] != b"`\n":
            raise StaticArchiveIdentityError("static archive header is invalid")
        if capture is not None:
            capture.framing(header)
        try:
            raw_name = header[:16].decode("ascii", "strict").strip()
        except UnicodeDecodeError as exc:
            raise StaticArchiveIdentityError(
                "archive member header name is not ASCII"
            ) from exc
        stored_size = _decimal_field(header[48:58], field="size")
        content_size = stored_size
        content_offset = stream.tell()
        payload_end = content_offset + stored_size
        member_name: str | None = None
        bsd_extended = False
        if raw_name == "//":
            long_names = _read_exact(stream, stored_size)
            if capture is not None:
                capture.framing(long_names)
        elif raw_name.startswith("#1/"):
            name_size = _decimal_field(raw_name[3:].encode("ascii"), field="name")
            if name_size > stored_size:
                raise StaticArchiveIdentityError(
                    "BSD archive member name exceeds member size"
                )
            name_bytes = _read_exact(stream, name_size)
            if capture is not None:
                capture.framing(name_bytes)
            try:
                name = name_bytes.rstrip(b"\0").decode("utf-8", "strict")
            except UnicodeDecodeError as exc:
                raise StaticArchiveIdentityError(
                    "archive member name is not UTF-8"
                ) from exc
            content_size -= name_size
            content_offset = stream.tell()
            if name not in _DERIVED_MEMBER_NAMES:
                member_name = name
                bsd_extended = True
        else:
            short_name = raw_name.removesuffix("/")
            if (
                raw_name not in _DERIVED_MEMBER_NAMES
                and short_name not in _DERIVED_MEMBER_NAMES
            ):
                member_name = raw_name
        # Seeking alone is not evidence of an existing payload: all member
        # extents, including derived indexes, must fit the stable handle size.
        # Metadata bounds above deliberately remain checked before this seek.
        if payload_end > archive_size:
            raise StaticArchiveIdentityError("truncated archive member payload")
        if member_name is not None:
            entries.append((member_name, content_size, bsd_extended, content_offset))
        if capture is None:
            stream.seek(payload_end)
        elif member_name is not None:
            capture.members.append(
                _hash_exact(stream, content_size, whole_update=capture.whole)
            )
        elif capture.whole is not None:
            for part in _exact_chunks(stream, payload_end - stream.tell()):
                capture.whole(part)
        else:
            stream.seek(payload_end)
        if stored_size & 1:
            if stream.read(1) != b"\n":
                raise StaticArchiveIdentityError("archive padding byte is invalid")
            if capture is not None:
                capture.framing(b"\n")
    if long_names is None and any(
        name.startswith("/") and not resolved for name, _, resolved, _ in entries
    ):
        raise StaticArchiveIdentityError("archive long-name table is missing")
    members: list[StaticArchiveMember] = []
    for raw_name, content_size, resolved, content_offset in entries:
        if resolved:
            name = raw_name
        elif raw_name.startswith("/"):
            try:
                offset = int(raw_name[1:])
            except ValueError as exc:
                raise StaticArchiveIdentityError(
                    f"unsupported archive member name {raw_name!r}"
                ) from exc
            assert long_names is not None
            name = _long_name(long_names, offset)
        else:
            name = raw_name.removesuffix("/")
        if not name:
            raise StaticArchiveIdentityError("archive member name is empty")
        members.append(
            StaticArchiveMember(
                name,
                content_offset,
                content_size,
                "bsd-extended" if resolved else "short-or-gnu",
            )
        )
    return tuple(members)


def _static_archive_stream_identity(
    stream: BinaryIO,
    *,
    archive_size: int,
    visit_member: StaticArchiveMemberVisitor | None = None,
    whole_update: Callable[[bytes], None] | None = None,
) -> dict[str, object]:
    capture = _ArchiveCapture([], whole_update) if visit_member is None else None
    members = _static_archive_stream_members(
        stream, archive_size=archive_size, capture=capture
    )
    digest = hashlib.sha256()
    digest.update((_IDENTITY_SCHEMA + "\n").encode("ascii"))
    for ordinal, member in enumerate(members):
        if capture is not None:
            content_digest = capture.members[ordinal]
        else:
            assert visit_member is not None and whole_update is None
            stream.seek(member.content_offset)
            content_digest = _hash_exact(stream, member.size)
            visit_member(member, stream)
        canonical_name = _canonical_member_name(member.name).encode("utf-8")
        digest.update(ordinal.to_bytes(8, "big"))
        digest.update(len(canonical_name).to_bytes(4, "big"))
        digest.update(canonical_name)
        digest.update(member.size.to_bytes(8, "big"))
        digest.update(bytes.fromhex(content_digest))
    return {
        "schema": _IDENTITY_SCHEMA,
        "semantic_sha256": digest.hexdigest(),
        "member_count": len(members),
        "content_size_bytes": sum(member.size for member in members),
    }


def static_archive_identity(
    path: Path, *, visit_member: StaticArchiveMemberVisitor | None = None
) -> dict[str, object]:
    """Hash ordered archive members through one stable direct-file handle."""
    try:
        with open_stable_regular_file(path, label="static archive") as opened:
            return _static_archive_stream_identity(
                opened.stream,
                archive_size=opened.stat.st_size,
                visit_member=visit_member,
            )
    except (OSError, ValueError) as exc:
        if isinstance(exc, StaticArchiveIdentityError):
            raise
        raise StaticArchiveIdentityError(
            f"cannot identify static archive {path}: {exc}"
        ) from exc


@contextmanager
def open_static_archive_members(
    path: Path,
    *,
    opened: StableRegularFileHandle | None = None,
) -> Generator[tuple[tuple[StaticArchiveMember, ...], BinaryIO]]:
    """Expose the canonical member envelope and its one verified source handle.

    Callers may project member bytes, symbols, or identities while the context
    remains open. Header/name/extent parsing and source mutation checks stay in
    this authority; no consumer reopens an archive between framing and reads.
    """
    try:
        if opened is not None and opened.path != path.expanduser().absolute():
            raise StaticArchiveIdentityError("archive handle belongs to another path")
        with (
            open_stable_regular_file(path, label="static archive")
            if opened is None
            else nullcontext(opened)
        ) as opened:
            opened.stream.seek(0)
            members = _static_archive_stream_members(
                opened.stream, archive_size=opened.stat.st_size
            )
            yield members, opened.stream
    except (OSError, ValueError) as exc:
        if isinstance(exc, StaticArchiveIdentityError):
            raise
        raise StaticArchiveIdentityError(
            f"cannot inspect static archive {path}: {exc}"
        ) from exc


def visit_static_archive_members(
    path: Path,
    *,
    visit_member: StaticArchiveMemberVisitor,
    opened: StableRegularFileHandle | None = None,
) -> int:
    """Visit resolved members through their canonical stable source handle."""
    with open_static_archive_members(path, opened=opened) as (members, stream):
        for member in members:
            visit_member(member, stream)
        return len(members)


def static_archive_member_identities(
    path: Path,
    *,
    opened: StableRegularFileHandle | None = None,
) -> tuple[StaticArchiveMemberIdentity, ...]:
    identities: list[StaticArchiveMemberIdentity] = []

    def identify(member: StaticArchiveMember, stream: BinaryIO) -> None:
        stream.seek(member.content_offset)
        identities.append(
            StaticArchiveMemberIdentity(
                len(identities), member, _hash_exact(stream, member.size)
            )
        )

    visit_static_archive_members(path, visit_member=identify, opened=opened)
    return tuple(identities)


def artifact_bytes_identity(identity: StableRegularFileIdentity) -> dict[str, object]:
    """Project the ordinary artifact receipt from already captured bytes."""
    return {
        "schema": _BYTE_IDENTITY_SCHEMA,
        "sha256": identity.sha256,
        "size_bytes": identity.size,
    }


def capture_archive_artifact_identity(
    opened: StableRegularFileHandle, *, stage: BinaryIO | None = None
) -> tuple[StableRegularFileIdentity, dict[str, object]]:
    """Derive both identities and optionally stream the bytes into a private stage.

    The caller owns the stage, its completion and its independent admission.
    Nothing is published by this function.
    """
    stream = opened.stream
    stream.seek(0)
    prefix = stream.read(len(_ARCHIVE_MAGIC))
    is_archive = opened.path.suffix.lower() in {".a", ".lib"} and prefix in {
        _ARCHIVE_MAGIC,
        _THIN_ARCHIVE_MAGIC,
    }
    if not is_archive and stage is None:
        identity = stable_regular_file_handle_identity(opened, label="runtime artifact")
        return identity, artifact_bytes_identity(identity)

    whole = hashlib.sha256()

    def stage_chunk(block: bytes) -> None:
        assert stage is not None
        if stage.write(block) != len(block):
            raise OSError(
                f"short write while staging native runtime archive: {opened.path}"
            )
        whole.update(block)

    consume = whole.update if stage is None else stage_chunk
    stream.seek(0)
    if is_archive:
        content = _static_archive_stream_identity(
            stream, archive_size=opened.stat.st_size, whole_update=consume
        )
    else:
        for block in _exact_chunks(stream, opened.stat.st_size):
            consume(block)
        content = None
    identity = opened.consumed_identity(whole.hexdigest(), label="runtime artifact")
    return identity, content if content is not None else artifact_bytes_identity(
        identity
    )


def artifact_content_identity(
    path: Path,
    *,
    logical_path: Path | None = None,
    observed: StableRegularFileIdentity | StableRegularFileObservation | None = None,
) -> dict[str, object]:
    """Identify current bytes using the file or an operation-owned observation."""
    try:
        if isinstance(observed, StableRegularFileObservation):
            if str(observed.identity.path) != str(path):
                raise ValueError(
                    f"artifact observation has a different selection: {path}"
                )
            if (logical_path or path).suffix.lower() not in {".a", ".lib"}:
                observed.verify(label="runtime artifact")
                return artifact_bytes_identity(observed.identity)
            observed = observed.identity
        with open_stable_regular_file(
            path, label="runtime artifact", observed=observed
        ) as opened:
            stream = opened.stream
            prefix = stream.read(len(_ARCHIVE_MAGIC))
            if (logical_path or path).suffix.lower() in {".a", ".lib"} and prefix in {
                _ARCHIVE_MAGIC,
                _THIN_ARCHIVE_MAGIC,
            }:
                stream.seek(0)
                return _static_archive_stream_identity(
                    stream, archive_size=opened.stat.st_size
                )
            identity = stable_regular_file_handle_identity(
                opened, label="runtime artifact"
            )
            return artifact_bytes_identity(identity)
    except (OSError, ValueError) as exc:
        if isinstance(exc, StaticArchiveIdentityError):
            raise
        raise StaticArchiveIdentityError(
            f"cannot identify artifact {path}: {exc}"
        ) from exc
