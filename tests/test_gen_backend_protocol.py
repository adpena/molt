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
    for path, expected in gen.render_all(gen.load_schema()).items():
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
