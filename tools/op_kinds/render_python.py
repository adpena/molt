from __future__ import annotations

from .registration import (
    frontend_kinds_for_wire_kind,
    registered_frontend_kinds,
    integration_lowered_kinds,
    registered_python_wire_kinds,
    registered_simpleir_kinds,
)
from .runtime_requirements import (
    integer_semantics_by_kind,
    runtime_callable_attribute_requirement_masks,
    runtime_symbol_requirement_masks,
    runtime_kind_requirement_masks,
    target_runtime_requirement_masks,
)

from .validate import (
    _frontend_effect_class_map,
)
from .schema import _SIMPLEIR_CALL_TARGET_ROLES


def _canonical_kinds_for_opcodes(data: dict, opcodes: set[str]) -> list[str]:
    out: set[str] = set()
    for row in data.get("kind", []):
        if row.get("mapper_opcode") in opcodes:
            out.add(row["canonical"])
    return sorted(out)


def _render_py_frozenset(name: str, values: list[str]) -> str:
    kind_type = (
        "FrontendOpKind"
        if name.startswith("FRONTEND_") or name == "CHECK_EXCEPTION_SKIP_KINDS"
        else "WireOpKind"
    )
    out: list[str] = [f"{name}: frozenset[{kind_type}] = frozenset(\n", "    {\n"]
    for value in sorted(values):
        out.append(f'        "{value}",\n')
    out.extend(["    }\n", ")\n\n"])
    return "".join(out)


def _frontend_truthiness_control_kinds(data: dict) -> set[str]:
    control = {row["kind"] for row in data.get("simpleir_control_kind", [])}
    return {
        frontend_kind
        for kind in data.get("simpleir_truthiness_semantics_kinds", [])
        if kind in control
        for frontend_kind in frontend_kinds_for_wire_kind(data, kind)
    }


def _frontend_arbitrary_heap_map(data: dict) -> dict[str, bool]:
    """Project opcode callback/global-memory effects to frontend op kinds."""

    opcodes = {
        row["name"]: row.get("may_access_arbitrary_heap", row["purity"] == "impure")
        for row in data.get("opcode", [])
    }
    effects: dict[str, bool] = {}
    for row in data.get("kind", []):
        if row.get("mapper_opcode") not in opcodes:
            continue
        for spelling in [row["canonical"], *row.get("aliases", [])]:
            for kind in frontend_kinds_for_wire_kind(data, spelling):
                effects[kind] = opcodes[row["mapper_opcode"]]
    for table in ("frontend_raising_kind", "frontend_check_exception_skip"):
        for row in data.get(table, []):
            if row.get("opcode") in opcodes:
                effects[row["kind"]] = opcodes[row["opcode"]]
    for kind, effect in _frontend_effect_class_map(data).items():
        effects.setdefault(kind, effect == "writes_heap")
    for row in data.get("frontend_effect_kind", []):
        if row["effect"] == "writes_heap":
            effects[row["kind"]] = True
    # Frontend-only CFG condition ops execute Python truthiness on dynamic
    # operands. Their membership is derived from the existing semantic and
    # control authorities; there is no parallel callback-control list.
    effects.update(dict.fromkeys(_frontend_truthiness_control_kinds(data), True))
    # Pre-serialization transfer operations can have a narrower arbitrary-heap
    # contract than their preserved Copy opcode or their local memory effects.
    # Keep that distinction explicit in the existing frontend authority.
    for row in data.get("frontend_effect_kind", []):
        if "may_access_arbitrary_heap" in row:
            effects[row["kind"]] = row["may_access_arbitrary_heap"]
    return effects


def _render_py_binary_image_fact_sets(data: dict) -> str:
    heap_roots = set(
        _canonical_kinds_for_opcodes(
            data, set(data.get("escape_alloc_site_opcodes", []))
        )
    )
    # Result ownership cannot prove a fresh allocation: lookups may acquire
    # an already published object. Keep this category independent.
    owned_value_roots = set(data.get("classifier_owned_value", []))
    heap_roots.update(data.get("classifier_exception_creation_ref", []))
    heap_roots.update(row["kind"] for row in data.get("absorbing_kind", []))

    stack_roots = set(_canonical_kinds_for_opcodes(data, {"StackAlloc"}))
    heap_roots.difference_update(stack_roots)
    ref_retain = set(
        _canonical_kinds_for_opcodes(
            data, set(data.get("refcount_balance_inc_opcodes", []))
        )
    )
    ref_retain.update(data.get("classifier_owned_alias", []))
    ref_retain.update(
        _canonical_kinds_for_opcodes(
            data,
            {
                row["name"]
                for row in data.get("opcode", [])
                if row.get("result_mints_owned_selected_operand", False)
            },
        )
    )

    ref_release = set(
        _canonical_kinds_for_opcodes(
            data, set(data.get("refcount_balance_dec_opcodes", []))
        )
    )
    ref_release.update(
        _canonical_kinds_for_opcodes(
            data,
            {row["opcode"] for row in data.get("explicit_release_operand", [])},
        )
    )
    ref_release.update(_canonical_kinds_for_opcodes(data, {"Free"}))

    local_only_operands = set(
        _canonical_kinds_for_opcodes(
            data, set(data.get("opcode_has_local_only_operands_opcodes", []))
        )
    )
    local_only_operands.update(data.get("classifier_no_heap_move", []))

    out: list[str] = []
    out.append("# Binary-image allocation/ownership analysis categories. These are\n")
    out.append(
        "# generated from the same opcode and preserved-Copy ownership facts that\n"
    )
    out.append(
        "# TIR, escape analysis, drop insertion, and refcount analysis consume.\n"
    )
    out.append(
        "# The analyzer canonicalizes first-class aliases before checking these\n"
    )
    out.append("# sets; preserved Copy spellings stay explicit registry facts.\n")
    out.append(
        _render_py_frozenset("BINARY_IMAGE_HEAP_ALLOC_ROOT_KINDS", sorted(heap_roots))
    )
    out.append(
        _render_py_frozenset(
            "BINARY_IMAGE_OWNED_VALUE_ROOT_KINDS", sorted(owned_value_roots)
        )
    )
    out.append(
        _render_py_frozenset("BINARY_IMAGE_STACK_ALLOC_ROOT_KINDS", sorted(stack_roots))
    )
    out.append(
        _render_py_frozenset("BINARY_IMAGE_REF_RETAIN_KINDS", sorted(ref_retain))
    )
    out.append(
        _render_py_frozenset("BINARY_IMAGE_REF_RELEASE_KINDS", sorted(ref_release))
    )
    out.append(
        _render_py_frozenset(
            "BINARY_IMAGE_LOCAL_ONLY_OPERAND_KINDS", sorted(local_only_operands)
        )
    )
    return "".join(out)


# ---------------------------------------------------------------------------
# Python rendering (frontend canonical spellings)
# ---------------------------------------------------------------------------


def _render_py_frontend_effect_sets(data: dict) -> str:
    effects = _frontend_effect_class_map(data)
    out: list[str] = []
    out.append("# Frontend effects for traceback location placement.\n")
    out.append(
        "# Coarse callback/global-memory axis projected from each mapped opcode's\n"
    )
    out.append(
        "# OpcodeEffects.may_access_arbitrary_heap fact. This stays independent of\n"
    )
    out.append("# structural control classes so operations can invalidate heap/guard\n")
    out.append("# facts without losing their structural control classification.\n")
    out.append(
        "# Explicit false differs from an unregistered kind, which fails closed.\n"
    )
    out.append("FRONTEND_ARBITRARY_HEAP_EFFECT: dict[FrontendOpKind, bool] = {\n")
    for kind, may_access in sorted(_frontend_arbitrary_heap_map(data).items()):
        out.append(f'    "{kind}": {may_access},\n')
    out.append("}\n\n")

    out.append(
        "# Operations whose s_value names a compiled function (HF-847 slice 1).\n"
        "# Static link reachability retains exactly the functions they name.\n"
    )
    out.append(
        _render_py_frozenset(
            "SIMPLEIR_FUNCTION_REFERENCE_KINDS",
            # A published cell gains its target only when Rust connects the
            # initializer to this exact read. Frontend spellings are not targets.
            [
                row["kind"]
                for row in data["simpleir_function_reference_roles"]
                if row["role"] != "published"
            ],
        )
    )
    out.append(
        _render_py_frozenset(
            "SIMPLEIR_FUNCTION_REFERENCE_S_VALUE_KINDS",
            data["simpleir_function_reference_s_value_kinds"],
        )
    )
    out.append(
        "# Executable named targets remain distinct from opaque callable hints.\n"
    )
    out.append("SimpleIrCallTargetRole = Literal[\n")
    for role in sorted(_SIMPLEIR_CALL_TARGET_ROLES):
        out.append(f'    "{role}",\n')
    out.append("]\n\n")
    out.append("SIMPLEIR_CALL_TARGET_ROLES: dict[str, SimpleIrCallTargetRole] = {\n")
    target_roles = {
        entry["spelling"]: entry["role"]
        for row in data.get("kind", [])
        for entry in row.get("simpleir_call_target_roles", [])
    }
    for kind, role in sorted(target_roles.items()):
        out.append(f'    "{kind}": "{role}",\n')
    out.append("}\n\n")
    protected_gateway_callables = sorted(
        set(data.get("simpleir_runtime_protected_gateway_callables", []))
    )
    out.append(
        "SIMPLEIR_RUNTIME_PROTECTED_GATEWAY_CALLABLES: frozenset[str] = frozenset(\n"
    )
    out.append("    {\n")
    for qualified in protected_gateway_callables:
        out.append(f'        "{qualified}",\n')
    out.append("    }\n")
    out.append(")\n\n")

    requirement_carriers = sorted(
        set(data.get("simpleir_runtime_requirement_carrier_kinds", []))
    )
    out.append(
        "SIMPLEIR_RUNTIME_REQUIREMENT_CARRIER_KINDS: frozenset[str] = frozenset(\n"
    )
    out.append("    {\n")
    for kind in requirement_carriers:
        out.append(f'        "{kind}",\n')
    out.append("    }\n")
    out.append(")\n\n")
    runtime_symbol_carriers = sorted(
        set(data.get("simpleir_runtime_symbol_carrier_kinds", []))
    )
    out.append("SIMPLEIR_RUNTIME_SYMBOL_CARRIER_KINDS: frozenset[str] = frozenset(\n")
    out.append("    {\n")
    for kind in runtime_symbol_carriers:
        out.append(f'        "{kind}",\n')
    out.append("    }\n")
    out.append(")\n\n")
    class_definition_carriers = sorted(
        set(data.get("simpleir_class_definition_carrier_kinds", []))
    )
    out.append(
        "# Wire operations that name a class statement in `class_definition` (HF-220).\n"
    )
    out.append("SIMPLEIR_CLASS_DEFINITION_CARRIER_KINDS: frozenset[str] = frozenset(\n")
    out.append("    {\n")
    for kind in class_definition_carriers:
        out.append(f'        "{kind}",\n')
    out.append("    }\n")
    out.append(")\n\n")
    out.append(
        "# Explicit acquisition-provenance requirement bits shared with target admission.\n"
    )
    out.append(
        "SIMPLEIR_RUNTIME_REQUIREMENT_MASK_BITS: int = "
        f"{data['simpleir_runtime_requirement_mask_bits']}\n"
    )
    known_mask = sum(
        1 << row["bit"] for row in data["simpleir_runtime_requirement_roles"]
    )
    out.append(f"SIMPLEIR_RUNTIME_REQUIREMENT_ALL: int = {known_mask}\n")
    for row in sorted(
        data["simpleir_runtime_requirement_roles"], key=lambda role: role["bit"]
    ):
        out.append(
            f"SIMPLEIR_RUNTIME_REQUIREMENT_{row['constant']}: int = 1 << {row['bit']}\n"
        )
    out.append("\n")
    out.append(
        "# Minimum execution requirements shared with target admission and source audits.\n"
    )
    out.append("SIMPLEIR_RUNTIME_KIND_REQUIREMENTS: dict[str, int] = {\n")
    for kind, bits in sorted(runtime_kind_requirement_masks(data).items()):
        out.append(f'    "{kind}": {bits},\n')
    out.append("}\n\n")
    out.append("SIMPLEIR_TARGET_RUNTIME_REQUIREMENTS: dict[str, int] = {\n")
    for target, bits in sorted(target_runtime_requirement_masks(data).items()):
        out.append(f'    "{target}": {bits},\n')
    out.append("}\n\n")
    out.append("SIMPLEIR_INTEGER_SEMANTICS: dict[str, str] = {\n")
    for kind, role in sorted(integer_semantics_by_kind(data).items()):
        out.append(f'    "{kind}": "{role}",\n')
    out.append("}\n\n")
    out.append("SIMPLEIR_RUNTIME_QUALIFIED_CALLABLE_SYMBOL: dict[str, str] = {\n")
    for row in sorted(
        data.get("simpleir_runtime_qualified_callable", []),
        key=lambda item: item["qualified"],
    ):
        out.append(f'    "{row["qualified"]}": "{row["symbol"]}",\n')
    out.append("}\n\n")

    out.append("SIMPLEIR_RUNTIME_SYMBOL_REQUIREMENTS: dict[str, int] = {\n")
    for symbol, bits in sorted(runtime_symbol_requirement_masks(data).items()):
        out.append(f'    "{symbol}": {bits},\n')
    out.append("}\n\n")
    out.append(
        "SIMPLEIR_RUNTIME_PROTECTED_ATTRIBUTE_REQUIREMENTS: dict[str, int] = {\n"
    )
    protected_bits = 0
    for attr, bits in sorted(
        runtime_callable_attribute_requirement_masks(data).items()
    ):
        out.append(f'    "{attr}": {bits},\n')
        protected_bits |= bits
    out.append("}\n\n")
    out.append(
        f"SIMPLEIR_RUNTIME_PROTECTED_ACQUISITION_REQUIREMENTS: int = {protected_bits}\n\n"
    )

    for effect, const_name in (
        ("pure", "FRONTEND_EFFECT_PURE_KINDS"),
        ("control", "FRONTEND_EFFECT_CONTROL_KINDS"),
    ):
        out.append(f"{const_name}: frozenset[FrontendOpKind] = frozenset(\n")
        out.append("    {\n")
        for kind in sorted(
            kind for kind, row_effect in effects.items() if row_effect == effect
        ):
            out.append(f'        "{kind}",\n')
        out.append("    }\n")
        out.append(")\n\n")
    return "".join(out)


_PY_HEADER = """\
# @generated by tools/gen_op_kinds.py from
# runtime/molt-ir/src/tir/op_kinds.toml. DO NOT EDIT.
#
# The canonical JSON wire "kind" spellings the frontend emitter (map_ops_to_json
# in serialization.py) must use, so the producer and the backend `kind_to_opcode`
# mapper share ONE spelling. Sourced from op_kinds.toml (the cross-component
# single source of truth, docs/design/foundation/25_op_kind_registry.md).
#
# `CANONICAL_KIND` maps every alias spelling to its canonical wire kind; the
# emitter routes its spelling through it so a `floordiv`/`floor_div`-style schism
# can never re-open. `tests/test_gen_op_kinds.py` pins this file in sync.
#
# This file ALSO carries the frontend's pre-serialization `op.kind` authorities
# (molt task #44, F2a), absorbed from hand-kept frontend structures:
#   CHECK_EXCEPTION_SKIP_KINDS — op.kinds after which emit() skips the auto
#                                CHECK_EXCEPTION, from [[frontend_check_exception_skip]].
#   BINOP_OP_KIND / AUGASSIGN_OP_KIND — ast.operator subclass __name__ -> the
#                                binary / augmented-assignment op.kind, from
#                                [[binary_op]] (EXHAUSTIVE over ast.operator).

from __future__ import annotations

from enum import StrEnum
from typing import Final, Literal

"""


def _render_py_kind_types(data: dict) -> str:
    out: list[str] = []
    for name, domain in (
        ("FrontendOpKind", registered_frontend_kinds(data)),
        ("WireOpKind", registered_python_wire_kinds(data)),
    ):
        out.append(f"{name} = Literal[\n")
        out.extend(f"    {kind!r},\n" for kind in sorted(domain))
        out.append("]\n\n")
    # Literal's str equality accepts unrelated strings. Named constants make
    # handwritten equality tests resolve a checked member instead of spelling
    # an unchecked string; they remain ordinary strings at runtime.
    for name, domain in (
        ("FrontendKinds", registered_frontend_kinds(data)),
        ("WireKinds", registered_python_wire_kinds(data)),
    ):
        out.append(f"class {name}:\n")
        for kind in sorted(domain):
            member = kind.upper() if name == "WireKinds" else kind
            out.append(f"    {member}: Final = {kind!r}\n")
        out.append("\n\n")
    out.append(
        "# Declared lowering spellings; never derive identity with str.lower().\n"
    )
    out.append("FRONTEND_WIRE_KIND: dict[FrontendOpKind, WireOpKind] = {\n")
    lowering: dict[str, str] = {}
    for wire in sorted(registered_python_wire_kinds(data)):
        for frontend in frontend_kinds_for_wire_kind(data, wire):
            lowering[frontend] = wire
    for row in data.get("kind", []):
        if row.get("group") == "gpu":
            for wire in (row["canonical"], *row.get("aliases", [])):
                lowering[wire] = wire
    for frontend, wire in sorted(lowering.items()):
        out.append(f"    {frontend!r}: {wire!r},\n")
    out.append("}\n\n")
    out.append("def frontend_wire_kind(kind: FrontendOpKind) -> WireOpKind:\n")
    out.append('    """Project a directly lowered operation through the registry."""\n')
    out.append("    return FRONTEND_WIRE_KIND[kind]\n\n\n")
    return "".join(out)


def render_py(data: dict) -> str:
    kinds = data.get("kind", [])
    out: list[str] = [
        _PY_HEADER,
        _render_py_kind_types(data),
    ]
    out.append("class ExceptionEdgeKind(StrEnum):\n")
    for row in data["exception_edge_kind"]:
        out.append(f"    {row['name'].upper()} = {row['wire']!r}\n")
    out.append("\n")
    out.append(
        _render_py_frozenset(
            "SIMPLEIR_REGISTERED_KINDS", sorted(registered_simpleir_kinds(data))
        )
    )
    out.append(
        _render_py_frozenset(
            "FRONTEND_REGISTERED_KINDS", sorted(registered_frontend_kinds(data))
        )
    )
    out.append("# Wire spellings backend_ir lowers before the Rust boundary.\n")
    out.append(
        _render_py_frozenset(
            "INTEGRATION_LOWERED_KINDS", sorted(integration_lowered_kinds(data))
        )
    )
    out.append("# Explicit frontend spellings replacing the uppercase wire default.\n")
    out.append(
        "FRONTEND_LOWERING_KINDS_BY_WIRE: dict[WireOpKind, tuple[FrontendOpKind, ...]] = {\n"
    )
    for wire in sorted(
        {row["wire_kind"] for row in data.get("frontend_lowering_kind", ())}
    ):
        out.append(f"    {wire!r}: {frontend_kinds_for_wire_kind(data, wire)!r},\n")
    out.append("}\n\n")
    out.append(
        _render_py_frozenset(
            "SIMPLEIR_STRUCTURAL_KINDS",
            [row["kind"] for row in data["simpleir_control_kind"] if row["structural"]],
        )
    )
    out.append(
        _render_py_frozenset(
            "FRONTEND_REPOLL_KINDS",
            [
                kind
                for row in data["simpleir_control_kind"]
                if row["repoll"]
                for kind in frontend_kinds_for_wire_kind(data, row["kind"])
            ],
        )
    )
    out.append("CANONICAL_KIND: dict[str, str] = {\n")
    for row in kinds:
        canon = row["canonical"]
        for spelling in [canon, *row.get("aliases", [])]:
            out.append(f'    "{spelling}": "{canon}",\n')
    out.append("}\n\n")

    # The set of canonical wire kinds (the emitter's allowed output vocabulary
    # for kinds that have a first-class mapper opcode).
    mapper_canon = [r["canonical"] for r in kinds if r.get("mapper_opcode") is not None]
    out.append("MAPPER_CANONICAL_KINDS: frozenset[str] = frozenset(\n")
    out.append("    {\n")
    for canon in mapper_canon:
        out.append(f'        "{canon}",\n')
    out.append("    }\n")
    out.append(")\n\n")

    # SimpleIR multi-result transport field roles. Frontend serializers and
    # Rust def/use consumers read the same generated authority.
    out.append(
        _render_py_frozenset(
            "SIMPLEIR_VAR_RESULT_KINDS",
            data.get("simpleir_var_result_kinds", []),
        )
    )
    out.append(
        _render_py_frozenset(
            "SIMPLEIR_VAR_DEFINITION_KINDS",
            data.get("simpleir_var_definition_kinds", []),
        )
    )
    out.append(
        _render_py_frozenset(
            "SIMPLEIR_VAR_METADATA_WHEN_ARGS_KINDS",
            data.get("simpleir_var_metadata_when_args_kinds", []),
        )
    )
    out.append(
        _render_py_frozenset(
            "SIMPLEIR_OUT_METADATA_KINDS",
            data.get("simpleir_out_metadata_kinds", []),
        )
    )
    out.append("SIMPLEIR_FIRST_TRAILING_RESULT_ARG: dict[WireOpKind, int] = {\n")
    for row in data.get("simpleir_trailing_arg_result", []):
        out.append(f'    "{row["kind"]}": {row["first_result_arg"]},\n')
    out.append("}\n\n")

    out.append("FRONTEND_FIRST_TRAILING_RESULT_ARG: dict[FrontendOpKind, int] = {\n")
    for row in data.get("simpleir_trailing_arg_result", []):
        for kind in frontend_kinds_for_wire_kind(data, row["kind"]):
            out.append(f'    "{kind}": {row["first_result_arg"]},\n')
    out.append("}\n\n")

    # -- frontend op.kind tables (F2a) --------------------------------------
    skip = data.get("frontend_check_exception_skip", [])
    out.append("# Frontend `op.kind`s after which emit() does NOT auto-insert a\n")
    out.append(
        "# CHECK_EXCEPTION (control-flow / structural kinds, plus the two may_throw\n"
    )
    out.append("# kinds whose exceptional edge is handled structurally — RAISE,\n")
    out.append(
        "# STATE_TRANSITION). NOT the complement of may_throw; see op_kinds.toml.\n"
    )
    out.append("CHECK_EXCEPTION_SKIP_KINDS: frozenset[FrontendOpKind] = frozenset(\n")
    out.append("    {\n")
    for row in skip:
        out.append(f'        "{row["kind"]}",\n')
    out.append("    }\n")
    out.append(")\n\n")

    out.append(_render_py_frontend_effect_sets(data))

    binary = data.get("binary_op", [])
    out.append(
        "# `ast.operator` subclass __name__ -> the binary-form frontend op.kind\n"
    )
    out.append(
        "# (visit_BinOp). EXHAUSTIVE over ast.operator (generation-time checked).\n"
    )
    out.append("BINOP_OP_KIND: dict[str, FrontendOpKind] = {\n")
    for row in binary:
        out.append(f'    "{row["ast_op"]}": "{row["binop_kind"]}",\n')
    out.append("}\n\n")

    out.append(
        "# `ast.operator` subclass __name__ -> the augmented-assignment op.kind\n"
    )
    out.append(
        "# (visit_AugAssign). The in-place kind routes through the in-place dunder\n"
    )
    out.append(
        "# (__iadd__/__ifloordiv__/...) before the binary fallback, matching CPython.\n"
    )
    out.append("AUGASSIGN_OP_KIND: dict[str, FrontendOpKind] = {\n")
    for row in binary:
        out.append(f'    "{row["ast_op"]}": "{row["augassign_kind"]}",\n')
    out.append("}\n\n\n")

    out.append(_render_py_binary_image_fact_sets(data))

    out.append("def validate_frontend_kind(kind: str, function_name: str) -> None:\n")
    out.append("    if kind not in FRONTEND_REGISTERED_KINDS:\n")
    out.append(
        '        raise ValueError(f"function {function_name!r}: unregistered frontend op kind {kind!r}")\n\n\n'
    )

    out.append(
        'def validate_serialized_kind(kind: str, function_name: str = "<direct>") -> None:\n'
    )
    out.append('    """Reject unregistered kinds and frontend semantic tokens.\n\n')
    out.append(
        "    Preserved wire operations retain their spelling and target-specific\n"
    )
    out.append(
        "    admission. This check never collapses local binding aliases or invents\n"
    )
    out.append('    a target support claim for a registered wire operation."""\n')
    out.append("    if kind in INTEGRATION_LOWERED_KINDS:\n")
    out.append("        return\n")
    out.append(
        "    if kind in FRONTEND_REGISTERED_KINDS and kind not in SIMPLEIR_REGISTERED_KINDS:\n"
    )
    out.append(
        '        raise ValueError(f"function {function_name!r}: frontend operation {kind!r} escaped serialization")\n'
    )
    out.append("    if kind not in SIMPLEIR_REGISTERED_KINDS:\n")
    out.append(
        '        raise ValueError(f"function {function_name!r}: unregistered SimpleIR op kind {kind!r}")\n\n\n'
    )

    out.append("def canonical_kind(kind: str) -> str:\n")
    out.append('    """Return the canonical wire spelling for *kind*.\n\n')
    out.append(
        "    Identity for any kind not in the registry (the overwhelming common\n"
    )
    out.append(
        "    case: the kind is already canonical). The registry only records the\n"
    )
    out.append('    alias collapses that exist today (e.g. the floordiv family)."""\n')
    out.append("    return CANONICAL_KIND.get(kind, kind)\n")

    return "".join(out)


__all__ = [
    name
    for name in globals()
    if name.startswith("_") and not name.startswith("__") or name == "render_py"
]
