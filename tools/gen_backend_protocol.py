#!/usr/bin/env python3
"""Generate both sides of the CLI-to-backend protocol from one TOML authority.

``runtime/backend_protocol.toml`` declares the protocol version and every
message type. This renders the Rust serde types, the Python msgspec types and
the version file both sides read (``backend_protocol.py`` and the backend's
``config``), so neither side hand-mirrors the other.
"""

from __future__ import annotations

import re
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from tools.generator_io import (  # noqa: E402
    generator_main,
    ruff_format_source,
    rustfmt_source,
)

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "runtime" / "backend_protocol.toml"
OUT_RUST = (
    ROOT
    / "runtime"
    / "molt-backend"
    / "src"
    / "backend_process"
    / "protocol"
    / "schema_generated.rs"
)
OUT_PYTHON = ROOT / "src" / "molt" / "backend_protocol_generated.py"
OUT_VERSION = ROOT / "src" / "molt" / "backend_daemon_protocol_version.txt"

_TYPE_NAME = re.compile(r"^[A-Z][A-Za-z0-9]*$")
_FIELD_NAME = re.compile(r"^[a-z][a-z0-9_]*$")
_VARIANT = re.compile(r"^[a-z][a-z0-9_]*$")
_SCALARS = {
    "bool": ("bool", "bool"),
    "u8": ("u8", "int"),
    "u32": ("u32", "int"),
    "u64": ("u64", "int"),
    "str": ("String", "str"),
}


class SchemaError(ValueError):
    """The protocol authority is internally inconsistent."""


@dataclass(frozen=True, slots=True)
class Field:
    name: str
    type: str
    doc: str


@dataclass(frozen=True, slots=True)
class Struct:
    name: str
    doc: str
    fields: tuple[Field, ...]


@dataclass(frozen=True, slots=True)
class Enum:
    name: str
    doc: str
    variants: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class Schema:
    version: int
    enums: tuple[Enum, ...]
    structs: tuple[Struct, ...]


def _string(value: object, context: str) -> str:
    if not isinstance(value, str) or not value:
        raise SchemaError(f"{context} must be a non-empty string")
    return value


def _base(type_: str) -> str:
    """The named type inside one level of `[T]` or `T?`."""
    if type_.endswith("?"):
        return _base(type_[:-1])
    if type_.startswith("[") and type_.endswith("]"):
        return _base(type_[1:-1])
    return type_


def load_schema(path: Path = SOURCE) -> Schema:
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    version = data.get("version")
    if type(version) is not int or not 0 < version < 1 << 32:
        raise SchemaError("version must be a positive u32")
    enums: list[Enum] = []
    for row in data.get("enum", []):
        name = _string(row.get("name"), "enum.name")
        variants = row.get("variants")
        if (
            not isinstance(variants, list)
            or not variants
            or len(set(variants)) != len(variants)
            or not all(isinstance(v, str) and _VARIANT.fullmatch(v) for v in variants)
        ):
            raise SchemaError(f"enum {name}: variants must be unique snake_case names")
        enums.append(
            Enum(name, _string(row.get("doc"), f"{name}.doc"), tuple(variants))
        )
    structs: list[Struct] = []
    for row in data.get("struct", []):
        name = _string(row.get("name"), "struct.name")
        fields = []
        for raw in row.get("fields", []):
            field_name = _string(raw.get("name"), f"{name}.field.name")
            if not _FIELD_NAME.fullmatch(field_name):
                raise SchemaError(f"{name}.{field_name}: invalid field name")
            fields.append(
                Field(
                    field_name,
                    _string(raw.get("type"), f"{name}.{field_name}.type"),
                    raw.get("doc", ""),
                )
            )
        if len({field.name for field in fields}) != len(fields):
            raise SchemaError(f"struct {name}: duplicate field")
        structs.append(
            Struct(name, _string(row.get("doc"), f"{name}.doc"), tuple(fields))
        )
    names = [item.name for item in (*enums, *structs)]
    if len(set(names)) != len(names) or not all(_TYPE_NAME.fullmatch(n) for n in names):
        raise SchemaError("type names must be unique CamelCase names")
    known = set(names) | set(_SCALARS)
    for struct in structs:
        for field in struct.fields:
            if _base(field.type) not in known:
                raise SchemaError(
                    f"{struct.name}.{field.name}: unknown type {field.type}"
                )
    return Schema(version, tuple(enums), tuple(structs))


def _rust_type(type_: str) -> str:
    if type_.endswith("?"):
        return f"Option<{_rust_type(type_[:-1])}>"
    if type_.startswith("[") and type_.endswith("]"):
        return f"Vec<{_rust_type(type_[1:-1])}>"
    return _SCALARS[type_][0] if type_ in _SCALARS else type_


def _python_type(type_: str) -> str:
    if type_.endswith("?"):
        return f"{_python_type(type_[:-1])} | None"
    if type_.startswith("[") and type_.endswith("]"):
        return f"tuple[{_python_type(type_[1:-1])}, ...]"
    return _SCALARS[type_][1] if type_ in _SCALARS else type_


def _camel(snake: str) -> str:
    """Spell a schema's snake_case text in CamelCase (schema input, not an identity)."""
    return "".join(part.capitalize() for part in snake.split("_"))


def _doc_lines(doc: str, prefix: str) -> list[str]:
    return [f"{prefix} {line}".rstrip() for line in doc.splitlines()] if doc else []


def render_rust(schema: Schema) -> str:
    lines = [
        f"// @generated by tools/gen_backend_protocol.py from {SOURCE.relative_to(ROOT).as_posix()}. DO NOT EDIT.",
        "//! The CLI-to-backend protocol message types (one schema authority).",
        "",
        "use serde::{Deserialize, Serialize};",
        "",
    ]
    for enum in schema.enums:
        lines += _doc_lines(enum.doc, "///")
        lines += [
            "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]",
            '#[serde(rename_all = "snake_case")]',
            f"pub(crate) enum {enum.name} {{",
            *(f"    {_camel(variant)}," for variant in enum.variants),
            "}",
            "",
        ]
    for struct in schema.structs:
        lines += _doc_lines(struct.doc, "///")
        lines += [
            "#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]",
            "#[serde(deny_unknown_fields)]",
            f"pub(crate) struct {struct.name} {{",
        ]
        for field in struct.fields:
            lines += _doc_lines(field.doc, "    ///")
            lines.append(f"    pub(crate) {field.name}: {_rust_type(field.type)},")
        lines += ["}", ""]
    return "\n".join(lines)


def render_python(schema: Schema) -> str:
    lines = [
        f"# @generated by tools/gen_backend_protocol.py from {SOURCE.relative_to(ROOT).as_posix()}. DO NOT EDIT.",
        '"""The CLI-to-backend protocol message types (one schema authority)."""',
        "",
        "from __future__ import annotations",
        "",
        "from typing import Literal",
        "",
        "import msgspec",
        "",
    ]
    for enum in schema.enums:
        variants = ", ".join(f'"{variant}"' for variant in enum.variants)
        lines += [
            *_doc_lines(enum.doc, "#"),
            f"type {enum.name} = Literal[{variants}]",
            "",
        ]
    for struct in schema.structs:
        lines += [
            "",
            f"class {struct.name}(msgspec.Struct, frozen=True, kw_only=True, forbid_unknown_fields=True):",
            f'    """{struct.doc}"""',
            "",
        ]
        for field in struct.fields:
            lines += _doc_lines(field.doc, "    #")
            lines.append(f"    {field.name}: {_python_type(field.type)}")
        lines.append("")
    return "\n".join(lines)


def render_all(schema: Schema) -> dict[Path, str]:
    return {
        OUT_RUST: rustfmt_source(render_rust(schema), label="backend protocol Rust"),
        OUT_PYTHON: ruff_format_source(render_python(schema), path=OUT_PYTHON),
        OUT_VERSION: f"{schema.version}\n",
    }


def generated_outputs() -> dict[Path, str]:
    """Each output path mapped to its exact generated text."""
    return render_all(load_schema())


def main(argv: list[str] | None = None) -> int:
    return generator_main(generated_outputs, argv, description=__doc__)


if __name__ == "__main__":
    raise SystemExit(main())
