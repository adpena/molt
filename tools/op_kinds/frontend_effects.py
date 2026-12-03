"""Frontend effect projections shared by frame publication and op emission."""

from __future__ import annotations

from .registration import frontend_kinds_for_wire_kind, registered_python_wire_kinds
from .validate import _frontend_effect_class_map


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


def frame_location_kinds(data: dict) -> tuple[set[str], set[str]]:
    """Kinds that cannot observe a new source site and kinds that lose it at a join."""
    effects = _frontend_effect_class_map(data)
    heap = _frontend_arbitrary_heap_map(data)
    skip_check = {row["kind"] for row in data["frontend_check_exception_skip"]}
    unobserved = {"line", "check_exception", "try_start", "try_end"}
    resets = set()
    for wire in registered_python_wire_kinds(data):
        names = frontend_kinds_for_wire_kind(data, wire)
        if any(effects.get(name) == "pure" for name in names):
            unobserved.add(wire)
        control = [name for name in names if effects.get(name) == "control"]
        if control and wire not in {"trace_exit", "check_exception"}:
            resets.add(wire)
        if wire not in {"ret", "ret_void"} and any(
            name in skip_check and heap.get(name) is False for name in control
        ):
            unobserved.add(wire)
    return unobserved, resets
