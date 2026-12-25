from __future__ import annotations

from molt.opcode_literal_payloads import LITERAL_PAYLOAD_KINDS as _LITERAL_PAYLOAD_KINDS

# Valid enum values and structural fact vocabularies for op_kinds.toml.
_EXACT_COPY_RESULT_TYPES = {
    "BigInt": "TirType::BigInt",
    "BoxedF64": "TirType::Box(Box::new(TirType::F64))",
}
_PURITY_VALUES = {"pure", "pure_may_throw", "impure"}
# What an allocation failure does (op_kinds.toml, [[opcode]] `allocation_failure`;
# verified-subset contract, "Allocation failure").
ALLOCATION_FAILURE_VALUES = {"none": "None", "fixed": "Fixed", "sized": "Sized"}
INTEGER_OPERAND_USE_RULES = {
    "always": "Always",
    "never": "Never",
    "unary_raw": "UnaryRaw",
    "binary_raw": "BinaryRaw",
    "binary_raw_dependent": "BinaryRawDependent",
    "unary_raw_result": "UnaryRawResult",
    "binary_raw_result": "BinaryRawResult",
    "exact_int_arithmetic": "ExactIntArithmetic",
}
# The container a fresh-container constructor builds (`fresh_container_rules`).
FRESH_CONTAINER_RULES = {"tuple": "Tuple", "dict": "Dict", "set": "Set"}


def opcode_raises(row: dict) -> bool:
    """Whether an [[opcode]] row's op may raise: any cause `may_throw` names,
    or a sized allocation's MemoryError. The one throw predicate every reader
    of the table uses (the Rust projection is `OpCode::definition().effects.nothrow`)."""
    return bool(row["may_throw"]) or row["allocation_failure"] == "sized"


_FRONTEND_EFFECT_VALUES = {"pure", "reads_heap", "writes_heap", "control"}
_RESULT_ARITY_VALUES = {"zero", "one", "two", "three", "variable"}
_SIMPLEIR_OP_VALUE_RULES = {
    "unconstrained": "Unconstrained",
    "nonnegative": "NonNegative",
}
# Only audited container builders and the legacy transport carrier have
# variable operand shapes. BuildDict carries alternating key/value operands.
_VARIABLE_OPERAND_ARITIES = {
    "BuildList": "variable",
    "BuildTuple": "variable",
    "BuildSet": "variable",
    "BuildDict": "variable_pairs",
    "Copy": "variable",
}
_OPERAND_INDEPENDENT_RESULT_TYPES = {
    "operand",
    "i64",
    "f64",
    "bool",
    "str",
    "none",
    "bytes",
    "dynbox",
    "list_dynbox",
    "dict_dynbox_dynbox",
    "set_dynbox",
}
_VARIABLE_RESULT_ARITY_OPCODES = {
    # Calls may be emitted for value-producing expressions or result-discarding
    # statements. The return-value fact is present only when TIR carries a result.
    "Call",
    "CallMethod",
    "CallLoadedMethod",
    "CallBuiltin",
    # A late-TIR runtime call has one result exactly when its RuntimeFn returns
    # a word (RuntimeFn::returns_word); the verifier checks that count.
    "CallRuntime",
    # A direct call binds what the guarded call it replaces bound.
    "DirectCall",
    # Exception checks can be pure control-transfer polls or produce an explicit
    # flag in older/diagnostic lanes.
    "CheckException",
    # Copy is also the legacy SimpleIR fallback carrier and may model zero,
    # one, or multi-result transport shapes until each spelling is promoted.
    "Copy",
    # Unpacking has one result per assignment target (including zero for
    # Python's empty target): the results are the arity. A starred unpack's
    # list is one result; the verifier checks its typed star fits.
    "UnpackSequence",
    "UnpackStar",
    # SCF ops model region-shaped dialect constructs whose result count is
    # determined by the region signature, not the opcode name alone.
    "ScfIf",
    "ScfFor",
    "ScfWhile",
    "ScfYield",
}

# Operand-ownership: the per-operand borrowed|consumed|refinement
# axis (design 27 §2.1). A uniform shorthand ("all_borrowed" / "all_consumed") or
# a per-position list of the leaf values. molt's "callee borrows all args" ABI
# (design 20 §1.2) makes "all_borrowed" the universal default; "consumed" is the
# rare op-frees-it case (the CallArgs builder, the C6 double-free class);
# "container_absorb" is the existing-container store boundary: the op
# borrows the operand while retaining its own container/storage reference, so the
# caller-owned producer ref still drops at the statement. These refinements are
# per-position only. A value outside this set is a hard error (a typo must never
# silently degrade to a borrow assumption, a consume assumption that double-frees,
# or a missing release-boundary fact).
_OPERAND_OWNERSHIP_LEAVES = {
    "borrowed",
    "consumed",
    "container_absorb",
}
_OPERAND_OWNERSHIP_UNIFORM = {"all_borrowed", "all_consumed"}

# Per-TERMINATOR operand-category leaves (design 27 §2.4, the ownership-moves-out
# axis). A `Terminator` is NOT an `OpCode` — its operand ownership is a distinct
# table — so it admits the `transferred` move-out leaf (a `Return` value / a
# branch-arg into a successor phi) and the `none` sentinel (a category with no
# operand on that variant). `borrowed` is the still-live-but-not-moved predicate
# (`CondBranch`/`Switch` discriminant). `consumed` is NOT meaningful for a
# terminator (nothing frees a terminator operand internally), so it is excluded.
_TERMINATOR_OWNERSHIP_LEAVES = {"borrowed", "transferred", "none"}
_RESULT_VALIDITY_VALUES = {"conditional_valid_only_on_edge"}

_GVN_VALUE_KEY_KINDS = {
    "int_payload": "IntPayload",
    "bool_payload": "BoolPayload",
    "none_singleton": "NoneSingleton",
    "float_payload": "FloatPayload",
    "text_payload": "TextPayload",
    "bytes_payload": "BytesPayload",
}
_BOXED_ALLOCATION_LAYOUT_RULES = {
    "raw_zeroed": "RawZeroed",
    "class_missing": "ClassMissing",
}
_TYPE_REFINE_ATTR_RESULT_TYPE_RULES = {
    "object_class_definition": "ObjectClassDefinition",
    "copy_original_kind": "CopyOriginalKind",
}
_TYPE_REFINE_OPERAND_TYPE_RULES = {
    "add": "Add",
    "mul": "Mul",
    "numeric_arithmetic": "NumericArithmetic",
    "true_division": "TrueDivision",
    "power": "Power",
    "unary_numeric": "UnaryNumeric",
    "bool_select": "BoolSelect",
    "integer_bitwise": "IntegerBitwise",
    "integer_shift": "IntegerShift",
    "integer_invert": "IntegerInvert",
    "build_tuple": "BuildTuple",
    "get_iter": "GetIter",
    "iter_next": "IterNext",
    "index": "Index",
    "copy": "Copy",
    "box_val": "BoxVal",
    "unbox_val": "UnboxVal",
}
# Semantic rule signatures (not opcode membership): every registered operation
# must declare a shape coherent with the operand rule consuming its facts.
_TYPE_REFINE_OPERAND_RULE_ARITIES = {
    "add": 2,
    "mul": 2,
    "numeric_arithmetic": 2,
    "true_division": 2,
    "power": 2,
    "unary_numeric": 1,
    "bool_select": 2,
    "integer_bitwise": 2,
    "integer_shift": 2,
    "integer_invert": 1,
    "build_tuple": "variable",
    "get_iter": 1,
    "iter_next": 1,
    "index": 2,
    "copy": "variable",
    "box_val": 1,
    "unbox_val": 1,
}
_SCCP_CONSTANT_SEED_RULES = {
    "int_payload": "IntPayload",
    "float_payload": "FloatPayload",
    "bool_payload": "BoolPayload",
    "str_attr": "StrAttr",
    "none_singleton": "NoneSingleton",
}
_SCCP_CONSTANT_EVAL_RULES = {
    "add": "Add",
    "sub": "Sub",
    "mul": "Mul",
    "div": "Div",
    "floordiv": "FloorDiv",
    "mod": "Mod",
    "pow": "Pow",
    "eq": "Eq",
    "ne": "Ne",
    "is": "Is",
    "is_not": "IsNot",
    "lt": "Lt",
    "le": "Le",
    "gt": "Gt",
    "ge": "Ge",
    "neg": "Neg",
    "not": "Not",
    "bool": "Bool",
    "build_tuple": "BuildTuple",
}
# The ops the late lowering stage of TIR expands, by the fast arms they take
# on inline-int and float words (HF-821).
_FAST_PATH_EXPANSION_RULES = {
    "numeric_add": "NumericAdd",
    "numeric_sub": "NumericSub",
    "numeric_mul": "NumericMul",
    "numeric_true_div": "NumericTrueDiv",
    "numeric_floor_div": "NumericFloorDiv",
    "numeric_mod": "NumericMod",
    "numeric_shift_left": "NumericShiftLeft",
    "numeric_shift_right": "NumericShiftRight",
    "numeric_bitwise": "NumericBitwise",
    "numeric_compare": "NumericCompare",
    "guarded_call": "GuardedCall",
    "truthiness": "Truthiness",
}
_VALUE_RANGE_TRANSFER_RULES = {
    "module_slot": "ModuleSlot",
    "add": "Add",
    "sub": "Sub",
    "mul": "Mul",
    "floordiv": "FloorDiv",
    "neg": "Neg",
    "bit_and": "BitAnd",
    "bit_or": "BitOr",
    "bit_xor": "BitXor",
    "mod": "Mod",
    "shr": "Shr",
    "shl": "Shl",
    "inline_int_payload": "InlineIntPayload",
    "unicode_code_point": "UnicodeCodePoint",
}
_VALUE_RANGE_CONST_FOLD_RULES = {
    "add": "Add",
    "sub": "Sub",
    "mul": "Mul",
    "shl": "Shl",
    "shr": "Shr",
    "bit_and": "BitAnd",
    "bit_or": "BitOr",
    "bit_xor": "BitXor",
}
_VALUE_RANGE_COND_NARROW_RULES = {
    "lt_upper_exclusive": "LtUpperExclusive",
    "le_upper_inclusive": "LeUpperInclusive",
}
_VALUE_RANGE_CONTAINER_LENGTH_RULES = {
    "fixed_literal": "FixedLiteral",
    "list_repeat": "ListRepeat",
    "len_call": "LenCall",
}
_RANGE_DEVIRT_ROLES = {
    "none": "None",
    "range_call_candidate": "RangeCallCandidate",
    "iterator_candidate": "IteratorCandidate",
    "next_unboxed_candidate": "NextUnboxedCandidate",
}
_REPR_RAW_I64_FULL_DEOPT_SEED_RULES = {
    "checked_result0": "CheckedResultZero",
    "const_int_not_inline_safe": "ConstIntNotInlineSafe",
    "exact_sum_of_inline_payloads": "ExactSumOfInlinePayloads",
    "raw_width_results": "RawWidthResults",
    "quotient_by_constant_divisor": "QuotientByConstantDivisor",
}
_COUNTED_LOOP_COMPARISON_ROLES = {
    "increasing_exclusive": "IncreasingExclusive",
    "increasing_inclusive": "IncreasingInclusive",
    "decreasing_exclusive": "DecreasingExclusive",
    "decreasing_inclusive": "DecreasingInclusive",
}
_MODULE_CONCURRENCY_MARKER_SOURCE_ROLES = {
    "none": "None",
    "module_name": "ModuleName",
    "thread_intrinsic_callee": "ThreadIntrinsicCallee",
}
_MODULE_SLOT_ACCESS_ROLES = {
    "none": "None",
    "keyed_attr": "KeyedAttr",
    "wildcard_module_dict": "WildcardModuleDict",
}
_TIR_VERIFY_ATTR_RULES = {
    "call_callee": "CallCallee",
    "call_method": "CallMethod",
    "method_load": "MethodLoad",
    "unpack_star": "UnpackStar",
}
_STRENGTH_REDUCTION_RULES = {
    "mul_by_two": "MulByTwo",
    "pow_square": "PowSquare",
    "power_two_floor_div": "PowerTwoFloorDiv",
    "power_two_mod": "PowerTwoMod",
}
_SCEV_EXPR_RULES = {
    "add": "Add",
    "sub": "Sub",
    "mul": "Mul",
}
_CHECKED_INT_LOOP_RULES = {
    "checked_add": "CheckedAdd",
    "checked_mul": "CheckedMul",
    "exact_sub": "ExactSub",
}
_CHECKED_DEMOTION_RULES = {
    "add": "Add",
    "mul": "Mul",
}
_WORD_OPERATIONS = {
    "test_int": "TestInt",
    "test_bool": "TestBool",
    "test_float": "TestFloat",
    "read_int": "ReadInt",
    "read_bool": "ReadBool",
    "read_float": "ReadFloat",
    "box_int": "BoxInt",
    "int_to_float": "IntToFloat",
    "float_sqrt": "FloatSqrt",
}
_RUNTIME_ARGUMENT_RULES = {
    "read_item": "ReadItem",
    "write_item": "WriteItem",
    "delete_item": "DeleteItem",
    "get_attr": "GetAttr",
    "set_attr": "SetAttr",
    "del_attr": "DelAttr",
    "unary": "Unary",
}
_METHOD_LOOKUP_RULES = {
    "own": "Own",
    "special": "Special",
    "zero_argument_super": "ZeroArgumentSuper",
}
_OPERATOR_SITE_METHODS = {
    "get_item": "GetItem",
}
# The special method each operator-site rule calls: the one spelling of the
# name, which the site record's image and the writer fact read.
_OPERATOR_SITE_METHOD_NAMES = {
    "get_item": "__getitem__",
}
_METHOD_PAIR_USES = {
    "pair": "Pair",
    "self_word": "SelfWord",
}
_EXCEPTION_REGION_NESTING_ROLES = {
    "none": "None",
    "enter": "Enter",
    "exit": "Exit",
}
_GENERATOR_FUSION_ITER_USE_ROLES = {
    "none": "None",
    "next_use": "NextUse",
    "exit_release": "ExitRelease",
}
_FUZZ_TIR_ATTR_PAYLOAD_RULES = {
    "none": "None",
    "i64_value": "I64Value",
    "f64_value": "F64Value",
    "bool_value": "BoolValue",
}
_FUZZ_TIR_OPCODE_ATTR_PAYLOAD_RULES = {
    "ConstInt": "i64_value",
    "ConstFloat": "f64_value",
    "ConstBool": "bool_value",
}
_CANONICALIZE_COMMUTATIVE_DOMAINS = {"numeric", "i64", "unboxed_scalar"}
_CANONICALIZE_BINARY_PREDICATES = {
    "lhs_int": "int",
    "rhs_int": "int",
    "lhs_bool": "bool",
    "rhs_bool": "bool",
    "same_operands": "none",
}
_CANONICALIZE_BINARY_TYPE_GUARDS = {"none", "lhs_i64", "rhs_i64"}
_CANONICALIZE_BINARY_ACTIONS = {
    "copy_lhs": "copy",
    "copy_rhs": "copy",
    "const_int": "int",
    "const_bool": "bool",
}
_SIMPLEIR_CONTROL_FACT_FIELDS = (
    "structural",
    "terminator",
    "suspend",
    "repoll",
    "block_leader",
    "block_ender",
    "conditional_branch",
    "pre_ssa_rewritten",
    "ssa_only",
)
_SIMPLEIR_RETURN_SHAPES = {"value", "void"}

# The flat classifier sets (mirroring the flat `matches!` arms in
# alias_analysis.rs). Kept distinct from the mapper's alias grouping because
# the classifier groups per-individual-kind, not per-OpCode-equivalence.
_CLASSIFIER_SETS = (
    "exception_check_kinds",
    "simpleir_pending_exception_raise_kinds",
    "simpleir_pending_exception_clear_kinds",
    "async_work_poll_kinds",
    "async_work_poll_marker_kinds",
    "classifier_owned_value",
    "classifier_exception_creation_ref",
    "classifier_owned_alias",
    "classifier_inert_marker",
    "classifier_transparent_alias",
    "classifier_no_heap_move",
    "classifier_binding_view",
    "classifier_python_value_forward",
)
_SIMPLEIR_INTEGER_SEMANTIC_FACT_SETS = (
    "simpleir_dynamic_add_semantics_kinds",
    "simpleir_dynamic_numeric_semantics_kinds",
    "simpleir_dynamic_true_div_semantics_kinds",
    "simpleir_dynamic_divmod_semantics_kinds",
    "simpleir_dynamic_power_semantics_kinds",
    "simpleir_dynamic_unary_numeric_semantics_kinds",
    "simpleir_integer_only_semantics_kinds",
    "simpleir_integer_literal_semantics_kinds",
    "simpleir_integer_producer_semantics_kinds",
)
_SIMPLEIR_RUNTIME_SEMANTIC_FACT_SETS = (
    "simpleir_runtime_neutral_semantics_kinds",
    "simpleir_execution_frame_semantics_kinds",
    "simpleir_frame_introspection_semantics_kinds",
    "simpleir_import_protocol_semantics_kinds",
    "simpleir_identity_semantics_kinds",
    "simpleir_tuple_semantics_kinds",
    "simpleir_exception_semantics_kinds",
    "simpleir_deterministic_lifetime_semantics_kinds",
    "simpleir_format_protocol_semantics_kinds",
    "simpleir_iterable_protocol_semantics_kinds",
    "simpleir_object_model_semantics_kinds",
    "simpleir_truthiness_semantics_kinds",
    "simpleir_comparison_semantics_kinds",
    "simpleir_fallible_protocol_semantics_kinds",
    "simpleir_async_runtime_semantics_kinds",
    "simpleir_pending_call_eval_breaker_semantics_kinds",
    "simpleir_unstructured_control_semantics_kinds",
    "simpleir_host_capability_semantics_kinds",
)
_SIMPLEIR_FIELD_ROLE_FACT_SETS = (
    "simpleir_out_metadata_kinds",
    "simpleir_var_definition_kinds",
    "simpleir_var_result_kinds",
    "simpleir_var_metadata_when_args_kinds",
    "simpleir_var_forbidden_kinds",
)
_SIMPLEIR_VERIFIER_CONTROL_FACT_FIELDS = (
    "verifier_label_definition",
    "verifier_label_reference",
    "verifier_loop_scoped",
    "verifier_phi",
)
_SIMPLEIR_CALL_TARGET_ROLES = {
    "internal_required",
    "external_or_runtime",
    "opaque",
}
# Roles of `simpleir_function_reference_roles` (HF-847 slice 1). The Rust
# projection is `FunctionReferenceRole`; an unlisted kind is `None`.
FUNCTION_REFERENCE_ROLES = {
    "required": "Required",
    "optional": "Optional",
    "published": "Published",
}
_PASS_DELTA_FACT_FIELDS = (
    ("pass_delta_box_opcodes", "box_op"),
    ("pass_delta_unbox_opcodes", "unbox_op"),
    ("pass_delta_generic_call_opcodes", "generic_call"),
    ("pass_delta_direct_call_opcodes", "direct_call"),
    ("pass_delta_method_call_opcodes", "method_call"),
    ("pass_delta_runtime_helper_call_opcodes", "runtime_helper_call"),
    ("pass_delta_rc_event_opcodes", "rc_event"),
    ("pass_delta_inc_ref_opcodes", "inc_ref"),
    ("pass_delta_dec_ref_opcodes", "dec_ref"),
    ("pass_delta_custody_end_opcodes", "custody_end"),
    ("pass_delta_exception_event_opcodes", "exception_event"),
    ("pass_delta_heap_alloc_opcodes", "heap_alloc"),
)
_OPCODE_FACT_SETS = (
    "final_tir_opcodes",
    "opcode_has_local_only_operands_opcodes",
    "alias_rc_barrier_opcodes",
    "alias_memory_inert_opcodes",
    "alias_typed_slot_load_opcodes",
    "alias_typed_slot_store_opcodes",
    "alias_read_only_access_opcodes",
    "alias_code_free_read_opcodes",
    "alias_transparent_copy_opcodes",
    "alias_region_copy_refinement_opcodes",
    "alias_region_container_element_opcodes",
    "alias_region_module_dict_opcodes",
    "alias_slot_direct_observer_opcodes",
    "alias_slot_typed_store_opcodes",
    "alias_slot_never_observer_opcodes",
    "escape_alloc_site_opcodes",
    "refcount_balance_inc_opcodes",
    "refcount_balance_dec_opcodes",
    "lowered_state_machine_body_opcodes",
    "resume_state_publisher_opcodes",
    "drop_insertion_return_deferral_barrier_opcodes",
    "generator_fusion_poll_required_yield_opcodes",
    "generator_fusion_poll_reject_opcodes",
    "state_machine_opcodes",
    "temporary_release_opcodes",
    "custody_end_opcodes",
    "async_work_poll_after_opcodes",
    "inliner_numeric_raw_lane_consumer_opcodes",
    "ownership_held_view_opcodes",
    "ownership_program_view_opcodes",
    "late_compiled_function_reference_opcodes",
    "exception_handling_opcodes",
    "exception_handler_region_opcodes",
    "structured_scf_marker_opcodes",
    "i64_zero_divisor_guard_opcodes",
    "i64_shift_count_guard_opcodes",
    "gvn_always_numberable_opcodes",
    "gvn_type_gated_numberable_opcodes",
    "proven_result_type_seed_opcodes",
    "exception_label_opcodes",
    "exception_transfer_edge_opcodes",
    *(key for key, _field in _PASS_DELTA_FACT_FIELDS),
)
_ALIAS_TRANSPARENT_ALIAS_ROLE_SETS = ("alias_transparent_copy_opcodes",)
_ALIAS_MEMORY_REGION_SETS = (
    "alias_typed_slot_load_opcodes",
    "alias_typed_slot_store_opcodes",
    "alias_region_copy_refinement_opcodes",
    "alias_region_container_element_opcodes",
    "alias_region_module_dict_opcodes",
    "alias_memory_inert_opcodes",
)
_ALIAS_SLOT_OBSERVATION_SETS = (
    "alias_slot_direct_observer_opcodes",
    "alias_slot_typed_store_opcodes",
    "alias_transparent_copy_opcodes",
    "alias_slot_never_observer_opcodes",
)
_REFCOUNT_BALANCE_ROLE_SETS = (
    "refcount_balance_inc_opcodes",
    "refcount_balance_dec_opcodes",
)
_GENERATOR_FUSION_POLL_ROLE_SETS = (
    "generator_fusion_poll_required_yield_opcodes",
    "generator_fusion_poll_reject_opcodes",
)
_GVN_NUMBERING_ROLE_SETS = (
    "gvn_always_numberable_opcodes",
    "gvn_type_gated_numberable_opcodes",
    "gvn_value_keyed_constant_opcodes",
)

__all__ = (
    "_ALIAS_MEMORY_REGION_SETS",
    "_ALIAS_SLOT_OBSERVATION_SETS",
    "_ALIAS_TRANSPARENT_ALIAS_ROLE_SETS",
    "_CANONICALIZE_BINARY_ACTIONS",
    "_CANONICALIZE_BINARY_PREDICATES",
    "_CANONICALIZE_BINARY_TYPE_GUARDS",
    "_CANONICALIZE_COMMUTATIVE_DOMAINS",
    "_CHECKED_DEMOTION_RULES",
    "_WORD_OPERATIONS",
    "_RUNTIME_ARGUMENT_RULES",
    "_METHOD_LOOKUP_RULES",
    "_METHOD_PAIR_USES",
    "_OPERATOR_SITE_METHODS",
    "_OPERATOR_SITE_METHOD_NAMES",
    "_CHECKED_INT_LOOP_RULES",
    "_CLASSIFIER_SETS",
    "_COUNTED_LOOP_COMPARISON_ROLES",
    "_EXCEPTION_REGION_NESTING_ROLES",
    "_FRONTEND_EFFECT_VALUES",
    "_FUZZ_TIR_ATTR_PAYLOAD_RULES",
    "_FUZZ_TIR_OPCODE_ATTR_PAYLOAD_RULES",
    "_GENERATOR_FUSION_ITER_USE_ROLES",
    "_GENERATOR_FUSION_POLL_ROLE_SETS",
    "_GVN_NUMBERING_ROLE_SETS",
    "_GVN_VALUE_KEY_KINDS",
    "_LITERAL_PAYLOAD_KINDS",
    "_MODULE_CONCURRENCY_MARKER_SOURCE_ROLES",
    "_MODULE_SLOT_ACCESS_ROLES",
    "_OPCODE_FACT_SETS",
    "_OPERAND_INDEPENDENT_RESULT_TYPES",
    "_OPERAND_OWNERSHIP_LEAVES",
    "_OPERAND_OWNERSHIP_UNIFORM",
    "_PASS_DELTA_FACT_FIELDS",
    "_PURITY_VALUES",
    "_RANGE_DEVIRT_ROLES",
    "_REFCOUNT_BALANCE_ROLE_SETS",
    "_REPR_RAW_I64_FULL_DEOPT_SEED_RULES",
    "_RESULT_ARITY_VALUES",
    "_RESULT_VALIDITY_VALUES",
    "_SCCP_CONSTANT_EVAL_RULES",
    "_SCCP_CONSTANT_SEED_RULES",
    "_SCEV_EXPR_RULES",
    "_SIMPLEIR_CONTROL_FACT_FIELDS",
    "_SIMPLEIR_INTEGER_SEMANTIC_FACT_SETS",
    "_SIMPLEIR_RUNTIME_SEMANTIC_FACT_SETS",
    "_SIMPLEIR_FIELD_ROLE_FACT_SETS",
    "_SIMPLEIR_VERIFIER_CONTROL_FACT_FIELDS",
    "_SIMPLEIR_CALL_TARGET_ROLES",
    "_STRENGTH_REDUCTION_RULES",
    "_TERMINATOR_OWNERSHIP_LEAVES",
    "_TIR_VERIFY_ATTR_RULES",
    "_BOXED_ALLOCATION_LAYOUT_RULES",
    "_TYPE_REFINE_ATTR_RESULT_TYPE_RULES",
    "_TYPE_REFINE_OPERAND_TYPE_RULES",
    "_TYPE_REFINE_OPERAND_RULE_ARITIES",
    "_VALUE_RANGE_COND_NARROW_RULES",
    "_VALUE_RANGE_CONST_FOLD_RULES",
    "_VALUE_RANGE_CONTAINER_LENGTH_RULES",
    "_VALUE_RANGE_TRANSFER_RULES",
    "_FAST_PATH_EXPANSION_RULES",
    "_VARIABLE_RESULT_ARITY_OPCODES",
    "_VARIABLE_OPERAND_ARITIES",
)
