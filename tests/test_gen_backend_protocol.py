"""Drift and authority checks for the CLI-to-backend protocol schema."""

from __future__ import annotations

import importlib
from pathlib import Path
from types import ModuleType

import pytest

ROOT = Path(__file__).resolve().parents[1]


def _gen() -> ModuleType:
    return importlib.import_module("tools.gen_backend_protocol")


def test_generated_backend_protocol_is_byte_exact() -> None:
    gen = _gen()
    for path, expected in gen.generated_outputs().items():
        assert path.read_bytes() == expected.encode("utf-8"), (
            f"{path.relative_to(ROOT)} is stale; run "
            "`python tools/gen_backend_protocol.py --write`"
        )


def test_version_file_is_the_schema_version() -> None:
    from molt.backend_protocol import BACKEND_DAEMON_PROTOCOL_VERSION

    assert BACKEND_DAEMON_PROTOCOL_VERSION == _gen().load_schema().version


def test_schema_refuses_an_unknown_field_type(tmp_path: Path) -> None:
    gen = _gen()
    source = (ROOT / "runtime" / "backend_protocol.toml").read_text(encoding="utf-8")
    broken = tmp_path / "protocol.toml"
    broken.write_text(
        source.replace('type = "[SyntaxFactsSource]"', 'type = "[SyntaxFactSource]"'),
        encoding="utf-8",
    )
    with pytest.raises(gen.SchemaError, match="unknown type"):
        gen.load_schema(broken)


def test_record_schema_round_trips_as_arrays_and_binds_its_digest() -> None:
    import hashlib

    import msgspec

    from molt import build_record_schema_generated as schema

    source = ROOT / "runtime" / "build_record_schema.toml"
    registry = ROOT / "runtime" / "pass_registry.toml"
    assert (
        schema.SCHEMA_DIGEST
        == hashlib.sha256(source.read_bytes() + registry.read_bytes()).digest()
    )
    token = schema.StatToken(
        inode_hi=1, inode_lo=2, mode=0o100644, size=3, mtime_ns=-4, ctime_ns=5
    )
    row = schema.FileRow(
        path=7, token=token, validation=schema.FileValidation.CHECKSUM, sha256=None
    )
    encoded = msgspec.msgpack.encode(row)
    # An array of fields, the enum as its index: what the Rust side decodes.
    assert msgspec.msgpack.decode(encoded) == [7, [1, 2, 0o100644, 3, -4, 5], 1, None]
    assert msgspec.msgpack.decode(encoded, type=schema.FileRow) == row
    with pytest.raises(msgspec.ValidationError):
        msgspec.msgpack.decode(
            msgspec.msgpack.encode([7, [1, 2, 3, 4, 5, 6], 2, None]),
            type=schema.FileRow,
        )


def test_record_schema_refuses_a_version_and_json_only_rules(tmp_path: Path) -> None:
    gen = _gen()
    source = (ROOT / "runtime" / "build_record_schema.toml").read_text(encoding="utf-8")
    versioned = tmp_path / "versioned.toml"
    versioned.write_text("version = 1\n" + source, encoding="utf-8")
    with pytest.raises(gen.SchemaError, match="versioned by its digest"):
        gen.load_schema(versioned, encoding="msgpack-array")
    with pytest.raises(gen.SchemaError):
        gen.load_schema(ROOT / "runtime" / "build_record_schema.toml")
