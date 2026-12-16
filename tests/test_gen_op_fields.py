"""The OpIR field table and its generated struct stay one authority."""

from __future__ import annotations

from pathlib import Path

import pytest

from tools import gen_op_fields as gen


def test_generated_struct_matches_the_table() -> None:
    ((path, text),) = gen.generated_outputs().items()
    assert path.read_text(encoding="utf-8") == text


def test_wire_fields_are_transported_in_table_order() -> None:
    fields = gen.load_fields()
    text = gen.OUTPUT.read_text(encoding="utf-8")
    listed = text.split("const OP_FIELDS: &[&str] = &[", 1)[1].split("];", 1)[0]
    assert [name.strip().strip('"') for name in listed.split(",") if name.strip()] == [
        field.name for field in fields if field.transport != "compiler_only"
    ]
    serializer = text.split("impl serde::Serialize for OpIR", 1)[1].split(
        "const OP_FIELDS", 1
    )[0]
    # Each field lives in exactly one struct: hot inline, cold boxed.
    op_ir = text.split("pub struct OpIR {", 1)[1].split("\n}", 1)[0]
    op_cold = text.split("pub struct OpCold {", 1)[1].split("\n}", 1)[0]
    for field in fields:
        declaration = f"pub {field.name}:"
        assert (declaration in op_ir) == (field.place == "hot"), field.name
        assert (declaration in op_cold) == (field.place == "cold"), field.name
        assert (f'"{field.name}"' in serializer) == (
            field.transport != "compiler_only"
        ), field.name


@pytest.mark.parametrize(
    ("row", "message"),
    [
        ('place = "cold"\ntransport = "default"\ntype = "bool"', "must be an Option"),
        (
            'place = "warm"\ntransport = "always"\ntype = "Option<i64>"',
            "not hot or cold",
        ),
        (
            'place = "hot"\ntransport = "sometimes"\ntype = "Option<i64>"',
            "unknown transport",
        ),
        ('place = "hot"\ntransport = "skip_none"\ntype = "bool"', "needs an Option"),
    ],
)
def test_the_table_refuses_inconsistent_rows(
    tmp_path: Path, row: str, message: str
) -> None:
    table = tmp_path / "op_fields.toml"
    table.write_text(
        '[[field]]\nname = "kind"\ntype = "crate::OpKind"\nplace = "hot"\n'
        'transport = "wire_kind"\n\n[[field]]\nname = "probe"\n' + row + "\n",
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match=message):
        gen.load_fields(table)
