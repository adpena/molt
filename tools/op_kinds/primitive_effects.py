"""Declarative primitive operator effects for Rust TIR."""

from __future__ import annotations

from dataclasses import dataclass
from itertools import product

from .errors import OpKindTableError
from .schema import opcode_raises


PRIMITIVE_SCALAR_TYPES = frozenset(
    {"I64", "BigInt", "F64", "Bool", "Str", "Bytes", "None"}
)

# Exact builtin class identities an effect case may key on, beyond the
# scalars: an exact range and the iterators of exact builtin classes.
_CLASS_TYPE_PATTERNS = {
    "Range": "TirType::Range",
    "RangeIterator": "TirType::Iterator(crate::tir::types::IteratorClass::Range, _)",
    "StrIterator": "TirType::Iterator(crate::tir::types::IteratorClass::Str, _)",
    "BytesIterator": "TirType::Iterator(crate::tir::types::IteratorClass::Bytes, _)",
}
EFFECT_CASE_TYPES = PRIMITIVE_SCALAR_TYPES | frozenset(_CLASS_TYPE_PATTERNS)

# Effects by case purity. `fresh_nothrow` builds a new object (two results are
# never one) and raises nothing; `advance_nothrow` advances its operand's own
# state and raises nothing.
_PURITY_EFFECTS = {
    "pure": "OPCODE_EFFECTS_PURE",
    "pure_may_throw": "OPCODE_EFFECTS_PURE_MAY_THROW",
    "fresh_nothrow": (
        "OpcodeEffects { consistent: false, effect_free: true, nothrow: true, "
        "may_access_arbitrary_heap: false, may_call_python: false }"
    ),
    "advance_nothrow": (
        "OpcodeEffects { consistent: false, effect_free: false, nothrow: true, "
        "may_access_arbitrary_heap: true, may_call_python: false }"
    ),
}


def comparison_warning_pairs(data: dict) -> tuple[tuple[str, str], ...]:
    rows = data.get("comparison_warning_pairs")
    if not isinstance(rows, list):
        raise OpKindTableError("comparison_warning_pairs must be an array")
    pairs: set[tuple[str, str]] = set()
    for row in rows:
        if (
            not isinstance(row, list)
            or len(row) != 2
            or any(
                not isinstance(ty, str) or ty not in PRIMITIVE_SCALAR_TYPES
                for ty in row
            )
        ):
            raise OpKindTableError(
                "comparison warning pair requires two exact scalar types"
            )
        pair = tuple(sorted(row))
        if pair in pairs:
            raise OpKindTableError("duplicate comparison warning pair")
        pairs.add(pair)
    return tuple(sorted(pairs))


@dataclass(frozen=True)
class PrimitiveEffectCase:
    opcodes: tuple[str, ...]
    operands: tuple[tuple[str, ...], ...]
    purity: str


def primitive_effect_cases(data: dict) -> tuple[PrimitiveEffectCase, ...]:
    rows = data.get("primitive_operator_effect_cases")
    if not isinstance(rows, list) or not rows:
        raise OpKindTableError(
            "primitive_operator_effect_cases must be a nonempty list"
        )
    opcodes = {row["name"]: row for row in data["opcode"]}
    seen: set[tuple[str, tuple[str, ...]]] = set()
    cases: list[PrimitiveEffectCase] = []
    for row in rows:
        if not isinstance(row, dict) or set(row) != {"opcodes", "operands", "purity"}:
            raise OpKindTableError(
                "primitive operator effect case requires opcodes, operands, purity"
            )
        names, operands, purity = row["opcodes"], row["operands"], row["purity"]
        if (
            not isinstance(names, list)
            or not names
            or any(not isinstance(n, str) or n not in opcodes for n in names)
        ):
            raise OpKindTableError(
                "primitive operator effect case has unknown or missing opcode"
            )
        if len(set(names)) != len(names):
            raise OpKindTableError(
                "primitive operator effect case has duplicate opcode"
            )
        if not isinstance(operands, list) or len(operands) not in (1, 2):
            raise OpKindTableError(
                "primitive operator effect case requires unary or binary operands"
            )
        for group in operands:
            if (
                not isinstance(group, list)
                or not group
                or any(
                    not isinstance(ty, str) or ty not in EFFECT_CASE_TYPES
                    for ty in group
                )
            ):
                raise OpKindTableError(
                    "primitive operator effect case has unknown or empty operand domain"
                )
            if len(set(group)) != len(group):
                raise OpKindTableError(
                    "primitive operator effect case has duplicate operand type"
                )
        if purity not in _PURITY_EFFECTS:
            raise OpKindTableError("primitive operator effect case has invalid purity")
        for name in names:
            opcode = opcodes[name]
            # The coarse row must stay the conservative floor the case refines.
            if not (
                opcode_raises(opcode)
                and (
                    opcode["side_effecting"]
                    or purity in ("fresh_nothrow", "advance_nothrow")
                )
                and opcode["purity"] == "impure"
            ):
                raise OpKindTableError(
                    f"primitive operator {name} must retain conservative coarse effects"
                )
            if type(opcode.get("operand_arity")) is not int or opcode[
                "operand_arity"
            ] != len(operands):
                raise OpKindTableError(
                    f"primitive operator {name} operands must match canonical fixed operand_arity"
                )
            for types in product(*operands):
                key = name, types
                if key in seen:
                    raise OpKindTableError(
                        f"duplicate primitive operator effect case: {key}"
                    )
                seen.add(key)
        cases.append(
            PrimitiveEffectCase(tuple(names), tuple(tuple(g) for g in operands), purity)
        )
    return tuple(cases)


def render_primitive_effects_rs(data: dict) -> str:
    cases = primitive_effect_cases(data)
    governed = sorted({name for case in cases for name in case.opcodes})
    lines = [
        "/// Exact primitive effects; annotations must not supply operand facts.\n",
        "pub fn opcode_primitive_effects_table(opcode: OpCode, operands: &[&TirType]) -> Option<OpcodeEffects> {\n",
        "    let left = operands.first().map(|ty| ty.semantic_type()).unwrap_or(&TirType::DynBox);\n",
        "    let right = operands.get(1).map(|ty| ty.semantic_type()).unwrap_or(&TirType::DynBox);\n",
        "    match (opcode, operands.len(), left, right) {\n",
    ]
    for case in cases:
        names = " | ".join(f"OpCode::{n}" for n in case.opcodes)
        groups = [
            " | ".join(_CLASS_TYPE_PATTERNS.get(ty, f"TirType::{ty}") for ty in g)
            for g in case.operands
        ]
        if len(groups) == 1:
            groups.append("_")
        effect = _PURITY_EFFECTS[case.purity]
        lines.append(
            f"        ({names}, {len(case.operands)}, {groups[0]}, {groups[1]}) => Some({effect}),\n"
        )
    # An operation outside every case keeps its own coarse row. For a
    # side-effecting row that is the impure floor.
    opcodes = {row["name"]: row for row in data["opcode"]}
    impure = [name for name in governed if opcodes[name]["side_effecting"]]
    coarse = [name for name in governed if not opcodes[name]["side_effecting"]]
    if impure:
        names = " | ".join(f"OpCode::{name}" for name in impure)
        lines.append(f"        ({names}, _, _, _) => Some(OPCODE_EFFECTS_IMPURE),\n")
    if coarse:
        names = " | ".join(f"OpCode::{name}" for name in coarse)
        lines.append(
            f"        ({names}, _, _, _) => Some(opcode.definition().effects),\n"
        )
    lines.append("        _ => None,\n    }\n}\n\n")
    return "".join(lines)
