"""Render the typed producer and reader of the compiled callable declaration."""

from __future__ import annotations

from dataclasses import dataclass
import re
from typing import Literal


FieldKind = Literal[
    "u32", "execution_kind", "flags", "string", "optional_string", "names"
]


@dataclass(frozen=True)
class Field:
    name: str
    kind: FieldKind
    bits: tuple[tuple[str, int], ...] = ()
    # Flags of code that only the Rust front end compiles. The Python writer
    # leaves them clear.
    rust_front: frozenset[str] = frozenset()


@dataclass(frozen=True)
class DeclarationSchema:
    absent_string: int
    fields: tuple[Field, ...]
    execution_kinds: tuple[tuple[str, str, int], ...]


_SCALARS = {"u32": "I", "execution_kind": "B", "flags": "B"}
_VARIABLE = {"string", "optional_string", "names"}
_IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*\Z")


def declaration_schema(data: dict) -> DeclarationSchema:
    raw = data.get("compiled_declaration")
    if (
        not isinstance(raw, dict)
        or raw.keys() != {"encoding", "absent_string", "fields", "execution_kinds"}
        or raw["encoding"] != "little-endian-u32-length-v1"
    ):
        raise ValueError("invalid compiled declaration encoding")
    absent = raw["absent_string"]
    if type(absent) is not int or not (0 < absent < 2**32):
        raise ValueError("invalid compiled declaration absent string sentinel")
    rows = raw["fields"]
    kinds = raw["execution_kinds"]
    if (
        not isinstance(rows, list)
        or not rows
        or not isinstance(kinds, list)
        or not kinds
    ):
        raise ValueError("compiled declaration requires fields and execution kinds")
    fields: list[Field] = []
    names: set[str] = set()
    variable = False
    for row in rows:
        if not isinstance(row, dict) or not isinstance(row.get("kind"), str):
            raise ValueError("invalid compiled declaration field")
        kind = row["kind"]
        expected = (
            {"name", "kind", "bits", "rust_front"}
            if kind == "flags"
            else {"name", "kind"}
        )
        if (
            row.keys() != expected
            or not isinstance(row["name"], str)
            or not _IDENT.fullmatch(row["name"])
        ):
            raise ValueError("invalid compiled declaration field name")
        if (
            kind not in _SCALARS
            and kind not in _VARIABLE
            or (variable and kind in _SCALARS)
        ):
            raise ValueError(
                "compiled declaration requires scalar fields before variable fields"
            )
        variable |= kind in _VARIABLE
        flags = row.get("bits", {})
        if (
            not isinstance(flags, dict)
            or (kind == "flags" and not flags)
            or any(
                not _IDENT.fullmatch(flag) or type(bit) is not int or not 0 <= bit < 8
                for flag, bit in flags.items()
            )
            or len(set(flags.values())) != len(flags)
        ):
            raise ValueError("invalid compiled declaration flag bits")
        rust_front = row.get("rust_front", [])
        if (
            not isinstance(rust_front, list)
            or len(set(rust_front)) != len(rust_front)
            or not flags.keys() >= set(rust_front)
        ):
            raise ValueError("invalid compiled declaration front end flags")
        new_names = {row["name"], *flags}
        if len(new_names) != len(flags) + 1 or names & new_names:
            raise ValueError("duplicate compiled declaration field")
        names.update(new_names)
        fields.append(
            Field(row["name"], kind, tuple(flags.items()), frozenset(rust_front))
        )
    execution = []
    for row in kinds:
        if (
            not isinstance(row, dict)
            or row.keys() != {"python", "rust", "value"}
            or not all(
                isinstance(row[key], str) and _IDENT.fullmatch(row[key])
                for key in ("python", "rust")
            )
            or type(row["value"]) is not int
            or not 0 <= row["value"] < 256
        ):
            raise ValueError("invalid compiled declaration execution kind")
        execution.append((row["python"], row["rust"], row["value"]))
    if any(len(set(column)) != len(execution) for column in zip(*execution)):
        raise ValueError("duplicate compiled declaration execution kind")
    return DeclarationSchema(absent, tuple(fields), tuple(execution))


_PY_TYPES = {
    "u32": "int",
    "execution_kind": "FunctionKind",
    "string": "str",
    "optional_string": "str | None",
    "names": "tuple[str, ...]",
}


def render_python(schema: DeclarationSchema) -> str:
    header = "<" + "".join(
        _SCALARS[field.kind] for field in schema.fields if field.kind in _SCALARS
    )
    parameters: list[str] = []
    words: list[str] = []
    writes: list[str] = []
    for field in schema.fields:
        if field.kind == "flags":
            bits = [row for row in field.bits if row[0] not in field.rust_front]
            parameters.extend(f"{name}: bool" for name, _ in bits)
            words.append(" | ".join(f"(int({name}) << {bit})" for name, bit in bits))
            continue
        parameters.append(f"{field.name}: {_PY_TYPES[field.kind]}")
        match field.kind:
            case "u32":
                words.append(field.name)
            case "execution_kind":
                words.append(f"execution_kind_word({field.name})")
            case "string" | "optional_string":
                writes.append(f"    write_string({field.name})\n")
            case "names":
                writes.append(
                    f"    packet.extend(_WORD.pack(len({field.name})))\n"
                    f"    for text in {field.name}:\n"
                    "        write_string(text)\n"
                )
    kinds = "".join(
        f"    FunctionKind.{python}: {value},\n"
        for python, _, value in schema.execution_kinds
    )
    args = "".join(f"    {parameter},\n" for parameter in parameters)
    return f"""# @generated by tools/gen_wasm_abi.py from runtime/runtime_abi.toml.
from struct import Struct

from molt.compiler_analysis.python_function_kind import FunctionKind

_HEADER = Struct({header!r})
_WORD = Struct("<I")
_ABSENT_STRING = {schema.absent_string}
_EXECUTION_KIND = {{
{kinds}}}


def execution_kind_word(kind: FunctionKind) -> int:
    return _EXECUTION_KIND[kind]


def encode(*,
{args}) -> bytes:
    packet = bytearray(_HEADER.pack({", ".join(words)}))

    def write_string(value: str | None) -> None:
        if value is None:
            packet.extend(_WORD.pack(_ABSENT_STRING))
            return
        data = value.encode("utf-8", errors="surrogatepass")
        if len(data) >= _ABSENT_STRING:
            raise ValueError("compiled declaration string is too long")
        packet.extend(_WORD.pack(len(data)))
        packet.extend(data)

{"".join(writes)}    return bytes(packet)
"""


_RS_FIELDS = {
    "u32": ("u32", "reader.word()?"),
    "execution_kind": (
        "CodeExecutionKind",
        "CodeExecutionKind::decode(u64::from(reader.byte()?))?",
    ),
    "string": ("&'a [u8]", "reader.string()??"),
    "optional_string": ("Option<&'a [u8]>", "reader.string()?"),
    "names": ("Names<'a>", "reader.names()?"),
}


def render_rust(schema: DeclarationSchema) -> str:
    fields: list[tuple[str, str]] = []
    reads: list[str] = []
    for field in schema.fields:
        if field.kind == "flags":
            mask = sum(1 << bit for _, bit in field.bits)
            reads.append(f"        let {field.name} = reader.byte()?;\n")
            # A full byte has no unknown flag to refuse.
            if mask != 0xFF:
                reads.append(
                    f"        if {field.name} & !{mask} != 0 {{ return None; }}\n"
                )
            for name, bit in field.bits:
                fields.append((name, "bool"))
                reads.append(f"        let {name} = {field.name} & {1 << bit} != 0;\n")
        else:
            type_, value = _RS_FIELDS[field.kind]
            fields.append((field.name, type_))
            reads.append(f"        let {field.name} = {value};\n")
    members = "".join(f"    pub(super) {name}: {type_},\n" for name, type_ in fields)
    values = ", ".join(name for name, _ in fields)
    return f"""// @generated by tools/gen_wasm_abi.py from runtime/runtime_abi.toml.
use crate::object::layout::CodeExecutionKind;

#[derive(Clone, Copy)]
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {{
    fn word(&mut self) -> Option<u32> {{
        let (value, rest) = self.0.split_first_chunk::<4>()?;
        self.0 = rest;
        Some(u32::from_le_bytes(*value))
    }}

    fn byte(&mut self) -> Option<u8> {{
        let (value, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(*value)
    }}

    fn string(&mut self) -> Option<Option<&'a [u8]>> {{
        let len = self.word()?;
        if len == {schema.absent_string} {{
            return Some(None);
        }}
        let (value, rest) = self.0.split_at_checked(len as usize)?;
        if !crate::builtins::strings::is_wtf8(value) {{
            return None;
        }}
        self.0 = rest;
        Some(Some(value))
    }}

    fn names(&mut self) -> Option<Names<'a>> {{
        let len = self.word()? as usize;
        let start = *self;
        for _ in 0..len {{
            self.string()??;
        }}
        Some(Names {{ len, start }})
    }}
}}

pub(super) struct Names<'a> {{
    pub(super) len: usize,
    start: Reader<'a>,
}}

impl<'a> Names<'a> {{
    pub(super) fn iter(&self) -> impl Iterator<Item = &'a [u8]> {{
        let mut reader = self.start;
        (0..self.len).map(move |_| reader.string().flatten().expect("validated declaration name"))
    }}
}}

pub(super) struct Declaration<'a> {{
{members}}}

impl<'a> Declaration<'a> {{
    pub(super) fn read(bytes: &'a [u8]) -> Option<Self> {{
        let mut reader = Reader(bytes);
{"".join(reads)}        reader.0.is_empty().then_some(Self {{ {values} }})
    }}
}}
"""


def render_rust_producer(schema: DeclarationSchema) -> str:
    """Emit the compiler writer from the same schema as runtime admission."""
    types = {
        "u32": "u32",
        "execution_kind": "CodeExecutionKind",
        "string": "&'a str",
        "optional_string": "Option<&'a crate::python_string::PythonString>",
        "names": "&'a [&'a str]",
    }
    members: list[str] = []
    writes: list[str] = []
    for field in schema.fields:
        name = field.name
        if field.kind == "flags":
            for flag, _ in field.bits:
                members.append(f"    pub {flag}: bool,\n")
            word = " | ".join(
                f"(u8::from(self.{flag}) << {bit})" if bit else f"u8::from(self.{flag})"
                for flag, bit in field.bits
            )
            writes.append(f"        output.push({word});\n")
            continue
        members.append(f"    pub {name}: {types[field.kind]},\n")
        match field.kind:
            case "u32":
                writes.append(f"        output.extend(self.{name}.to_le_bytes());\n")
            case "execution_kind":
                writes.append(f"        output.push(self.{name} as u8);\n")
            case "string":
                writes.append(
                    f"        put_text(&mut output, Some(self.{name}.as_bytes()))?;\n"
                )
            case "optional_string":
                writes.append(
                    f"        put_text(&mut output, self.{name}.map(|text| text.as_surrogatepass_bytes()))?;\n"
                )
            case "names":
                writes.append(
                    f"        put_count(&mut output, self.{name}.len())?;\n"
                    f"        for &text in self.{name} {{\n"
                    "            put_text(&mut output, Some(text.as_bytes()))?;\n"
                    "        }\n"
                )
    kinds = "".join(
        f"    {rust} = {value},\n" for _, rust, value in schema.execution_kinds
    )
    return f"""// @generated by tools/gen_wasm_abi.py from runtime/runtime_abi.toml.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CodeExecutionKind {{
{kinds}}}

pub struct CompiledDeclaration<'a> {{
{"".join(members)}}}

impl CompiledDeclaration<'_> {{
    pub fn encode(&self) -> Result<Vec<u8>, &'static str> {{
        let mut output = Vec::new();
{"".join(writes)}        Ok(output)
    }}
}}

const ABSENT_STRING: u32 = {schema.absent_string};

fn put_count(output: &mut Vec<u8>, count: usize) -> Result<(), &'static str> {{
    let count = u32::try_from(count).map_err(|_| "compiled declaration count exceeds u32")?;
    output.extend(count.to_le_bytes());
    Ok(())
}}

fn put_text(output: &mut Vec<u8>, text: Option<&[u8]>) -> Result<(), &'static str> {{
    let Some(text) = text else {{
        output.extend(ABSENT_STRING.to_le_bytes());
        return Ok(());
    }};
    if text.len() >= ABSENT_STRING as usize {{
        return Err("compiled declaration text is too long");
    }}
    put_count(output, text.len())?;
    output.extend(text);
    Ok(())
}}
"""
