"""Generate the `_ast` node types from pinned CPython `Parser/Python.asdl`.

CPython's Parser/asdl_c.py defines the projection: class order, bases, docs,
field types, defaults and abstract classes. No source is executed.
"""

from __future__ import annotations

import json
import re
import sys
from dataclasses import dataclass
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from molt.target_python_policy import SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS  # noqa: E402
from tools import gen_stdlib_module_union as sources  # noqa: E402
from tools.generator_io import generator_main, rustfmt_source  # noqa: E402

TABLES = _REPO_ROOT / "runtime/molt-runtime/src/builtins/ast_schema_generated.rs"
MODULE = _REPO_ROOT / "src/molt/stdlib/_ast.py"
_TOKEN = re.compile(r"\s+|--[^\n]*|(?P<token>[A-Za-z_][A-Za-z0-9_]*|[{}()=|,*?])")
_BUILTIN_TYPES = {
    "identifier": "Str",
    "string": "Str",
    "int": "Int",
    "constant": "Object",
}


@dataclass(frozen=True)
class Field:
    type: str
    marks: str
    name: str

    def __str__(self) -> str:
        return f"{self.type}{self.marks} {self.name}"


@dataclass(frozen=True)
class Node:
    name: str
    base: str | None
    fields: tuple[Field, ...]
    # None when the class inherits `_attributes`.
    attributes: tuple[Field, ...] | None
    doc: str
    abstract: bool


class _Reader:
    def __init__(self, text: str) -> None:
        self.tokens: list[str] = []
        position = 0
        while position < len(text):
            match = _TOKEN.match(text, position)
            if match is None:
                raise ValueError(
                    f"unexpected ASDL text: {text[position : position + 20]!r}"
                )
            if match["token"]:
                self.tokens.append(match["token"])
            position = match.end()
        self.tokens.reverse()

    def at(self, token: str) -> bool:
        return bool(self.tokens) and self.tokens[-1] == token

    def take(self, expected: str | None = None) -> str:
        if not self.tokens or expected not in (None, self.tokens[-1]):
            found = self.tokens[-1] if self.tokens else "the end"
            raise ValueError(f"ASDL needs {expected or 'a token'}, found {found}")
        return self.tokens.pop()

    def name(self) -> str:
        token = self.take()
        if not token.isidentifier():
            raise ValueError(f"ASDL needs a name, found {token!r}")
        return token

    def fields(self) -> tuple[Field, ...]:
        result: list[Field] = []
        self.take("(")
        while not self.at(")"):
            if result:
                self.take(",")
            kind, marks = self.name(), ""
            while self.at("*") or self.at("?"):
                marks += self.take()
            result.append(Field(kind, marks, self.name()))
        self.take(")")
        return tuple(result)

    def attributes(self) -> tuple[Field, ...]:
        if not self.at("attributes"):
            return ()
        self.take()
        return self.fields()


def _signature(name: str, fields: tuple[Field, ...]) -> str:
    return f"{name}({', '.join(map(str, fields))})" if fields else name


def parse_schema(text: str) -> tuple[Node, ...]:
    reader = _Reader(text)
    reader.take("module")
    reader.name()
    reader.take("{")
    nodes: list[Node] = []
    while not reader.at("}"):
        name = reader.name()
        reader.take("=")
        if reader.at("("):
            fields = reader.fields()
            attributes = reader.attributes()
            doc = _signature(name, fields)
            nodes.append(Node(name, None, fields, attributes, doc, False))
            continue
        cases: list[tuple[str, tuple[Field, ...]]] = []
        while not cases or reader.at("|"):
            if cases:
                reader.take("|")
            case = reader.name()
            cases.append((case, reader.fields() if reader.at("(") else ()))
        attributes = reader.attributes()
        signatures = [_signature(*case) for case in cases]
        simple = not any(fields for _, fields in cases)
        separator = " | " if simple else f"\n{' ' * (len(name) + 1)}| "
        doc = f"{name} = {separator.join(signatures)}"
        nodes.append(Node(name, None, (), attributes, doc, True))
        nodes.extend(
            Node(case, name, fields, None, signature, False)
            for (case, fields), signature in zip(cases, signatures)
        )
    reader.take("}")
    names = [node.name for node in nodes]
    if len(set(names)) != len(names):
        raise ValueError("ASDL declares a node name twice")
    for node in nodes:
        for field in (*node.fields, *(node.attributes or ())):
            if field.type not in _BUILTIN_TYPES and field.type not in names:
                raise ValueError(
                    f"{node.name}.{field.name} has unknown type {field.type}"
                )
    return tuple(nodes)


def render_tables(schemas: tuple[tuple[str, tuple[Node, ...]], ...]) -> str:
    """Store each distinct row once. A release is a list of row numbers."""
    names = tuple(dict.fromkeys(node.name for _, nodes in schemas for node in nodes))
    rows = tuple(dict.fromkeys(node for _, nodes in schemas for node in nodes))
    field_lists = tuple(
        dict.fromkeys(
            values for row in rows for values in (row.fields, row.attributes) if values
        )
    )

    def fields(values: tuple[Field, ...]) -> str:
        return f"FIELDS_{field_lists.index(values)}" if values else "&[]"

    lines = [
        "// @generated by tools/gen_ast_schema.py; do not edit.\n",
        "// Source: pinned CPython Parser/Python.asdl.\n",
        "// Source receipts: config/cpython_stdlib_snapshot.json.\n",
        "use super::{Field, Node, NodeId, field};\n",
        "use super::FieldKind::{Int, Node as Child, Object, Str};\n",
        "use super::Quantity::{One, Optional, Sequence};\n",
        f"pub(super) const NODE_COUNT: usize = {len(names)};\n",
        f"pub(super) const EXPR_CONTEXT: NodeId = NodeId({names.index('expr_context')});\n",
        f"pub(super) const LOAD: NodeId = NodeId({names.index('Load')});\n",
    ]
    for index, values in enumerate(field_lists):
        lines.append(f"const FIELDS_{index}: &[Field] = &[\n")
        for field in values:
            kind = (
                _BUILTIN_TYPES.get(field.type)
                or f"Child(NodeId({names.index(field.type)}))"
            )
            # The last mark decides, as `Field.seq` and `Field.opt` in asdl.py.
            quantity = {"": "One", "?": "Optional", "*": "Sequence"}[field.marks[-1:]]
            lines.append(f"field({json.dumps(field.name)}, {kind}, {quantity}),\n")
        lines.append("];\n")
    lines.append(f"static ROWS: [Node; {len(rows)}] = [\n")
    for row in rows:
        base = "None" if row.base is None else f"Some(NodeId({names.index(row.base)}))"
        attributes = (
            "None" if row.attributes is None else f"Some({fields(row.attributes)})"
        )
        lines.append(
            f"Node {{\nid: NodeId({names.index(row.name)}),\nname: {json.dumps(row.name)},\n"
            f"base: {base},\nfields: {fields(row.fields)},\nattributes: {attributes},\n"
            f"doc: {json.dumps(row.doc)},\nis_abstract: {json.dumps(row.abstract)},\n}},\n"
        )
    lines.append("];\n")
    lines.append("/// The node types of one release, in the order of the ASDL file.\n")
    lines.append(
        "pub(super) fn release(minor: i64) -> impl Iterator<Item = &'static Node> {\n"
    )
    lines.append("let rows: &[u8] = match minor {\n")
    for version, nodes in schemas:
        order = ", ".join(str(rows.index(node)) for node in nodes)
        lines.append(f"{version.split('.')[1]} => &[{order}],\n")
    lines.append("_ => &[],\n};\nrows.iter().map(|&row| &ROWS[usize::from(row)])\n}\n")
    return "".join(lines)


def render_module(schemas: tuple[tuple[str, tuple[Node, ...]], ...]) -> str:
    surfaces: list[tuple[str, tuple[str, ...]]] = []
    for version, nodes in schemas:
        names = tuple(node.name for node in nodes)
        if not surfaces or surfaces[-1][1] != names:
            surfaces.append((version, names))
    lines = [
        '"""Abstract syntax tree node types."""\n',
        "# Generated by tools/gen_ast_schema.py from Parser/Python.asdl; do not edit.\n\n",
        "from sys import version_info as _version_info\n\n",
        "from _intrinsics import require_intrinsic as _require_intrinsic\n\n",
        # The order of `astmodule_exec` in Python/Python-ast.c.
        "if _version_info >= (3, 15):\n",
        # tools/gen_intrinsics.py owns the text between these two lines.
        "    # BEGIN PUBLIC OBJECT molt_ast_is_abstract\n",
        "    # Generated by tools/gen_intrinsics.py from public_objects.toml.\n",
        "    _is_abstract = _require_intrinsic('molt_ast_is_abstract')\n",
        "    # END PUBLIC OBJECT molt_ast_is_abstract\n\n",
        '_node_types = _require_intrinsic("molt_ast_node_types")()\n',
        "AST = _node_types[0]\n",
        "PyCF_ALLOW_TOP_LEVEL_AWAIT = 0x2000\n",
        "PyCF_ONLY_AST = 0x0400\n",
        "PyCF_TYPE_COMMENTS = 0x1000\n",
        "if _version_info >= (3, 13):\n    PyCF_OPTIMIZED_AST = 0x8400\n\n",
    ]
    for position, (version, names) in enumerate(reversed(surfaces)):
        major, minor = version.split(".")
        last = position == len(surfaces) - 1
        indent = "" if last and position == 0 else "    "
        if indent:
            lines.append(
                "else:\n"
                if last
                else f"{'el' if position else ''}if _version_info >= ({major}, {minor}):\n"
            )
        lines.append(f"{indent}(\n")
        lines.extend(f"{indent}    {name},\n" for name in names)
        lines.append(f"{indent}) = _node_types[1:]\n")
    lines.append("\ndel _node_types, _require_intrinsic, _version_info\n")
    return "".join(lines)


def generated_outputs() -> dict[Path, str]:
    snapshots = sources.pinned_snapshots(SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS)
    schemas = tuple(
        (
            version,
            parse_schema(
                next(
                    i.text for i in snapshots[version].inputs if i.role == "ast_schema"
                )
            ),
        )
        for version in SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS
    )
    return {
        TABLES: rustfmt_source(render_tables(schemas), label="syntax tree node types"),
        MODULE: render_module(schemas),
    }


def main(argv: list[str] | None = None) -> int:
    return generator_main(generated_outputs, argv, description=__doc__)


if __name__ == "__main__":
    raise SystemExit(main())
