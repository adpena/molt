"""Join op meaning to the existing runtime ABI; never restate a signature."""

from __future__ import annotations

import json

from .errors import OpKindTableError
from .registration import registered_simpleir_kinds
from .render_wire import variant
from .runtime_requirements import (
    runtime_kind_requirement_masks,
    target_runtime_requirement_masks,
)

REALIZATIONS = {
    "runtime": "Runtime",
    "unsupported": "Unsupported",
}


def runtime_call_rows(data: dict) -> list[dict]:
    rows = data.get("runtime_call", [])
    targets = tuple(
        profile["target"] for profile in data["simpleir_target_runtime_profiles"]
    )
    if not isinstance(rows, list):
        raise OpKindTableError("runtime_call must be an array of tables")
    seen: set[str] = set()
    kinds = registered_simpleir_kinds(data)
    requirement_masks = runtime_kind_requirement_masks(data)
    target_masks = target_runtime_requirement_masks(data)
    projected: set[str] = set()
    terminal_functions: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError("runtime_call row must be a table")
        kind = row.get("kind")
        if not isinstance(kind, str) or kind not in kinds or kind in seen:
            raise OpKindTableError(
                f"duplicate or unregistered runtime-call kind {kind!r}"
            )
        seen.add(kind)
        effect_key = "tir_opcode" if "tir_opcode" in row else "effects_from"
        if set(row) != {"kind", "function", effect_key, "exception_protocol", *targets}:
            raise OpKindTableError(
                f"runtime call {kind!r}: expected function and every target"
            )
        if not isinstance(row["function"], str) or not row["function"].startswith(
            "molt_"
        ):
            raise OpKindTableError(f"runtime call {kind!r}: invalid runtime function")
        if "tir_opcode" in row:
            if row["function"] in terminal_functions:
                raise OpKindTableError(
                    f"runtime call {kind!r}: multiple typed opcodes for one runtime entry"
                )
            terminal_functions.add(row["function"])
        if not isinstance(row[effect_key], str) or row[effect_key] not in {
            opcode["name"] for opcode in data["opcode"]
        }:
            raise OpKindTableError(f"runtime call {kind!r}: unknown effect authority")
        for spelling in runtime_call_wire_kinds(data, row):
            if spelling in projected:
                raise OpKindTableError(
                    f"runtime call {kind!r}: duplicate projected op {spelling!r}"
                )
            projected.add(spelling)
        if row["exception_protocol"] != "pending_exception":
            raise OpKindTableError(f"runtime call {kind!r}: unknown exception protocol")
        for target in targets:
            if not isinstance(row[target], str) or row[target] not in REALIZATIONS:
                raise OpKindTableError(
                    f"runtime call {kind!r}: unknown {target} realization"
                )
            # Legality has one authority: the target runtime profiles. A row
            # names a realization where its profile admits the operation, and
            # refuses only where that profile already refuses it.
            admitted = all(
                not requirement_masks.get(spelling, 0) & ~target_masks[target]
                for spelling in runtime_call_wire_kinds(data, row)
            )
            if admitted == (row[target] == "unsupported"):
                raise OpKindTableError(
                    f"runtime call {kind!r}: {target} legality disagrees with its runtime profile"
                )
    return sorted(rows, key=lambda row: row["kind"])


def runtime_call_wire_kinds(data: dict, row: dict) -> tuple[str, ...]:
    """Join the typed opcode's existing canonical wire projection, not an alias table."""
    result = [row["kind"]]
    if opcode := row.get("tir_opcode"):
        canonical = [
            entry["canonical"]
            for entry in data["kind"]
            if entry.get("mapper_opcode") == opcode
        ]
        if len(canonical) != 1:
            raise OpKindTableError(
                f"runtime call {row['kind']!r}: typed opcode requires one canonical projection"
            )
        if canonical[0] not in result:
            result.append(canonical[0])
    return tuple(result)


_BOXED_RETURNS = {
    "owned_object": "OwnedValue",
    "borrowed_object": "BorrowedValue",
    "poll_result": "PollValue",
    "void": "Void",
}


def _boxed_result(spec: dict) -> str:
    return "void" if spec["result"] == "void" else spec.get("ownership", "owned_object")


def _raw_attribute_targets(data: dict, abi: dict) -> str:
    from tools.wasm_abi_gen.manifest import wasm_val_type

    imports = {entry["name"]: entry for entry in abi["import"]}
    tails = {"LoadAttr": 1, "StoreAttr": 2}
    arms = []
    seen: set[str] = set()
    domain = registered_simpleir_kinds(data)
    for row in data["raw_attribute_targets"]:
        opcode = row["opcode"]
        name = row["function"]
        kinds = row["kinds"]
        if opcode not in tails or name not in imports:
            raise OpKindTableError(f"unknown raw attribute target {row!r}")
        entry = imports[name]
        signature = abi["static_type"][entry["type"]]
        if (
            signature["params"]
            != ["i64", wasm_val_type("ptr"), "i64"] + ["i64"] * tails[opcode]
            or signature["results"] != ["i64"]
            or entry.get("return_contract") != "owned_object"
        ):
            raise OpKindTableError(f"{name}: expected borrowed UTF-8 and owned result")
        if (
            not kinds
            or len(set(kinds)) != len(kinds)
            or not set(kinds) <= domain - seen
        ):
            raise OpKindTableError(f"duplicate or unregistered raw attribute {kinds!r}")
        seen.update(kinds)
        pattern = " | ".join(f"OpKind::{variant(kind)}" for kind in kinds)
        arms.append(
            f"{pattern} => Some((crate::tir::ops::OpCode::{opcode}, RuntimeFn::{variant(name)})),"
        )
    return (
        "impl OpKind { pub const fn raw_attribute_target(self) -> "
        "Option<(crate::tir::ops::OpCode, RuntimeFn)> { match self {"
        + "".join(arms)
        + "_ => None, } } }\n"
    )


def _word_helpers(data: dict, abi: dict) -> str:
    """Join wire hints to the same borrowed word contract used by the judge."""
    imports = {entry["name"]: entry for entry in abi["import"]}
    entries = []
    hints: set[str] = set()
    functions: set[str] = set()
    roles = {"bound_method": "BoundMethod", "direct": "Direct"}
    arms = []
    for op in data["opcode"]:
        methods = op.get("bound_builtin_methods", [])
        role = op.get("word_helper")
        if not methods and role is None:
            continue
        if (
            role not in roles
            or (role == "bound_method") != bool(methods)
            or op["operand_ownership"] != "all_borrowed"
        ):
            raise OpKindTableError(f"{op['name']}: invalid word helper role")
        arms.append(f"OpCode::{op['name']} => Some(WordHelper::{roles[role]}),")
        for row in methods:
            hint, name = row["hint"], row["function"]
            entry = imports.get(name)
            if (
                not isinstance(hint, str)
                or not hint
                or hint in hints
                or name in functions
                or entry is None
                or entry.get("return_contract") != "owned_object"
                or not entry.get("word_params")
                or any(word != "object" for word in entry["word_params"])
            ):
                raise OpKindTableError(f"invalid bound builtin method {row!r}")
            hints.add(hint)
            functions.add(name)
            entries.append(f"(RuntimeFn::{variant(name)}, {json.dumps(hint)}),")
    return (
        "use crate::tir::ops::OpCode;\n"
        "pub(crate) enum WordHelper { Direct, BoundMethod }\n"
        "impl OpCode { pub(crate) const fn word_helper(self) -> Option<WordHelper> { match self {"
        + "".join(arms)
        + "_ => None, } } }\n"
        "pub(crate) const BOUND_BUILTIN_METHODS: &[(RuntimeFn, &str)] = &["
        + "".join(entries)
        + "];\n"
    )


def render_runtime_calls(data: dict, abi: dict) -> str:
    # Import here: the ABI loader projects these same op rows into WASM.
    from tools.wasm_abi_gen.manifest import runtime_boxed_call_specs

    rows = runtime_call_rows(data)
    functions = {row["runtime_name"]: row for row in runtime_boxed_call_specs(abi)}
    for row in rows:
        if row["function"] not in functions:
            raise OpKindTableError(
                f"runtime call {row['kind']!r}: no boxed function ABI"
            )
    out = [
        "// @generated by tools/gen_op_kinds.py; DO NOT EDIT.\n",
        "// Op identity: tir/op_kinds.toml; function ABI: runtime/runtime_abi.toml.\n",
        "use crate::{OpKind, runtime_fn_generated::{RuntimeBoxedAbi, RuntimeBoxedReturn, RuntimeFn}, tir::target_info::TargetKind};\n",
        _raw_attribute_targets(data, abi),
        _word_helpers(data, abi),
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\npub enum RuntimeCall {\n",
        *(f"    {variant(row['kind'])},\n" for row in rows),
        "}\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub enum RuntimeCallRealization { Runtime, Unsupported }\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub enum RuntimeArgumentOwnership { Borrowed }\n",
        "#[derive(Clone, Copy, Debug, Eq, PartialEq)]\n",
        "pub enum RuntimeExceptionProtocol { PendingException }\n",
        "impl RuntimeCall {\n",
        "    pub const ALL: &'static [Self] = &[",
        ", ".join(f"Self::{variant(row['kind'])}" for row in rows),
        "];\n",
        "    pub const fn from_op(kind: OpKind) -> Option<Self> { match kind {\n",
        *(
            f"{' | '.join('OpKind::' + variant(kind) for kind in runtime_call_wire_kinds(data, row))} => Some(Self::{variant(row['kind'])}),\n"
            for row in rows
        ),
        "_ => None, } }\n",
        "    pub const fn from_opcode(opcode: crate::tir::ops::OpCode) -> Option<Self> { match opcode {\n",
        *(
            f"crate::tir::ops::OpCode::{row['tir_opcode']} => Some(Self::{variant(row['kind'])}),\n"
            for row in rows
            if "tir_opcode" in row
        ),
        "_ => None, } }\n",
        "    /// The source operation's semantic facts, used after terminal lowering.\n",
        "    pub const fn terminal_opcode(function: RuntimeFn) -> Option<crate::tir::ops::OpCode> { match function {\n",
        *(
            f"RuntimeFn::{variant(row['function'].removeprefix('molt_'))} => Some(crate::tir::ops::OpCode::{row['tir_opcode']}),\n"
            for row in rows
            if "tir_opcode" in row
        ),
        "_ => None, } }\n",
        "    pub const fn op_kinds(self) -> &'static [OpKind] { match self {\n",
        *(
            f"Self::{variant(row['kind'])} => &[{', '.join('OpKind::' + variant(kind) for kind in runtime_call_wire_kinds(data, row))}],\n"
            for row in rows
        ),
        "} }\n",
        "    pub const fn op(self) -> OpKind { match self {\n",
        *(
            f"Self::{variant(row['kind'])} => OpKind::{variant(row['kind'])},\n"
            for row in rows
        ),
        "} }\n",
        "    pub const fn function(self) -> RuntimeFn { match self {\n",
        *(
            f"Self::{variant(row['kind'])} => RuntimeFn::{variant(row['function'].removeprefix('molt_'))},\n"
            for row in rows
        ),
        "} }\n",
        "    /// The boxed call this op lowers to; every runtime-call row names a boxed function.\n",
        "    pub const fn boxed_abi(self) -> RuntimeBoxedAbi { match self {\n",
        *(
            f"Self::{variant(row['kind'])} => RuntimeBoxedAbi {{ function: RuntimeFn::{variant(row['function'].removeprefix('molt_'))}, result: RuntimeBoxedReturn::{_BOXED_RETURNS[_boxed_result(functions[row['function']])]} }},\n"
            for row in rows
        ),
        "} }\n",
        "    /// Explicit references to the canonical effect matrix, never inert Copy.\n",
        "    pub const fn effect_opcode(self) -> crate::tir::ops::OpCode {\n",
        "        use crate::tir::ops::OpCode;\n",
        "        match self {\n",
        *(
            f"Self::{variant(row['kind'])} => OpCode::{row.get('tir_opcode', row.get('effects_from'))},\n"
            for row in rows
        ),
        "        }\n    }\n",
        "    pub fn effects(self) -> crate::tir::op_kinds_generated::OpcodeEffects {\n",
        "        self.effect_opcode().definition().effects\n    }\n",
        "    pub const fn exception_protocol(self) -> RuntimeExceptionProtocol { match self {\n",
        *(
            f"Self::{variant(row['kind'])} => RuntimeExceptionProtocol::PendingException,\n"
            for row in rows
        ),
        "    } }\n",
        "    /// Boxed entrypoints borrow operands; the result ABI owns its refinement.\n",
        "    pub fn argument_ownership(self, index: usize) -> RuntimeArgumentOwnership {\n",
        "        assert!(index < self.boxed_abi().arity());\n",
        "        RuntimeArgumentOwnership::Borrowed\n    }\n",
        "    pub const fn realization(self, target: TargetKind) -> RuntimeCallRealization {\n",
        "        match (self, target) {\n",
    ]
    for row in rows:
        for profile in data["simpleir_target_runtime_profiles"]:
            out.append(
                f"(Self::{variant(row['kind'])}, TargetKind::{profile['rust_variant']}) => RuntimeCallRealization::{REALIZATIONS[row[profile['target']]]},\n"
            )
    out += [
        "} }\n",
        "    /// Whether the generic entrypoint realizes every staged call on `target`.\n",
        "    /// Backends that lower only that realization assert it at compile time.\n",
        "    pub const fn all_runtime_realized(target: TargetKind) -> bool {\n",
        "        let mut index = 0;\n",
        "        while index < Self::ALL.len() {\n",
        "            if !matches!(Self::ALL[index].realization(target), RuntimeCallRealization::Runtime) {\n",
        "                return false;\n",
        "            }\n",
        "            index += 1;\n",
        "        }\n",
        "        true\n",
        "    }\n",
        "}\n",
    ]
    out += [
        "/// Exhaustive staged-op pattern, shared with backend admission.\n",
        "#[macro_export]\nmacro_rules! runtime_call_op_kinds { () => { ",
        " | ".join(
            f"$crate::OpKind::{variant(kind)}"
            for row in rows
            for kind in runtime_call_wire_kinds(data, row)
        ),
        " }; }\n",
        "/// Typed calls that terminal TIR must replace with CallRuntime.\n",
        "#[macro_export]\nmacro_rules! terminal_runtime_call_opcodes { () => { ",
        " | ".join(
            f"$crate::tir::ops::OpCode::{row['tir_opcode']}"
            for row in rows
            if "tir_opcode" in row
        ),
        " }; }\n",
    ]
    return "".join(out)
