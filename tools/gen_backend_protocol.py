#!/usr/bin/env python3
"""Generate both sides of each cross-language schema from its one TOML authority.

``runtime/backend_protocol.toml`` declares the CLI-to-backend protocol version
and every message type, sent as JSON lines. This renders the Rust serde types,
the Python msgspec types and the version file both sides read
(``backend_protocol.py`` and the backend's ``config``), so neither side
hand-mirrors the other.

``runtime/pass_registry.toml`` declares TIR pass identity (``PassId``).
``runtime/build_record_schema.toml`` declares the build record, MessagePack
with every struct an array (HF-250). Its enums are integer-tagged, and it
imports ``PassId`` from the pass registry. Its Python module carries
``SCHEMA_DIGEST``, the SHA-256 of both TOML files, which the record and its key
bind.
"""

from __future__ import annotations

import hashlib
import re
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import Literal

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
RECORD_SOURCE = ROOT / "runtime" / "build_record_schema.toml"
OUT_RECORD_PYTHON = ROOT / "src" / "molt" / "build_record_schema_generated.py"
OUT_PUBLICATION_NAMES = (
    ROOT / "src" / "molt" / "artifact_publication_names_generated.py"
)
OUT_RECORD_RUST = ROOT / "runtime" / "molt-build-record" / "src" / "schema_generated.rs"
PASS_SOURCE = ROOT / "runtime" / "pass_registry.toml"
OUT_PASS_RUST = (
    ROOT / "runtime" / "molt-passes" / "src" / "tir" / "pass_id_generated.rs"
)

type Encoding = Literal["json", "msgpack-array"]

_TYPE_NAME = re.compile(r"^[A-Z][A-Za-z0-9]*$")
_FIELD_NAME = re.compile(r"^[a-z][a-z0-9_]*$")
_VARIANT = re.compile(r"^[a-z][a-z0-9_]*$")
_SCALARS = {
    "bool": ("bool", "bool"),
    "u8": ("u8", "int"),
    "u32": ("u32", "int"),
    "u64": ("u64", "int"),
    "i64": ("i64", "int"),
    "str": ("String", "str"),
}
# MessagePack schemas also carry signed integers and byte strings. Python
# bounds each integer to its Rust width, so either side refuses what the
# other could not decode.
_MSGPACK_SCALARS = {
    "bool": "bool",
    "u8": "U8",
    "u32": "U32",
    "u64": "U64",
    "i32": "I32",
    "i64": "I64",
    "str": "str",
    "bytes": "bytes",
    "bytes32": "Bytes32",
}
_MSGPACK_ALIASES = (
    "U8 = Annotated[int, msgspec.Meta(ge=0, le=0xFF)]",
    "U32 = Annotated[int, msgspec.Meta(ge=0, le=0xFFFF_FFFF)]",
    # MessagePack integers end at 2**64 - 1, which msgspec bounds cannot state.
    "U64 = Annotated[int, msgspec.Meta(ge=0)]",
    "I32 = Annotated[int, msgspec.Meta(ge=-(1 << 31), le=(1 << 31) - 1)]",
    "I64 = Annotated[int, msgspec.Meta(ge=-(1 << 63), le=(1 << 63) - 1)]",
    "Bytes32 = Annotated[bytes, msgspec.Meta(min_length=32, max_length=32)]",
)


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


# Every union names its variant in this field, on both sides.
UNION_TAG = "kind"


@dataclass(frozen=True, slots=True)
class Union:
    """A closed choice between structs, tagged on the wire by ``kind``."""

    name: str
    doc: str
    # (snake_case wire spelling, struct name) per variant.
    variants: tuple[tuple[str, str], ...]


type ConstantType = Literal["u32", "i64", "str"]


@dataclass(frozen=True, slots=True)
class Constant:
    name: str
    doc: str
    type: ConstantType
    value: int | str


@dataclass(frozen=True, slots=True)
class Schema:
    version: int | None
    enums: tuple[Enum, ...]
    structs: tuple[Struct, ...]
    encoding: Encoding = "json"
    constants: tuple[Constant, ...] = ()
    unions: tuple[Union, ...] = ()
    # SHA-256 of the TOML bytes: the MessagePack record binds it.
    digest: str = ""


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


def load_schema(
    path: Path = SOURCE,
    *,
    encoding: Encoding = "json",
    imported: tuple[tuple[Enum, bytes], ...] = (),
) -> Schema:
    """Load one schema. Each imported enum comes with its authority's bytes,
    which the digest binds beside the schema's own."""
    source_bytes = path.read_bytes()
    data = tomllib.loads(source_bytes.decode("utf-8"))
    version = data.get("version")
    if encoding == "json":
        if type(version) is not int or not 0 < version < 1 << 32:
            raise SchemaError("version must be a positive u32")
    elif version is not None:
        raise SchemaError("a MessagePack schema is versioned by its digest")
    scalars = set(_SCALARS) if encoding == "json" else set(_MSGPACK_SCALARS)
    enums: list[Enum] = []
    for row in data.get("enum", []):
        name = _string(row.get("name"), "enum.name")
        variants = row.get("variants")
        if "include_variants" in row:
            source = _string(row["include_variants"], f"{name}.include_variants")
            base = next((item for item in enums if item.name == source), None)
            if base is None or not isinstance(variants, list):
                raise SchemaError(f"enum {name}: cannot include {source}")
            variants = [*variants, *base.variants]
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
    enums.extend(enum for enum, _ in imported)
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
    constants: list[Constant] = []
    for row in data.get("constant", []):
        name = _string(row.get("name"), "constant.name")
        value = row.get("value")
        kind = row.get("type")
        valid = {
            "u32": type(value) is int and 0 <= value < 1 << 32,
            "i64": type(value) is int and -(1 << 63) <= value < 1 << 63,
            "str": isinstance(value, str) and value.isascii() and '"' not in value,
        }
        if (
            encoding == "json"
            or not re.fullmatch(r"[A-Z][A-Z0-9_]*", name)
            or not valid.get(kind, False)
        ):
            raise SchemaError(
                f"constant {name}: a MessagePack schema's u32, i64 or ASCII str constant"
            )
        constants.append(
            Constant(name, _string(row.get("doc"), f"{name}.doc"), kind, value)
        )
    unions: list[Union] = []
    struct_names = {struct.name: struct for struct in structs}
    claimed: set[str] = set()
    for row in data.get("union", []):
        name = _string(row.get("name"), "union.name")
        if encoding != "json":
            raise SchemaError(f"union {name}: unions are JSON-only")
        variants = []
        for raw in row.get("variants", []):
            spelling = _string(raw.get("name"), f"{name}.variant.name")
            struct_name = _string(raw.get("struct"), f"{name}.{spelling}.struct")
            struct = struct_names.get(struct_name)
            if not _VARIANT.fullmatch(spelling) or struct is None:
                raise SchemaError(f"union {name}: {spelling} names no struct")
            if struct_name in claimed or any(
                field.name == UNION_TAG for field in struct.fields
            ):
                raise SchemaError(
                    f"union {name}: {struct_name} is in another union or has a {UNION_TAG} field"
                )
            claimed.add(struct_name)
            variants.append((spelling, struct_name))
        if len(variants) < 2 or len({v for v, _ in variants}) != len(variants):
            raise SchemaError(f"union {name}: needs two or more unique variants")
        unions.append(
            Union(name, _string(row.get("doc"), f"{name}.doc"), tuple(variants))
        )
    names = [item.name for item in (*enums, *structs, *unions)]
    if len(set(names)) != len(names) or not all(_TYPE_NAME.fullmatch(n) for n in names):
        raise SchemaError("type names must be unique CamelCase names")
    known = set(names) | scalars
    for struct in structs:
        for field in struct.fields:
            if _base(field.type) not in known:
                raise SchemaError(
                    f"{struct.name}.{field.name}: unknown type {field.type}"
                )
    return Schema(
        version,
        tuple(enums),
        tuple(structs),
        encoding,
        tuple(constants),
        tuple(unions),
        hashlib.sha256(
            b"".join([source_bytes, *(authority for _, authority in imported)])
        ).hexdigest(),
    )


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
    for union in schema.unions:
        lines += _doc_lines(union.doc, "///")
        lines += [
            "#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]",
            f'#[serde(tag = "{UNION_TAG}", rename_all = "snake_case")]',
            f"pub(crate) enum {union.name} {{",
            *(
                f"    {_camel(spelling)}({struct}),"
                for spelling, struct in union.variants
            ),
            "}",
            "",
        ]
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
    tags = {
        struct: spelling
        for union in schema.unions
        for spelling, struct in union.variants
    }
    for struct in schema.structs:
        tag = (
            f', tag="{tags[struct.name]}", tag_field="{UNION_TAG}"'
            if struct.name in tags
            else ""
        )
        lines += [
            "",
            f"class {struct.name}(msgspec.Struct, frozen=True, kw_only=True, forbid_unknown_fields=True{tag}):",
            f'    """{struct.doc}"""',
            "",
        ]
        for field in struct.fields:
            lines += _doc_lines(field.doc, "    #")
            lines.append(f"    {field.name}: {_python_type(field.type)}")
        lines.append("")
    for union in schema.unions:
        members = " | ".join(struct for _, struct in union.variants)
        lines += [*_doc_lines(union.doc, "#"), f"type {union.name} = {members}", ""]
    return "\n".join(lines)


def _msgpack_python_type(type_: str) -> str:
    if type_.endswith("?"):
        return f"{_msgpack_python_type(type_[:-1])} | None"
    if type_.startswith("[") and type_.endswith("]"):
        return f"tuple[{_msgpack_python_type(type_[1:-1])}, ...]"
    return _MSGPACK_SCALARS.get(type_, type_)


def _python_constant(constant: Constant) -> str:
    if constant.type == "str":
        return f'"{constant.value}"'
    if constant.type == "u32":
        return f"0x{constant.value:X}"
    return f"{constant.value:_}"


def _rust_constant(constant: Constant) -> str:
    if constant.type == "str":
        return f'pub const {constant.name}: &str = "{constant.value}";'
    if constant.type == "u32":
        return f"pub const {constant.name}: u32 = 0x{constant.value:X};"
    return f"pub const {constant.name}: i64 = {constant.value:_};"


def render_record_python(schema: Schema) -> str:
    """Python types of a MessagePack schema: array-like structs, int enums."""
    lines = [
        f"# @generated by tools/gen_backend_protocol.py from {RECORD_SOURCE.relative_to(ROOT).as_posix()}. DO NOT EDIT.",
        '"""The build-record schema types (one authority, HF-250)."""',
        "",
        "from __future__ import annotations",
        "",
        "import enum",
        "from typing import Annotated, Final",
        "",
        "import msgspec",
        "",
        "# The SHA-256 of the schema and pass-registry TOML; a record and its key bind it.",
        f'SCHEMA_DIGEST: Final = bytes.fromhex("{schema.digest}")',
        *(
            line
            for constant in schema.constants
            if not constant.name.startswith("PUBLICATION_")
            for line in (
                *_doc_lines(constant.doc, "#"),
                f"{constant.name}: Final = {_python_constant(constant)}",
            )
        ),
        "",
        *_MSGPACK_ALIASES,
        "",
    ]
    for enum in schema.enums:
        lines += [
            "",
            f"class {enum.name}(enum.IntEnum):",
            f'    """{enum.doc}"""',
            "",
            *(
                f"    {variant.upper()} = {index}"
                for index, variant in enumerate(enum.variants)
            ),
            "",
        ]
    for struct in schema.structs:
        lines += [
            "",
            f"class {struct.name}(",
            "    msgspec.Struct,",
            "    frozen=True,",
            "    kw_only=True,",
            "    array_like=True,",
            "    forbid_unknown_fields=True,",
            "):",
            f'    """{struct.doc}"""',
            "",
        ]
        for field in struct.fields:
            lines += _doc_lines(field.doc, "    #")
            lines.append(f"    {field.name}: {_msgpack_python_type(field.type)}")
        lines.append("")
    return "\n".join(lines)


_MSGPACK_RUST = {
    "bool": "bool",
    "u8": "u8",
    "u32": "u32",
    "u64": "u64",
    "i32": "i32",
    "i64": "i64",
    "str": "String",
    "bytes": "serde_bytes::ByteBuf",
    "bytes32": "serde_bytes::ByteArray<32>",
}


def _msgpack_rust_type(type_: str) -> str:
    if type_.endswith("?"):
        return f"Option<{_msgpack_rust_type(type_[:-1])}>"
    if type_.startswith("[") and type_.endswith("]"):
        return f"Vec<{_msgpack_rust_type(type_[1:-1])}>"
    return _MSGPACK_RUST.get(type_, type_)


def _bundle_admission_encoder(schema: Schema) -> list[str]:
    """Project the admission row to stdlib JSON for the outer interpreter."""
    structs = {struct.name: struct for struct in schema.structs}
    admission = structs["BundleAdmission"]
    constants = {constant.name: constant.value for constant in schema.constants}
    width = constants["BUNDLE_ADMISSION_LENGTH_BYTES"]
    limit = constants["MAX_BUNDLE_ADMISSION_BYTES"]

    def project(type_: str, value: str) -> str:
        if type_ == "str":
            return value
        if type_ == "bytes":
            return f"list(os.fsencode({value}))"
        if type_ == "[bytes]":
            return f"[{project('bytes', 'argument')} for argument in {value}]"
        if type_ == "[EnvEntry]":
            fields = structs["EnvEntry"].fields
            entries = ", ".join(project(field.type, field.name) for field in fields)
            return f"[({entries}) for name, value in {value}.items()]"
        raise SchemaError(f"unsupported bundle admission field type: {type_}")

    parameters = ", ".join(
        field.name for field in admission.fields if field.name != "schema_digest"
    )
    return [
        "/// Stdlib-only encoder for the bootstrap's one admission response.",
        'pub const BUNDLE_ADMISSION_ENCODER: &str = r#"',
        "import json, os",
        "",
        f"def encode_bundle_admission({parameters}):",
        "    payload = json.dumps((",
        *(
            "        "
            + (
                f'list(bytes.fromhex("{schema.digest}"))'
                if field.name == "schema_digest" and field.type == "bytes32"
                else project(field.type, field.name)
            )
            + ","
            for field in admission.fields
        ),
        '    ), separators=(",", ":")).encode("ascii")',
        f"    if len(payload) > {limit}:",
        '        raise SystemExit("molt: bundle bootstrap admission exceeds its size bound")',
        f'    return len(payload).to_bytes({width}, "big") + payload',
        '"#;',
        "",
    ]


def render_record_rust(schema: Schema) -> str:
    """Rust types of a MessagePack schema. rmp-serde writes a struct as the
    array of its fields; each enum (de)serializes as its variant index."""
    digest = ", ".join(f"0x{byte:02x}" for byte in bytes.fromhex(schema.digest))
    lines = [
        f"// @generated by tools/gen_backend_protocol.py from {RECORD_SOURCE.relative_to(ROOT).as_posix()}. DO NOT EDIT.",
        "//! The build-record schema types (one authority, HF-250).",
        "",
        "use serde::{Deserialize, Deserializer, Serialize, Serializer};",
        "",
        "/// The SHA-256 of the schema TOML; a record and its key bind it.",
        f"pub const SCHEMA_DIGEST: [u8; 32] = [{digest}];",
    ]
    for constant in schema.constants:
        lines += [*_doc_lines(constant.doc, "///"), _rust_constant(constant)]
    lines += ["", *_bundle_admission_encoder(schema)]
    for enum in schema.enums:
        variants = [
            (_camel(variant), index) for index, variant in enumerate(enum.variants)
        ]
        lines += [
            *_doc_lines(enum.doc, "///"),
            "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]",
            "#[repr(u8)]",
            f"pub enum {enum.name} {{",
            *(f"    {name} = {index}," for name, index in variants),
            "}",
            "",
            f"impl TryFrom<u8> for {enum.name} {{",
            "    type Error = u8;",
            "",
            "    fn try_from(value: u8) -> Result<Self, u8> {",
            "        match value {",
            *(f"            {index} => Ok(Self::{name})," for name, index in variants),
            "            other => Err(other),",
            "        }",
            "    }",
            "}",
            "",
            f"impl Serialize for {enum.name} {{",
            "    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {",
            "        serializer.serialize_u8(*self as u8)",
            "    }",
            "}",
            "",
            f"impl<'de> Deserialize<'de> for {enum.name} {{",
            "    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {",
            "        let value = u8::deserialize(deserializer)?;",
            "        Self::try_from(value).map_err(|other| {",
            "            serde::de::Error::custom(format_args!(",
            f'                "invalid {enum.name} index {{other}}"',
            "            ))",
            "        })",
            "    }",
            "}",
            "",
        ]
    for struct in schema.structs:
        lines += [
            *_doc_lines(struct.doc, "///"),
            "#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]",
            f"pub struct {struct.name} {{",
        ]
        for field in struct.fields:
            lines += _doc_lines(field.doc, "    ///")
            lines.append(f"    pub {field.name}: {_msgpack_rust_type(field.type)},")
        lines += ["}", ""]
    return "\n".join(lines)


def render_all(schema: Schema) -> dict[Path, str]:
    return {
        OUT_RUST: rustfmt_source(render_rust(schema), label="backend protocol Rust"),
        OUT_PYTHON: ruff_format_source(render_python(schema), path=OUT_PYTHON),
        OUT_VERSION: f"{schema.version}\n",
    }


def render_publication_names(schema: Schema) -> str:
    """Publication naming shared with bare-CPython tools, without the codec."""
    lines = [
        f"# @generated by tools/gen_backend_protocol.py from {RECORD_SOURCE.relative_to(ROOT).as_posix()}. DO NOT EDIT.",
        '"""Publication names shared with native build-record admission."""',
        "",
        "from typing import Final",
        "",
    ]
    for constant in schema.constants:
        if constant.name.startswith("PUBLICATION_"):
            lines.extend(
                [
                    *_doc_lines(constant.doc, "#"),
                    f"{constant.name}: Final = {_python_constant(constant)}",
                ]
            )
    return "\n".join(lines) + "\n"


def render_record(schema: Schema) -> dict[Path, str]:
    return {
        OUT_PUBLICATION_NAMES: ruff_format_source(
            render_publication_names(schema), path=OUT_PUBLICATION_NAMES
        ),
        OUT_RECORD_PYTHON: ruff_format_source(
            render_record_python(schema), path=OUT_RECORD_PYTHON
        ),
        OUT_RECORD_RUST: rustfmt_source(
            render_record_rust(schema), label="build record schema Rust"
        ),
    }


def load_pass_names(path: Path = PASS_SOURCE) -> list[str]:
    """The registry's pass spellings in index order."""
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    if set(data) != {"pass"}:
        raise ValueError(f"{path}: only [[pass]] rows are allowed")
    names: list[str] = []
    for index, row in enumerate(data["pass"]):
        if set(row) != {"name"}:
            raise ValueError(f"{path}: pass {index} must hold only `name`")
        name = _string(row["name"], f"pass {index}")
        if not _VARIANT.match(name):
            raise ValueError(f"{path}: pass name {name!r} is not snake_case")
        if name in names:
            raise ValueError(f"{path}: pass {name!r} is registered twice")
        names.append(name)
    if len(names) > 64:
        raise ValueError(f"{path}: PassSet is a u64; {len(names)} passes do not fit")
    return names


def pass_enum(path: Path = PASS_SOURCE) -> tuple[Enum, bytes]:
    """`PassId` for a schema that names passes, with the registry bytes."""
    doc = "One TIR pass, by its index in runtime/pass_registry.toml."
    return Enum("PassId", doc, tuple(load_pass_names(path))), path.read_bytes()


def render_pass_rust(names: list[str]) -> str:
    variants = ["".join(part.title() for part in name.split("_")) for name in names]
    source = PASS_SOURCE.relative_to(ROOT).as_posix()
    lines = [
        f"// @generated by tools/gen_backend_protocol.py from {source}. DO NOT EDIT.",
        "",
        "/// One TIR pass. A pipeline slot names its pass by this value.",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]",
        "#[repr(u8)]",
        "pub enum PassId {",
        *(f"    {variant} = {index}," for index, variant in enumerate(variants)),
        "}",
        "",
        "impl PassId {",
        "    /// Every pass in registry order.",
        f"    pub const ALL: [PassId; {len(variants)}] = [",
        *(f"        PassId::{variant}," for variant in variants),
        "    ];",
        "",
        "    /// The pass with this registry spelling.",
        "    pub fn from_name(name: &str) -> Option<Self> {",
        "        Self::ALL.into_iter().find(|pass| pass.as_str() == name)",
        "    }",
        "",
        "    /// The registry spelling, for diagnostics and pass-delta records.",
        "    pub const fn as_str(self) -> &'static str {",
        "        match self {",
        *(
            f'            PassId::{variant} => "{name}",'
            for variant, name in zip(variants, names, strict=True)
        ),
        "        }",
        "    }",
        "}",
        "",
        "impl std::fmt::Display for PassId {",
        "    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {",
        "        f.write_str(self.as_str())",
        "    }",
        "}",
        "",
        "/// A set of passes: bit `i` holds the pass with registry index `i`.",
        "#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]",
        "pub struct PassSet(u64);",
        "",
        "impl PassSet {",
        f"    const MASK: u64 = u64::MAX >> {64 - len(variants)};",
        "",
        "    pub const fn with(self, pass: PassId) -> Self {",
        "        Self(self.0 | 1 << pass as u8)",
        "    }",
        "",
        "    pub const fn contains(self, pass: PassId) -> bool {",
        "        self.0 & 1 << pass as u8 != 0",
        "    }",
        "",
        "    pub const fn union(self, other: Self) -> Self {",
        "        Self(self.0 | other.0)",
        "    }",
        "",
        "    pub const fn bits(self) -> u64 {",
        "        self.0",
        "    }",
        "",
        "    /// The set these bits encode, or `None` if a bit names no pass.",
        "    pub const fn from_bits(bits: u64) -> Option<Self> {",
        "        if bits & !Self::MASK == 0 {",
        "            Some(Self(bits))",
        "        } else {",
        "            None",
        "        }",
        "    }",
        "",
        "    /// The members in registry order.",
        "    pub fn iter(self) -> impl Iterator<Item = PassId> {",
        "        PassId::ALL.into_iter().filter(move |pass| self.contains(*pass))",
        "    }",
        "}",
        "",
    ]
    return "\n".join(lines)


def generated_outputs() -> dict[Path, str]:
    """Each output path mapped to its exact generated text."""
    return {
        **render_all(load_schema()),
        **render_record(
            load_schema(
                RECORD_SOURCE, encoding="msgpack-array", imported=(pass_enum(),)
            )
        ),
        OUT_PASS_RUST: rustfmt_source(
            render_pass_rust(load_pass_names()), label="pass registry Rust"
        ),
    }


def main(argv: list[str] | None = None) -> int:
    return generator_main(generated_outputs, argv, description=__doc__)


if __name__ == "__main__":
    raise SystemExit(main())
