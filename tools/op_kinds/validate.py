from __future__ import annotations

import re
from pathlib import Path

try:
    import tomllib  # Python 3.11+
except ModuleNotFoundError:  # pragma: no cover - fallback for <3.11
    import tomli as tomllib  # type: ignore[no-redef]

from tools.correspondence_sources import parse_rust_enum_variants

from .paths import TABLE, tir_path
from .schema import (
    ALLOCATION_FAILURE_VALUES,
    FRESH_CONTAINER_RULES,
    opcode_raises,
    FUNCTION_REFERENCE_ROLES,
    _SIMPLEIR_OP_VALUE_RULES,
    _BOXED_ALLOCATION_LAYOUT_RULES,
    _ALIAS_MEMORY_REGION_SETS,
    _ALIAS_SLOT_OBSERVATION_SETS,
    _ALIAS_TRANSPARENT_ALIAS_ROLE_SETS,
    _CANONICALIZE_BINARY_ACTIONS,
    _CANONICALIZE_BINARY_PREDICATES,
    _CANONICALIZE_BINARY_TYPE_GUARDS,
    _CANONICALIZE_COMMUTATIVE_DOMAINS,
    _CHECKED_DEMOTION_RULES,
    _METHOD_LOOKUP_RULES,
    _METHOD_PAIR_USES,
    _CHECKED_INT_LOOP_RULES,
    _CLASSIFIER_SETS,
    _COUNTED_LOOP_COMPARISON_ROLES,
    _EXACT_COPY_RESULT_TYPES,
    _EXCEPTION_REGION_NESTING_ROLES,
    _FUZZ_TIR_ATTR_PAYLOAD_RULES,
    _FUZZ_TIR_OPCODE_ATTR_PAYLOAD_RULES,
    _GENERATOR_FUSION_ITER_USE_ROLES,
    _GENERATOR_FUSION_POLL_ROLE_SETS,
    _GVN_NUMBERING_ROLE_SETS,
    _GVN_VALUE_KEY_KINDS,
    _LITERAL_PAYLOAD_KINDS,
    _MODULE_CONCURRENCY_MARKER_SOURCE_ROLES,
    _MODULE_SLOT_ACCESS_ROLES,
    _OPCODE_FACT_SETS,
    _OPERAND_INDEPENDENT_RESULT_TYPES,
    _OPERAND_OWNERSHIP_LEAVES,
    _OPERAND_OWNERSHIP_UNIFORM,
    _PURITY_VALUES,
    _RANGE_DEVIRT_ROLES,
    _REFCOUNT_BALANCE_ROLE_SETS,
    _REPR_RAW_I64_FULL_DEOPT_SEED_RULES,
    _RESULT_ARITY_VALUES,
    _RESULT_VALIDITY_VALUES,
    _SCCP_CONSTANT_EVAL_RULES,
    _SCCP_CONSTANT_SEED_RULES,
    _SCEV_EXPR_RULES,
    _SIMPLEIR_CALL_TARGET_ROLES,
    _SIMPLEIR_CONTROL_FACT_FIELDS,
    _SIMPLEIR_FIELD_ROLE_FACT_SETS,
    _SIMPLEIR_INTEGER_SEMANTIC_FACT_SETS,
    _SIMPLEIR_RETURN_SHAPES,
    _SIMPLEIR_RUNTIME_SEMANTIC_FACT_SETS,
    _SIMPLEIR_VERIFIER_CONTROL_FACT_FIELDS,
    _SSA_S_VALUE_ATTR_KEYS,
    _STRENGTH_REDUCTION_RULES,
    _TERMINATOR_OWNERSHIP_LEAVES,
    _TIR_VERIFY_ATTR_RULES,
    _TYPE_REFINE_ATTR_RESULT_TYPE_RULES,
    _TYPE_REFINE_OPERAND_TYPE_RULES,
    _TYPE_REFINE_OPERAND_RULE_ARITIES,
    _VALUE_RANGE_COND_NARROW_RULES,
    _VALUE_RANGE_CONST_FOLD_RULES,
    _VALUE_RANGE_CONTAINER_LENGTH_RULES,
    _VALUE_RANGE_TRANSFER_RULES,
    _FAST_PATH_EXPANSION_RULES,
    _VARIABLE_RESULT_ARITY_OPCODES,
    _VARIABLE_OPERAND_ARITIES,
    _VECTORIZE_BODY_ACTIONS,
    _VECTOR_REDUCTION_RULES,
)

from .errors import OpKindTableError
from .registration import validate_registration
from .frontend_validate import (
    _frontend_effect_class_map,  # noqa: F401 - generator facade export
    _frontend_effect_from_opcode,  # noqa: F401 - generator facade export
    _simpleir_registered_runtime_kinds,
    _validate_frontend_tables,
)


def load_table(table_path: Path = TABLE) -> dict:
    """Load and structurally validate ``op_kinds.toml``.

    Validation is fail-loud: a malformed/ambiguous table must never render a
    silently-degraded generated file.
    """
    if not table_path.exists():
        raise OpKindTableError(f"op-kind table missing: {table_path}")
    data = tomllib.loads(table_path.read_text(encoding="utf-8"))
    domains = data.get("comparison_scalar_domains")
    if not isinstance(domains, list) or not domains:
        raise OpKindTableError("comparison_scalar_domains must be a nonempty list")
    seen_domains: set[str] = set()
    seen_scalar_types: dict[str, set[str]] = {
        "tir_types": set(),
    }
    for domain in domains:
        name = domain.get("name")
        if not isinstance(name, str) or not name or name in seen_domains:
            raise OpKindTableError(
                "comparison scalar domain name missing or duplicated"
            )
        seen_domains.add(name)
        if not isinstance(domain.get("ordering"), bool):
            raise OpKindTableError(
                f"comparison scalar domain {name}: ordering must be bool"
            )
        for key, seen in seen_scalar_types.items():
            values = domain.get(key)
            if not isinstance(values, list) or not values:
                raise OpKindTableError(
                    f"comparison scalar domain {name}: {key} must be nonempty"
                )
            for value in values:
                if not isinstance(value, str) or not value or value in seen:
                    raise OpKindTableError(
                        f"comparison scalar domain {name}: duplicate/invalid {key}"
                    )
                seen.add(value)
    opcodes = data.get("opcode", [])
    if not opcodes:
        raise OpKindTableError("table has no [[opcode]] rows")
    seen_opcodes: set[str] = set()
    opcodes_by_name: dict[str, dict] = {}
    for row in opcodes:
        name = row.get("name")
        if not isinstance(name, str) or not name:
            raise OpKindTableError(f"[[opcode]] row missing 'name': {row}")
        if name in seen_opcodes:
            raise OpKindTableError(f"duplicate [[opcode]] name: {name}")
        seen_opcodes.add(name)
        opcodes_by_name[name] = row
        if not isinstance(row.get("may_throw"), bool):
            raise OpKindTableError(f"opcode {name}: 'may_throw' must be a bool")
        if not isinstance(row.get("side_effecting"), bool):
            raise OpKindTableError(f"opcode {name}: 'side_effecting' must be a bool")
        allocation_failure = row.get("allocation_failure")
        if allocation_failure not in ALLOCATION_FAILURE_VALUES:
            raise OpKindTableError(
                f"opcode {name}: 'allocation_failure' must be one of "
                f"{sorted(ALLOCATION_FAILURE_VALUES)}, got {allocation_failure!r}"
            )
        # A sized allocation raises MemoryError, so the op raises.
        if allocation_failure == "sized" and not row["may_throw"]:
            raise OpKindTableError(
                f"opcode {name}: allocation_failure = 'sized' raises MemoryError, "
                "so it requires may_throw = true"
            )
        purity = row.get("purity")
        if purity not in _PURITY_VALUES:
            raise OpKindTableError(
                f"opcode {name}: 'purity' must be one of {sorted(_PURITY_VALUES)}, "
                f"got {purity!r}"
            )
        arbitrary_heap = row.get("may_access_arbitrary_heap", purity == "impure")
        if not isinstance(arbitrary_heap, bool):
            raise OpKindTableError(
                f"opcode {name}: 'may_access_arbitrary_heap' must be a bool"
            )
        if purity != "impure" and arbitrary_heap:
            raise OpKindTableError(
                f"opcode {name}: exact pure effects cannot access arbitrary heap memory"
            )
        may_call = row.get("may_call_python")
        if type(may_call) is not bool:
            raise OpKindTableError(f"opcode {name}: 'may_call_python' must be a bool")
        if may_call and (purity != "impure" or not arbitrary_heap):
            raise OpKindTableError(
                f"opcode {name}: Python callbacks require impure arbitrary-heap effects"
            )
        result_arity = row.get("result_arity")
        if result_arity not in _RESULT_ARITY_VALUES:
            raise OpKindTableError(
                f"opcode {name}: 'result_arity' must be one of "
                f"{sorted(_RESULT_ARITY_VALUES)}, got {result_arity!r}"
            )
        if result_arity == "variable" and name not in _VARIABLE_RESULT_ARITY_OPCODES:
            raise OpKindTableError(
                f"opcode {name}: result_arity = 'variable' is reserved for "
                "audited context-dependent opcodes; use a fixed arity or add "
                "the opcode to _VARIABLE_RESULT_ARITY_OPCODES with a rationale"
            )
        discardable = row.get("result_may_be_discarded", False)
        if type(discardable) is not bool or (discardable and result_arity != "one"):
            raise OpKindTableError(
                f"opcode {name}: result_may_be_discarded must be a bool and "
                "can only admit a discarded binding for result_arity = 'one'"
            )
        if "operand_independent_result_type" in row:
            raise OpKindTableError(
                f"opcode {name}: use result-indexed operand_independent_result_types"
            )
        operand_arity = row.get("operand_arity")
        if "operand_arity" in row and not (
            (type(operand_arity) is int and operand_arity >= 0)
            or (
                isinstance(operand_arity, str)
                and operand_arity == _VARIABLE_OPERAND_ARITIES.get(name)
            )
        ):
            raise OpKindTableError(
                f"opcode {name}: operand_arity must be a nonnegative integer "
                "or its audited variable shape"
            )
        if (
            name in _VARIABLE_OPERAND_ARITIES
            and operand_arity != _VARIABLE_OPERAND_ARITIES[name]
        ):
            raise OpKindTableError(
                f"opcode {name}: operand_arity must retain its audited variable shape"
            )
        if (
            any(
                key in row
                for key in (
                    "operand_independent_result_types",
                    "exact_scalar_result_type",
                    "predicate_semantics",
                )
            )
            or any(
                item.get("opcode") == name
                for item in data.get("type_refine_operand_type_rules", [])
            )
        ) and "operand_arity" not in row:
            raise OpKindTableError(
                f"opcode {name}: result/operator semantics require operand_arity"
            )
        for item in data.get("type_refine_operand_type_rules", []):
            if item.get("opcode") == name:
                signature = _TYPE_REFINE_OPERAND_RULE_ARITIES.get(item.get("rule"))
                if signature is not None and operand_arity != signature:
                    raise OpKindTableError(
                        f"opcode {name}: operand_arity does not match operation rule signature"
                    )
        result_types = row.get("operand_independent_result_types")
        if result_types is not None:
            if (
                not isinstance(result_types, list)
                or not result_types
                or any(
                    not isinstance(ty, str)
                    or ty not in _OPERAND_INDEPENDENT_RESULT_TYPES
                    for ty in result_types
                )
            ):
                raise OpKindTableError(
                    f"opcode {name}: operand_independent_result_types must be a nonempty array "
                    f"of {sorted(_OPERAND_INDEPENDENT_RESULT_TYPES)}"
                )
            expected_arity = {"zero": 0, "one": 1, "two": 2, "three": 3}.get(
                result_arity
            )
            if expected_arity != len(result_types):
                raise OpKindTableError(
                    f"opcode {name}: operand_independent_result_types must match fixed result_arity"
                )
        result_type = (
            result_types[0]
            if result_types is not None and len(result_types) == 1
            else None
        )
        immediate_test = row.get("proves_immediate_on_true", False)
        if type(immediate_test) is not bool or (
            immediate_test and (operand_arity != 1 or result_types != ["bool"])
        ):
            raise OpKindTableError(
                f"opcode {name}: proves_immediate_on_true requires one operand and one bool result"
            )
        comparison = row.get("predicate_semantics")
        exact_scalar = row.get("exact_scalar_result_type")
        if exact_scalar is not None and (
            exact_scalar not in seen_scalar_types["tir_types"]
            or result_arity != "one"
            or comparison is not None
        ):
            raise OpKindTableError(f"opcode {name}: invalid exact_scalar_result_type")
        if comparison is not None:
            if comparison not in {"equality", "ordering", "truth", "containment"}:
                raise OpKindTableError(f"opcode {name}: invalid predicate_semantics")
            if operand_arity != (1 if comparison == "truth" else 2):
                raise OpKindTableError(
                    f"opcode {name}: predicate operand_arity does not match its category"
                )
            if (
                result_type
                != ("bool" if comparison in {"truth", "containment"} else None)
                or result_arity != "one"
                or not opcode_raises(row)
                or not row["side_effecting"]
                or purity != "impure"
            ):
                raise OpKindTableError(
                    f"opcode {name}: predicate requires its declared result contract "
                    "and conservative throwing, side-effecting coarse effects"
                )
        # Cross-axis invariant: the `purity` class and `may_throw` bit are two
        # views of the same throw property and MUST agree. `OpEffects::PURE` has
        # `nothrow = true`, so a `pure` opcode cannot also be `may_throw`; a
        # `pure_may_throw` opcode is precisely the throwing-but-deterministic
        # class (`Div`/`FloorDiv`/`Mod`/`Pow`/`Shl`/`Shr`), so it MUST be
        # `may_throw`. `impure` is unconstrained (a call both throws and mutates).
        # This is the structural kill for the drift that classified `Pow` as
        # `pure_may_throw` yet `may_throw = false` (and `Shl`/`Shr` as fully
        # `pure`), which let DCE silently drop a dead `1 << -1` / `0 ** -1`.
        if purity == "pure" and row["may_throw"]:
            raise OpKindTableError(
                f"opcode {name}: purity 'pure' requires may_throw = false "
                "(a pure op is nothrow); use purity 'pure_may_throw' if it raises"
            )
        if purity == "pure_may_throw" and not row["may_throw"]:
            raise OpKindTableError(
                f"opcode {name}: purity 'pure_may_throw' requires may_throw = true "
                "(it raises for some inputs); use purity 'pure' if it never raises"
            )
        # Operand ownership is MANDATORY and explicit on every opcode (mirroring
        # the may_throw/side_effecting/purity exhaustive-classification
        # discipline): a new OpCode cannot render until it states whether each
        # operand is borrowed or consumed. Fail-loud — no silent borrow default.
        _validate_operand_ownership(name, row.get("operand_ownership"))
        if not isinstance(row.get("result_absorbs_operands"), bool):
            raise OpKindTableError(
                f"opcode {name}: 'result_absorbs_operands' must be a bool"
            )
        wire_kind = row.get("wire_kind")
        if wire_kind is not None:
            # An opcode the lift selects from another opcode's wire kind (a
            # planned allocation is an `object_new_bound` with a proven plan)
            # names that kind: it is the op's wire identity and lowering.
            mappers = {
                kind["canonical"]: kind.get("mapper_opcode")
                for kind in data.get("kind", [])
            }
            if not isinstance(wire_kind, str) or mappers.get(wire_kind) in (None, name):
                raise OpKindTableError(
                    f"opcode {name}: 'wire_kind' must name a [[kind]] another opcode maps"
                )
        selected_owner = row.get("result_mints_owned_selected_operand", False)
        if not isinstance(selected_owner, bool):
            raise OpKindTableError(
                f"opcode {name}: 'result_mints_owned_selected_operand' must be a bool"
            )
        if selected_owner and row["result_absorbs_operands"]:
            raise OpKindTableError(
                f"opcode {name}: selected-alias ownership and result absorption "
                "are mutually exclusive result-side ownership facts"
            )

    if "classifier_fresh_value" in data or "classifier_fresh_value_prefixes" in data:
        raise OpKindTableError(
            "fresh-value ownership keys are retired; use exact classifier_owned_value rows"
        )

    if "classifier_owned_value_prefixes" in data:
        raise OpKindTableError(
            "classifier_owned_value_prefixes is retired; declare exact canonical result ownership"
        )

    for key in _CLASSIFIER_SETS:
        members = data.get(key, [])
        if not isinstance(members, list) or not all(
            isinstance(x, str) for x in members
        ):
            raise OpKindTableError(f"{key} must be a list of strings")
        if len(set(members)) != len(members):
            raise OpKindTableError(f"{key} has duplicate members")

    # Result custody is a partition. Binding views and exception-creation
    # refinements intentionally overlap their parent class; pure-move identity
    # is independent, but cannot coexist with an owned or inert result class.
    custody_members: dict[str, str] = {}
    for key in (
        "classifier_owned_value",
        "classifier_owned_alias",
        "classifier_inert_marker",
        "classifier_transparent_alias",
    ):
        for member in data.get(key, []):
            prior = custody_members.setdefault(member, key)
            if prior != key:
                raise OpKindTableError(
                    f"Copy result custody {member!r} appears in both {prior} and {key}"
                )
    for member in data.get("classifier_no_heap_move", []):
        bucket = custody_members.get(member)
        if bucket not in (None, "classifier_transparent_alias"):
            raise OpKindTableError(
                f"Copy result custody {member!r} in {bucket} contradicts no-heap-move"
            )

    integer_semantic_members: dict[str, str] = {}
    for key in _SIMPLEIR_INTEGER_SEMANTIC_FACT_SETS:
        members = data.get(key, [])
        if not isinstance(members, list) or not all(
            isinstance(member, str) and member for member in members
        ):
            raise OpKindTableError(f"{key} must be a list of non-empty strings")
        if len(set(members)) != len(members):
            raise OpKindTableError(f"{key} has duplicate members")
        for member in members:
            prior = integer_semantic_members.setdefault(member, key)
            if prior != key:
                raise OpKindTableError(
                    f"SimpleIR integer semantic kind {member!r} appears in both "
                    f"{prior} and {key}"
                )

    for key in _SIMPLEIR_RUNTIME_SEMANTIC_FACT_SETS:
        members = data.get(key, [])
        if not isinstance(members, list) or not all(
            isinstance(member, str) and member for member in members
        ):
            raise OpKindTableError(f"{key} must be a list of non-empty strings")
        if len(set(members)) != len(members):
            raise OpKindTableError(f"{key} has duplicate members")

    requirement_storage_bits = data.get("simpleir_runtime_requirement_mask_bits")
    if requirement_storage_bits not in {8, 16, 32}:
        raise OpKindTableError(
            "simpleir_runtime_requirement_mask_bits must be one of 8, 16, or 32"
        )
    requirement_roles = data.get("simpleir_runtime_requirement_roles", [])
    if (
        not isinstance(requirement_roles, list)
        or not requirement_roles
        or not all(
            isinstance(row, dict)
            and isinstance(row.get("table"), str)
            and row["table"]
            and isinstance(row.get("constant"), str)
            and row["constant"]
            and isinstance(row.get("bit"), int)
            and not isinstance(row["bit"], bool)
            and isinstance(row.get("reason"), str)
            and row["reason"]
            for row in requirement_roles
        )
    ):
        raise OpKindTableError(
            "simpleir_runtime_requirement_roles requires table, constant, bit, and reason rows"
        )
    if len({row["table"] for row in requirement_roles}) != len(requirement_roles):
        raise OpKindTableError(
            "simpleir_runtime_requirement_roles has duplicate tables"
        )
    if len({row["constant"] for row in requirement_roles}) != len(requirement_roles):
        raise OpKindTableError(
            "simpleir_runtime_requirement_roles has duplicate constants"
        )
    if len({row["bit"] for row in requirement_roles}) != len(requirement_roles):
        raise OpKindTableError("simpleir_runtime_requirement_roles has duplicate bits")
    if len(requirement_roles) > requirement_storage_bits:
        raise OpKindTableError(
            "simpleir_runtime_requirement_roles exceeds "
            f"u{requirement_storage_bits} storage width"
        )
    for row in requirement_roles:
        runtime_symbols = row.get("runtime_symbols", [])
        if not isinstance(runtime_symbols, list) or not all(
            isinstance(symbol, str) and re.fullmatch(r"molt_[a-z0-9_]+", symbol)
            for symbol in runtime_symbols
        ):
            raise OpKindTableError(
                "runtime_symbols must use exact canonical molt_* spellings"
            )
        if len(set(runtime_symbols)) != len(runtime_symbols):
            raise OpKindTableError("runtime_symbols has duplicate members")
        if set(row) - {"runtime_symbols"} != {"table", "constant", "bit", "reason"}:
            raise OpKindTableError(
                "runtime requirement role rows require table, constant, bit, and reason with optional runtime_symbols"
            )
        if not 0 <= row["bit"] < requirement_storage_bits:
            raise OpKindTableError(
                "runtime requirement bit must fit the generated storage width"
            )
        if re.fullmatch(r"[A-Z][A-Z0-9_]*", row["constant"]) is None:
            raise OpKindTableError(
                "runtime requirement constants must be canonical uppercase identifiers"
            )
        table = data.get(row["table"])
        if not isinstance(table, list) or not all(
            isinstance(kind, str) for kind in table
        ):
            raise OpKindTableError(
                f"runtime requirement role references missing/non-string list {row['table']}"
            )
    if "FRAME_INTROSPECTION" not in {row["constant"] for row in requirement_roles}:
        raise OpKindTableError("runtime requirement roles must own FRAME_INTROSPECTION")

    requirement_constants = {row["constant"] for row in requirement_roles}
    target_profiles = data.get("simpleir_target_runtime_profiles", [])
    expected_targets = {"native", "llvm", "mlir"}
    if not isinstance(target_profiles, list):
        raise OpKindTableError(
            "simpleir_target_runtime_profiles must be an array of tables"
        )
    seen_targets: set[str] = set()
    seen_rust_variants: set[str] = set()
    for profile in target_profiles:
        if not isinstance(profile, dict) or set(profile) != {
            "target",
            "rust_variant",
            "supported",
        }:
            raise OpKindTableError(
                "simpleir_target_runtime_profiles rows require target, rust_variant, and supported"
            )
        target = profile.get("target")
        rust_variant = profile.get("rust_variant")
        supported = profile.get("supported")
        if not isinstance(target, str) or target not in expected_targets:
            raise OpKindTableError(f"unknown target runtime profile {target!r}")
        if target in seen_targets:
            raise OpKindTableError(f"duplicate target runtime profile {target!r}")
        seen_targets.add(target)
        if (
            not isinstance(rust_variant, str)
            or re.fullmatch(r"[A-Z][A-Za-z0-9]*", rust_variant) is None
        ):
            raise OpKindTableError(
                f"target runtime profile {target!r} has invalid Rust variant {rust_variant!r}"
            )
        if rust_variant in seen_rust_variants:
            raise OpKindTableError(f"duplicate target Rust variant {rust_variant!r}")
        seen_rust_variants.add(rust_variant)
        if not isinstance(supported, list) or not all(
            isinstance(constant, str) for constant in supported
        ):
            raise OpKindTableError(
                f"target runtime profile {target!r} supported must be a string list"
            )
        if len(set(supported)) != len(supported):
            raise OpKindTableError(
                f"target runtime profile {target!r} has duplicate requirements"
            )
        if unknown := set(supported) - requirement_constants:
            raise OpKindTableError(
                f"target runtime profile {target!r} has unknown requirements {sorted(unknown)}"
            )
    if seen_targets != expected_targets:
        raise OpKindTableError(
            "target runtime profiles must cover exactly "
            f"{sorted(expected_targets)}, got {sorted(seen_targets)}"
        )

    qualified_callables = data.get("simpleir_runtime_qualified_callable", [])
    if not isinstance(qualified_callables, list) or not all(
        isinstance(row, dict)
        and set(row) == {"qualified", "symbol"}
        and isinstance(row.get("qualified"), str)
        and row["qualified"]
        and isinstance(row.get("symbol"), str)
        and row["symbol"]
        for row in qualified_callables
    ):
        raise OpKindTableError(
            "simpleir_runtime_qualified_callable rows require non-empty qualified and symbol strings"
        )
    qualified_names = [row["qualified"] for row in qualified_callables]
    if len(set(qualified_names)) != len(qualified_names):
        raise OpKindTableError(
            "simpleir_runtime_qualified_callable has duplicate qualified names"
        )
    for qualified in qualified_names:
        if (
            qualified != qualified.strip()
            or re.fullmatch(r"[a-z_][a-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)+", qualified)
            is None
        ):
            raise OpKindTableError(
                "simpleir_runtime_qualified_callable must use canonical qualified callable names"
            )
    classified_symbols = {
        symbol
        for role in requirement_roles
        for symbol in role.get("runtime_symbols", [])
    }
    unknown_symbols = {
        row["symbol"] for row in qualified_callables
    } - classified_symbols
    if unknown_symbols:
        raise OpKindTableError(
            "simpleir_runtime_qualified_callable references unclassified runtime symbols: "
            + ", ".join(sorted(unknown_symbols))
        )

    protected_gateways = data.get("simpleir_runtime_protected_attribute_gateways", [])
    if (
        not isinstance(protected_gateways, list)
        or not protected_gateways
        or not all(
            isinstance(name, str)
            and re.fullmatch(r"__[a-z][a-z0-9_]*__", name) is not None
            for name in protected_gateways
        )
    ):
        raise OpKindTableError(
            "simpleir_runtime_protected_attribute_gateways must contain canonical dunder names"
        )
    if len(set(protected_gateways)) != len(protected_gateways):
        raise OpKindTableError(
            "simpleir_runtime_protected_attribute_gateways has duplicate names"
        )

    protected_gateway_callables = data.get(
        "simpleir_runtime_protected_gateway_callables", []
    )
    if (
        not isinstance(protected_gateway_callables, list)
        or not protected_gateway_callables
        or not all(
            isinstance(qualified, str)
            and re.fullmatch(
                r"[a-z_][a-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)+",
                qualified,
            )
            is not None
            for qualified in protected_gateway_callables
        )
    ):
        raise OpKindTableError(
            "simpleir_runtime_protected_gateway_callables must contain canonical qualified callable names"
        )
    if len(set(protected_gateway_callables)) != len(protected_gateway_callables):
        raise OpKindTableError(
            "simpleir_runtime_protected_gateway_callables has duplicate names"
        )

    requirement_carriers = data.get("simpleir_runtime_requirement_carrier_kinds", [])
    if (
        not isinstance(requirement_carriers, list)
        or not requirement_carriers
        or not all(isinstance(kind, str) and kind for kind in requirement_carriers)
    ):
        raise OpKindTableError(
            "simpleir_runtime_requirement_carrier_kinds must be a non-empty list of wire kinds"
        )
    if len(set(requirement_carriers)) != len(requirement_carriers):
        raise OpKindTableError(
            "simpleir_runtime_requirement_carrier_kinds has duplicate members"
        )

    runtime_symbol_carriers = data.get("simpleir_runtime_symbol_carrier_kinds", [])
    if (
        not isinstance(runtime_symbol_carriers, list)
        or not runtime_symbol_carriers
        or not all(isinstance(kind, str) and kind for kind in runtime_symbol_carriers)
    ):
        raise OpKindTableError(
            "simpleir_runtime_symbol_carrier_kinds must be a non-empty list of wire kinds"
        )
    if len(set(runtime_symbol_carriers)) != len(runtime_symbol_carriers):
        raise OpKindTableError(
            "simpleir_runtime_symbol_carrier_kinds has duplicate members"
        )

    class_definition_carriers = data.get("simpleir_class_definition_carrier_kinds", [])
    if (
        not isinstance(class_definition_carriers, list)
        or not class_definition_carriers
        or not all(isinstance(kind, str) and kind for kind in class_definition_carriers)
    ):
        raise OpKindTableError(
            "simpleir_class_definition_carrier_kinds must be a non-empty list of wire kinds"
        )
    if len(set(class_definition_carriers)) != len(class_definition_carriers):
        raise OpKindTableError(
            "simpleir_class_definition_carrier_kinds has duplicate members"
        )

    function_reference_kinds = data.get("simpleir_function_reference_s_value_kinds", [])
    if not isinstance(function_reference_kinds, list) or not all(
        isinstance(kind, str) and kind for kind in function_reference_kinds
    ):
        raise OpKindTableError(
            "simpleir_function_reference_s_value_kinds must be a list of non-empty strings"
        )
    if len(set(function_reference_kinds)) != len(function_reference_kinds):
        raise OpKindTableError(
            "simpleir_function_reference_s_value_kinds has duplicate members"
        )

    reference_roles = data.get("simpleir_function_reference_roles")
    if not isinstance(reference_roles, list) or not reference_roles:
        raise OpKindTableError(
            "simpleir_function_reference_roles must be a non-empty list of rows"
        )
    seen_reference_kinds: set[str] = set()
    for row in reference_roles:
        if (
            not isinstance(row, dict)
            or set(row) != {"kind", "role"}
            or not isinstance(row["kind"], str)
            or not re.fullmatch(r"[a-z][a-z0-9_]*", row["kind"])
            or row["role"] not in FUNCTION_REFERENCE_ROLES
        ):
            raise OpKindTableError(
                "simpleir_function_reference_roles rows require kind and a role in "
                f"{sorted(FUNCTION_REFERENCE_ROLES)}: {row!r}"
            )
        if row["kind"] in seen_reference_kinds:
            raise OpKindTableError(
                f"simpleir_function_reference_roles names {row['kind']} twice"
            )
        seen_reference_kinds.add(row["kind"])

    _validate_simpleir_field_roles(data)

    trailing_result_kinds: set[str] = set()
    for row in data.get("simpleir_trailing_arg_result", []):
        if set(row) != {"kind", "first_result_arg"}:
            raise OpKindTableError(
                "[[simpleir_trailing_arg_result]] rows require exactly kind and first_result_arg"
            )
        kind = row["kind"]
        first = row["first_result_arg"]
        if not isinstance(kind, str) or not kind:
            raise OpKindTableError("SimpleIR trailing-result kind must be non-empty")
        if not isinstance(first, int) or first < 0:
            raise OpKindTableError(
                f"SimpleIR trailing-result {kind}: first_result_arg must be non-negative"
            )
        if kind in trailing_result_kinds:
            raise OpKindTableError(f"duplicate SimpleIR trailing-result kind: {kind}")
        trailing_result_kinds.add(kind)

    _validate_simpleir_control_kinds(data)
    _validate_simpleir_op_shapes(data)
    _validate_literal_payload_facts(data, seen_opcodes)
    _validate_fuzz_tir_opcode_shapes(data, opcodes_by_name)
    _validate_canonicalize_facts(data, seen_opcodes)
    for key in _OPCODE_FACT_SETS:
        _validate_opcode_fact_set(data, key, seen_opcodes)
    callback_free_releases = sorted(
        name
        for name in data.get("temporary_release_opcodes", [])
        if not opcodes_by_name[name]["may_call_python"]
    )
    if callback_free_releases:
        raise OpKindTableError(
            "temporary_release_opcodes classifies a callback cause; members must "
            f"have may_call_python = true: {callback_free_releases}"
        )
    _validate_opcode_rule_rows(
        data,
        "boxed_allocation_layout_rules",
        seen_opcodes,
        _BOXED_ALLOCATION_LAYOUT_RULES,
        "boxed allocation layout rule",
    )
    _validate_opcode_rule_rows(
        data,
        "fresh_container_rules",
        seen_opcodes,
        FRESH_CONTAINER_RULES,
        "fresh container rule",
    )
    _validate_gvn_always_numberable_facts(data, opcodes_by_name)
    _validate_gvn_value_keyed_constant_facts(data, opcodes_by_name)
    _validate_gvn_numberable_attr_key_facts(data, opcodes_by_name)
    _validate_opcode_rule_rows(
        data,
        "type_refine_attr_result_type_rules",
        seen_opcodes,
        _TYPE_REFINE_ATTR_RESULT_TYPE_RULES,
        "type-refine attr result-type rule",
    )
    _validate_opcode_rule_rows(
        data,
        "type_refine_operand_type_rules",
        seen_opcodes,
        _TYPE_REFINE_OPERAND_TYPE_RULES,
        "type-refine operand type rule",
    )
    _validate_opcode_rule_rows(
        data,
        "sccp_constant_seed_rules",
        seen_opcodes,
        _SCCP_CONSTANT_SEED_RULES,
        "SCCP constant seed rule",
    )
    _validate_opcode_rule_rows(
        data,
        "sccp_constant_eval_rules",
        seen_opcodes,
        _SCCP_CONSTANT_EVAL_RULES,
        "SCCP constant eval rule",
    )
    _validate_negated_predicates(data, opcodes)
    _validate_opcode_rule_rows(
        data,
        "value_range_transfer_rules",
        seen_opcodes,
        _VALUE_RANGE_TRANSFER_RULES,
        "value-range transfer rule",
    )
    _validate_opcode_rule_rows(
        data,
        "fast_path_expansion_rules",
        seen_opcodes,
        _FAST_PATH_EXPANSION_RULES,
        "fast-path expansion rule",
    )
    _validate_opcode_rule_rows(
        data,
        "value_range_const_fold_rules",
        seen_opcodes,
        _VALUE_RANGE_CONST_FOLD_RULES,
        "value-range const-fold rule",
    )
    _validate_opcode_rule_rows(
        data,
        "value_range_cond_narrow_rules",
        seen_opcodes,
        _VALUE_RANGE_COND_NARROW_RULES,
        "value-range conditional-narrow rule",
    )
    _validate_opcode_rule_rows(
        data,
        "value_range_container_length_rules",
        seen_opcodes,
        _VALUE_RANGE_CONTAINER_LENGTH_RULES,
        "value-range container-length rule",
    )
    _validate_range_devirt_roles(data, seen_opcodes)
    _validate_generator_fusion_iter_use_roles(data, seen_opcodes)
    _validate_vectorize_opcode_facts(data, seen_opcodes)
    _validate_opcode_rule_rows(
        data,
        "repr_raw_i64_full_deopt_seed_rules",
        seen_opcodes,
        _REPR_RAW_I64_FULL_DEOPT_SEED_RULES,
        "raw-i64 full-deopt seed rule",
    )
    _validate_counted_loop_comparison_roles(data, seen_opcodes)
    _validate_module_concurrency_marker_source_roles(data, seen_opcodes)
    _validate_module_slot_access_roles(data, seen_opcodes)
    _validate_opcode_rule_rows(
        data,
        "tir_verify_attr_rules",
        seen_opcodes,
        _TIR_VERIFY_ATTR_RULES,
        "TIR verifier attr rule",
    )
    _validate_opcode_rule_rows(
        data,
        "strength_reduction_rules",
        seen_opcodes,
        _STRENGTH_REDUCTION_RULES,
        "strength-reduction rule",
    )
    _validate_opcode_rule_rows(
        data,
        "scev_expr_rules",
        seen_opcodes,
        _SCEV_EXPR_RULES,
        "SCEV expression rule",
    )
    _validate_opcode_rule_rows(
        data,
        "checked_int_loop_rules",
        seen_opcodes,
        _CHECKED_INT_LOOP_RULES,
        "checked int loop rule",
    )
    _validate_opcode_rule_rows(
        data,
        "checked_demotion_rules",
        seen_opcodes,
        _CHECKED_DEMOTION_RULES,
        "checked demotion rule",
    )
    _validate_opcode_rule_rows(
        data,
        "method_lookup_rules",
        seen_opcodes,
        _METHOD_LOOKUP_RULES,
        "method lookup rule",
    )
    _validate_opcode_rule_rows(
        data,
        "method_pair_uses",
        seen_opcodes,
        _METHOD_PAIR_USES,
        "method pair use",
    )
    _validate_exception_region_nesting_roles(data, seen_opcodes)
    _validate_pass_delta_opcode_facts(data)
    _validate_disjoint_opcode_role_sets(
        data, _ALIAS_TRANSPARENT_ALIAS_ROLE_SETS, "alias transparent-alias role"
    )
    _validate_disjoint_opcode_role_sets(
        data, _REFCOUNT_BALANCE_ROLE_SETS, "refcount balance role"
    )
    _validate_disjoint_opcode_role_sets(
        data, _GENERATOR_FUSION_POLL_ROLE_SETS, "generator-fusion poll role"
    )
    _validate_disjoint_opcode_role_sets(
        data, _GVN_NUMBERING_ROLE_SETS, "GVN numbering role"
    )
    _validate_alias_memory_region_sets(data)
    _validate_alias_slot_observation_sets(data)

    kinds = data.get("kind", [])
    # Every mapper spelling (canonical or alias) must be globally unique within
    # the mapper — a kind string maps to exactly one OpCode; two rows owning it
    # is the exact drift this registry kills.
    owner: dict[str, str] = {}
    mapper_opcode_by_spelling: dict[str, str] = {}
    seen_canon: set[str] = set()
    backend_services: dict[str, str] = {}
    for row in kinds:
        canon = row.get("canonical")
        if not isinstance(canon, str) or not canon:
            raise OpKindTableError(f"[[kind]] row missing 'canonical': {row}")
        if canon in seen_canon:
            raise OpKindTableError(f"duplicate canonical kind: {canon}")
        seen_canon.add(canon)
        aliases = row.get("aliases", [])
        if not isinstance(aliases, list) or not all(
            isinstance(a, str) for a in aliases
        ):
            raise OpKindTableError(f"kind {canon}: 'aliases' must be a list of strings")
        target_roles = row.get("simpleir_call_target_roles", [])
        if not isinstance(target_roles, list) or not all(
            isinstance(target_role, dict) for target_role in target_roles
        ):
            raise OpKindTableError(
                f"kind {canon}: simpleir_call_target_roles must be an array of tables"
            )
        target_spellings: set[str] = set()
        for target_role in target_roles:
            if set(target_role) != {"spelling", "role"}:
                raise OpKindTableError(
                    f"kind {canon}: call target roles require spelling and role"
                )
            spelling = target_role["spelling"]
            role = target_role["role"]
            if spelling not in {canon, *aliases}:
                raise OpKindTableError(
                    f"kind {canon}: call target spelling {spelling!r} is not owned by the row"
                )
            if spelling in target_spellings:
                raise OpKindTableError(
                    f"kind {canon}: duplicate call target spelling {spelling!r}"
                )
            target_spellings.add(spelling)
            if role not in _SIMPLEIR_CALL_TARGET_ROLES:
                raise OpKindTableError(
                    f"kind {canon}: invalid call target role {role!r}"
                )
        if target_roles and target_spellings != {canon, *aliases}:
            raise OpKindTableError(
                f"kind {canon}: call target roles must classify every row spelling"
            )
        mapper = row.get("mapper_opcode")
        if not isinstance(mapper, str) or mapper not in seen_opcodes:
            raise OpKindTableError(
                f"kind {canon}: mapper_opcode {mapper!r} is not a known OpCode"
            )
        service = row.get("backend_service_symbol")
        if service is not None:
            if (
                not isinstance(service, str)
                or not service.startswith("molt_")
                or not service.isidentifier()
            ):
                raise OpKindTableError(
                    f"kind {canon}: backend_service_symbol requires an exact runtime symbol"
                )
            if service in backend_services:
                raise OpKindTableError(
                    f"kind {canon}: backend_service_symbol {service!r} already belongs to "
                    f"{backend_services[service]}"
                )
            backend_services[service] = canon
        for spelling in [canon, *aliases]:
            if spelling in owner:
                raise OpKindTableError(
                    f"mapper spelling {spelling!r} owned by both "
                    f"{owner[spelling]!r} and {canon!r}"
                )
            owner[spelling] = canon
            mapper_opcode_by_spelling[spelling] = mapper

    _validate_async_work_poll_after_kinds(data, mapper_opcode_by_spelling)
    callback_free = data.get("callback_free_copy_kinds")
    registered = set(mapper_opcode_by_spelling)
    for classifier in _CLASSIFIER_SETS:
        registered.update(data.get(classifier, []))
    if (
        not isinstance(callback_free, list)
        or any(
            not isinstance(kind, str) or kind not in registered
            for kind in callback_free
        )
        or len(set(callback_free)) != len(callback_free)
    ):
        raise OpKindTableError(
            "callback_free_copy_kinds requires unique registered spellings"
        )
    exact_copy_results = data.get("exact_scalar_result_copy_kinds")
    nothrow = data.get("nothrow_copy_kinds")
    if (
        not isinstance(nothrow, list)
        or any(
            not isinstance(kind, str)
            or kind not in registered
            or kind in mapper_opcode_by_spelling
            and mapper_opcode_by_spelling[kind] != "Copy"
            for kind in nothrow
        )
        or len(set(nothrow)) != len(nothrow)
    ):
        raise OpKindTableError(
            "nothrow_copy_kinds requires unique registered Copy-carrier spellings"
        )
    fresh = data.get("copy_kind_fresh_container")
    if not isinstance(fresh, dict) or any(
        kind not in registered
        or mapper_opcode_by_spelling.get(kind, "Copy") != "Copy"
        or container not in FRESH_CONTAINER_RULES
        for kind, container in fresh.items()
    ):
        raise OpKindTableError(
            "copy_kind_fresh_container maps registered Copy-carrier spellings to "
            f"one of {sorted(FRESH_CONTAINER_RULES)}"
        )
    copy_allocation = data.get("copy_kind_allocation_failure")
    if not isinstance(copy_allocation, dict) or any(
        kind not in registered
        or mapper_opcode_by_spelling.get(kind, "Copy") != "Copy"
        or failure not in ALLOCATION_FAILURE_VALUES
        for kind, failure in copy_allocation.items()
    ):
        raise OpKindTableError(
            "copy_kind_allocation_failure maps registered Copy-carrier spellings to "
            f"one of {sorted(ALLOCATION_FAILURE_VALUES)}"
        )
    # An unlisted carrier is "sized" and may raise MemoryError: a nothrow
    # carrier states why its allocations cannot raise.
    for kind in nothrow:
        if copy_allocation.get(kind, "sized") == "sized":
            raise OpKindTableError(
                f"nothrow_copy_kinds {kind}: a sized allocation raises MemoryError; "
                "list it in copy_kind_allocation_failure as 'none' or 'fixed'"
            )
    if not isinstance(exact_copy_results, dict) or any(
        kind not in registered
        or mapper_opcode_by_spelling.get(kind, "Copy") != "Copy"
        or kind not in data["classifier_owned_value"]
        or not isinstance(ty, str)
        or ty not in _EXACT_COPY_RESULT_TYPES
        for kind, ty in exact_copy_results.items()
    ):
        raise OpKindTableError(
            "exact_scalar_result_copy_kinds requires registered owned Copy results and supported boxed scalar types"
        )
    binding_release = data.get("binding_release_copy_kinds")
    if (
        not isinstance(binding_release, list)
        or any(
            not isinstance(kind, str) or kind not in registered or kind in callback_free
            for kind in binding_release
        )
        or len(set(binding_release)) != len(binding_release)
    ):
        raise OpKindTableError(
            "binding_release_copy_kinds requires unique registered spellings "
            "outside callback_free_copy_kinds"
        )
    _validate_ssa_attr_transport(data, seen_opcodes, mapper_opcode_by_spelling)
    # -- [[consuming_kind]] operand-ownership overrides per wire-kind spelling --
    # Each row names a wire-kind SPELLING (canonical OR alias of a [[kind]] row)
    # that consumes a specific operand. `owner` is exactly the set of valid
    # mapper spellings; a row naming an unknown spelling is a hard error (the
    # structural kill for a typo'd consume override silently doing nothing — the
    # very C6 double-free this column retires).
    _validate_binding_views(data)
    _validate_python_value_forwarding(data)
    _validate_consuming_kinds(data, owner)
    _validate_source_call_kinds(data, owner)
    _validate_absorbing_kinds(data, owner)
    _validate_absorbing_operand_kinds(data)
    _validate_result_finalizer_source_kinds(data)
    _validate_result_validity(data, seen_opcodes)
    _validate_explicit_release_operands(data, {row["name"]: row for row in opcodes})

    _validate_terminators(data)
    _validate_proofs(data)

    from .primitive_effects import comparison_warning_pairs

    comparison_warning_pairs(data)

    validate_registration(data)
    _validate_frontend_tables(data, opcodes)

    unknown_requirement_carriers = set(
        requirement_carriers
    ) - _simpleir_registered_runtime_kinds(data)
    if unknown_requirement_carriers:
        raise OpKindTableError(
            "simpleir_runtime_requirement_carrier_kinds references unknown frontend wire kinds: "
            + ", ".join(sorted(unknown_requirement_carriers))
        )
    unknown_runtime_symbol_carriers = set(
        runtime_symbol_carriers
    ) - _simpleir_registered_runtime_kinds(data)
    if unknown_runtime_symbol_carriers:
        raise OpKindTableError(
            "simpleir_runtime_symbol_carrier_kinds references unknown frontend wire kinds: "
            + ", ".join(sorted(unknown_runtime_symbol_carriers))
        )
    registered_wire_kinds = _simpleir_registered_runtime_kinds(data)
    for table in _CLASSIFIER_SETS:
        registered_wire_kinds.update(data.get(table, []))
    unknown_class_definition_carriers = (
        set(class_definition_carriers) - registered_wire_kinds
    )
    if unknown_class_definition_carriers:
        raise OpKindTableError(
            "simpleir_class_definition_carrier_kinds references unknown frontend wire kinds: "
            + ", ".join(sorted(unknown_class_definition_carriers))
        )

    from .runtime_calls import runtime_call_rows

    runtime_call_rows(data)
    return data


def _validate_literal_payload_facts(data: dict, opcodes: set[str]) -> None:
    rows = data.get("literal_payload_opcodes", [])
    if not isinstance(rows, list) or not rows:
        raise OpKindTableError(
            "literal_payload_opcodes must be a non-empty array of tables"
        )
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError("literal_payload_opcodes rows must be inline tables")
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(f"literal_payload_opcodes row missing opcode: {row}")
        if opcode not in opcodes:
            raise OpKindTableError(
                f"literal_payload_opcodes opcode {opcode!r} is not a known OpCode"
            )
        if opcode in seen:
            raise OpKindTableError(
                f"duplicate literal_payload_opcodes opcode: {opcode}"
            )
        seen.add(opcode)
        literal = row.get("literal")
        if literal not in _LITERAL_PAYLOAD_KINDS:
            raise OpKindTableError(
                f"literal_payload_opcodes {opcode}: literal must be one of "
                f"{sorted(_LITERAL_PAYLOAD_KINDS)}, got {literal!r}"
            )


def _validate_fuzz_tir_opcode_shapes(data: dict, opcodes: dict[str, dict]) -> None:
    rows = data.get("fuzz_tir_opcode_shapes", [])
    if not isinstance(rows, list) or not rows:
        raise OpKindTableError(
            "fuzz_tir_opcode_shapes must be a non-empty array of tables"
        )
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError("fuzz_tir_opcode_shapes rows must be inline tables")
        unknown = set(row) - {"opcode", "operands", "attr_payload"}
        if unknown:
            raise OpKindTableError(
                f"fuzz_tir_opcode_shapes row has unknown fields "
                f"{sorted(unknown)}: {row}"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(f"fuzz_tir_opcode_shapes row missing opcode: {row}")
        opcode_row = opcodes.get(opcode)
        if opcode_row is None:
            raise OpKindTableError(
                f"fuzz_tir_opcode_shapes opcode {opcode!r} is not a known OpCode"
            )
        if opcode in seen:
            raise OpKindTableError(f"duplicate fuzz_tir_opcode_shapes opcode: {opcode}")
        seen.add(opcode)
        operands = row.get("operands")
        if type(operands) is not int or operands < 0 or operands > 2:
            raise OpKindTableError(
                f"fuzz_tir_opcode_shapes {opcode}: operands must be an integer "
                f"in 0..=2, got {operands!r}"
            )
        if opcode_row.get("result_arity") not in {"zero", "one"}:
            raise OpKindTableError(
                f"fuzz_tir_opcode_shapes {opcode}: fuzz generator supports only "
                "fixed zero/one-result opcodes"
            )
        if (
            type(opcode_row.get("operand_arity")) is not int
            or operands != opcode_row["operand_arity"]
        ):
            raise OpKindTableError(
                f"fuzz_tir_opcode_shapes {opcode}: operands must match canonical fixed operand_arity"
            )
        attr_payload = row.get("attr_payload", "none")
        if attr_payload not in _FUZZ_TIR_ATTR_PAYLOAD_RULES:
            raise OpKindTableError(
                f"fuzz_tir_opcode_shapes {opcode}: attr_payload must be one of "
                f"{sorted(_FUZZ_TIR_ATTR_PAYLOAD_RULES)}, got {attr_payload!r}"
            )
        expected_attr_payload = _FUZZ_TIR_OPCODE_ATTR_PAYLOAD_RULES.get(opcode, "none")
        if attr_payload != expected_attr_payload:
            raise OpKindTableError(
                f"fuzz_tir_opcode_shapes {opcode}: attr_payload must be "
                f"{expected_attr_payload!r}, got {attr_payload!r}"
            )


def _validate_operand_ownership(name: str, value: object) -> None:
    """Validate explicit operand custody. Container absorption is per-position;
    a malformed classification must not silently become a borrow or a consume.
    """
    if value is None:
        raise OpKindTableError(
            f"opcode {name}: 'operand_ownership' is mandatory — classify every "
            'operand as borrowed|consumed (use "all_borrowed" for the common '
            "callee-borrows-args case; design 20 §1.2 / design 27 §2.1)"
        )
    if isinstance(value, str):
        if value not in _OPERAND_OWNERSHIP_UNIFORM:
            raise OpKindTableError(
                f"opcode {name}: 'operand_ownership' string must be one of "
                f"{sorted(_OPERAND_OWNERSHIP_UNIFORM)}, got {value!r} (or use a "
                "per-position list of borrowed|consumed)"
            )
        return
    if isinstance(value, list):
        if not value:
            raise OpKindTableError(
                f"opcode {name}: 'operand_ownership' list must be non-empty (use "
                'the "all_borrowed" shorthand for a uniform op)'
            )
        for i, leaf in enumerate(value):
            if leaf not in _OPERAND_OWNERSHIP_LEAVES:
                raise OpKindTableError(
                    f"opcode {name}: 'operand_ownership'[{i}] must be one of "
                    f"{sorted(_OPERAND_OWNERSHIP_LEAVES)}, got {leaf!r}"
                )
        return
    raise OpKindTableError(
        f"opcode {name}: 'operand_ownership' must be a string shorthand or a list, "
        f"got {type(value).__name__}"
    )


def _validate_canonicalize_facts(data: dict, opcodes: set[str]) -> None:
    """Validate opcode-level canonicalization facts.

    These rows replace backend-local opcode lists in canonicalize.rs. They must
    be explicit, duplicate-free, and opcode-backed so a typo cannot silently
    disable an algebraic rewrite or make a comparison swap one-way.
    """
    reorder_rows = data.get("canonicalize_commutative_reorder", [])
    if not isinstance(reorder_rows, list) or not reorder_rows:
        raise OpKindTableError(
            "canonicalize_commutative_reorder must be a non-empty array of tables"
        )
    seen_reorder: set[str] = set()
    for row in reorder_rows:
        if not isinstance(row, dict):
            raise OpKindTableError(
                "canonicalize_commutative_reorder rows must be inline tables"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(
                f"canonicalize_commutative_reorder row missing opcode: {row}"
            )
        if opcode not in opcodes:
            raise OpKindTableError(
                f"canonicalize_commutative_reorder opcode {opcode!r} is not a known OpCode"
            )
        if opcode in seen_reorder:
            raise OpKindTableError(
                f"duplicate canonicalize_commutative_reorder opcode: {opcode}"
            )
        seen_reorder.add(opcode)
        domain = row.get("domain")
        if domain not in _CANONICALIZE_COMMUTATIVE_DOMAINS:
            raise OpKindTableError(
                f"canonicalize_commutative_reorder {opcode}: domain must be one of "
                f"{sorted(_CANONICALIZE_COMMUTATIVE_DOMAINS)}, got {domain!r}"
            )

    swap_rows = data.get("canonicalize_swapped_comparison", [])
    if not isinstance(swap_rows, list) or not swap_rows:
        raise OpKindTableError(
            "canonicalize_swapped_comparison must be a non-empty array of tables"
        )
    swaps: dict[str, str] = {}
    for row in swap_rows:
        if not isinstance(row, dict):
            raise OpKindTableError(
                "canonicalize_swapped_comparison rows must be inline tables"
            )
        opcode = row.get("opcode")
        swapped = row.get("swapped")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(
                f"canonicalize_swapped_comparison row missing opcode: {row}"
            )
        if not isinstance(swapped, str) or not swapped:
            raise OpKindTableError(
                f"canonicalize_swapped_comparison {opcode}: swapped must name an OpCode"
            )
        if opcode not in opcodes:
            raise OpKindTableError(
                f"canonicalize_swapped_comparison opcode {opcode!r} is not a known OpCode"
            )
        if swapped not in opcodes:
            raise OpKindTableError(
                f"canonicalize_swapped_comparison {opcode}: swapped opcode "
                f"{swapped!r} is not a known OpCode"
            )
        if opcode == swapped:
            raise OpKindTableError(
                f"canonicalize_swapped_comparison {opcode}: swapped opcode must differ"
            )
        if opcode in swaps:
            raise OpKindTableError(
                f"duplicate canonicalize_swapped_comparison opcode: {opcode}"
            )
        swaps[opcode] = swapped

    for opcode, swapped in swaps.items():
        if swaps.get(swapped) != opcode:
            raise OpKindTableError(
                "canonicalize_swapped_comparison must be symmetric: "
                f"{opcode}->{swapped} but {swapped}->{swaps.get(swapped)!r}"
            )

    binary_rows = data.get("canonicalize_binary_rules", [])
    if not isinstance(binary_rows, list) or not binary_rows:
        raise OpKindTableError(
            "canonicalize_binary_rules must be a non-empty array of tables"
        )
    seen_binary_rules: set[tuple[object, ...]] = set()
    for row in binary_rows:
        if not isinstance(row, dict):
            raise OpKindTableError(
                "canonicalize_binary_rules rows must be inline tables"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(
                f"canonicalize_binary_rules row missing opcode: {row}"
            )
        if opcode not in opcodes:
            raise OpKindTableError(
                f"canonicalize_binary_rules opcode {opcode!r} is not a known OpCode"
            )

        predicate = row.get("predicate")
        value_kind = _CANONICALIZE_BINARY_PREDICATES.get(predicate)
        if value_kind is None:
            raise OpKindTableError(
                f"canonicalize_binary_rules {opcode}: predicate must be one of "
                f"{sorted(_CANONICALIZE_BINARY_PREDICATES)}, got {predicate!r}"
            )
        if value_kind == "int":
            value = row.get("value")
            if isinstance(value, bool) or not isinstance(value, int):
                raise OpKindTableError(
                    f"canonicalize_binary_rules {opcode}/{predicate}: value must "
                    f"be an int, got {value!r}"
                )
        elif value_kind == "bool":
            value = row.get("value")
            if not isinstance(value, bool):
                raise OpKindTableError(
                    f"canonicalize_binary_rules {opcode}/{predicate}: value must "
                    f"be a bool, got {value!r}"
                )
        elif "value" in row:
            raise OpKindTableError(
                f"canonicalize_binary_rules {opcode}/{predicate}: value is not used"
            )

        type_guard = row.get("type_guard")
        if type_guard not in _CANONICALIZE_BINARY_TYPE_GUARDS:
            raise OpKindTableError(
                f"canonicalize_binary_rules {opcode}: type_guard must be one of "
                f"{sorted(_CANONICALIZE_BINARY_TYPE_GUARDS)}, got {type_guard!r}"
            )

        action = row.get("action")
        result_kind = _CANONICALIZE_BINARY_ACTIONS.get(action)
        if result_kind is None:
            raise OpKindTableError(
                f"canonicalize_binary_rules {opcode}: action must be one of "
                f"{sorted(_CANONICALIZE_BINARY_ACTIONS)}, got {action!r}"
            )
        if result_kind == "int":
            result = row.get("result")
            if isinstance(result, bool) or not isinstance(result, int):
                raise OpKindTableError(
                    f"canonicalize_binary_rules {opcode}/{action}: result must "
                    f"be an int, got {result!r}"
                )
        elif result_kind == "bool":
            result = row.get("result")
            if not isinstance(result, bool):
                raise OpKindTableError(
                    f"canonicalize_binary_rules {opcode}/{action}: result must "
                    f"be a bool, got {result!r}"
                )
        elif "result" in row:
            raise OpKindTableError(
                f"canonicalize_binary_rules {opcode}/{action}: result is not used"
            )

        fingerprint = (
            opcode,
            predicate,
            row.get("value"),
            type_guard,
            action,
            row.get("result"),
        )
        if fingerprint in seen_binary_rules:
            raise OpKindTableError(
                f"duplicate canonicalize_binary_rules row for {opcode}/{predicate}"
            )
        seen_binary_rules.add(fingerprint)


def _validate_opcode_fact_set(data: dict, key: str, opcodes: set[str]) -> None:
    members = data.get(key, [])
    if not isinstance(members, list) or not all(isinstance(x, str) for x in members):
        raise OpKindTableError(f"{key} must be a list of opcode names")
    if len(set(members)) != len(members):
        raise OpKindTableError(f"{key} has duplicate opcodes")
    unknown = sorted(set(members) - opcodes)
    if unknown:
        raise OpKindTableError(f"{key} contains unknown OpCode names: {unknown}")


def _opcode_role_members(data: dict, key: str) -> list[str]:
    if key == "gvn_value_keyed_constant_opcodes":
        return [row["opcode"] for row in data.get(key, [])]
    return list(data.get(key, []))


def _validate_disjoint_opcode_role_sets(
    data: dict, role_sets: tuple[str, ...], label: str
) -> None:
    owners: dict[str, str] = {}
    for key in role_sets:
        for opcode in _opcode_role_members(data, key):
            if opcode in owners:
                raise OpKindTableError(
                    f"{label} opcode {opcode!r} appears in both "
                    f"{owners[opcode]} and {key}"
                )
            owners[opcode] = key


def _validate_gvn_always_numberable_facts(data: dict, opcodes: dict[str, dict]) -> None:
    for opcode in data.get("gvn_always_numberable_opcodes", []):
        row = opcodes[opcode]
        if opcode_raises(row) or row["side_effecting"] or row["purity"] != "pure":
            raise OpKindTableError(
                f"gvn_always_numberable_opcodes {opcode}: unconditional "
                "elimination requires pure, non-throwing effects"
            )


def _validate_gvn_value_keyed_constant_facts(
    data: dict, opcodes: dict[str, dict]
) -> None:
    rows = data.get("gvn_value_keyed_constant_opcodes", [])
    if not isinstance(rows, list) or not rows:
        raise OpKindTableError(
            "gvn_value_keyed_constant_opcodes must be a non-empty array of tables"
        )
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError(
                "gvn_value_keyed_constant_opcodes rows must be inline tables"
            )
        unknown = set(row) - {"opcode", "key", "attrs"}
        if unknown:
            raise OpKindTableError(
                "gvn_value_keyed_constant_opcodes row has unknown fields "
                f"{sorted(unknown)}: {row}"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(
                f"gvn_value_keyed_constant_opcodes row missing opcode: {row}"
            )
        opcode_row = opcodes.get(opcode)
        if opcode_row is None:
            raise OpKindTableError(
                f"gvn_value_keyed_constant_opcodes opcode {opcode!r} is not a known OpCode"
            )
        if opcode in seen:
            raise OpKindTableError(
                f"duplicate gvn_value_keyed_constant_opcodes opcode: {opcode}"
            )
        seen.add(opcode)
        # These keys number successful values; GVN preserves each constant
        # materialization and its exception edge instead of replacing it by Copy.
        if (
            opcode_row.get("purity") not in {"pure", "pure_may_throw"}
            or opcode_row.get("result_arity") != "one"
        ):
            raise OpKindTableError(
                f"gvn_value_keyed_constant_opcodes {opcode}: value-keyed constants "
                "must be deterministic single-result opcodes"
            )
        key = row.get("key")
        if key not in _GVN_VALUE_KEY_KINDS:
            raise OpKindTableError(
                f"gvn_value_keyed_constant_opcodes {opcode}: key must be one of "
                f"{sorted(_GVN_VALUE_KEY_KINDS)}"
            )
        attrs = row.get("attrs", [])
        if key == "none_singleton":
            if attrs not in ([], None):
                raise OpKindTableError(
                    f"gvn_value_keyed_constant_opcodes {opcode}: none_singleton "
                    "must not declare attrs"
                )
            continue
        if not isinstance(attrs, list) or not attrs:
            raise OpKindTableError(
                f"gvn_value_keyed_constant_opcodes {opcode}: key {key!r} "
                "requires a non-empty attrs list"
            )
        if not all(
            isinstance(attr, str) and re.fullmatch(r"[_a-z][a-z0-9_]*", attr)
            for attr in attrs
        ):
            raise OpKindTableError(
                f"gvn_value_keyed_constant_opcodes {opcode}: attrs must be "
                "attribute-name strings"
            )
        if len(set(attrs)) != len(attrs):
            raise OpKindTableError(
                f"gvn_value_keyed_constant_opcodes {opcode}: duplicate attrs"
            )


def _validate_gvn_numberable_attr_key_facts(
    data: dict, opcodes: dict[str, dict]
) -> None:
    rows = data.get("gvn_numberable_attr_key_opcodes", [])
    if not isinstance(rows, list):
        raise OpKindTableError(
            "gvn_numberable_attr_key_opcodes must be an array of tables"
        )
    numberable = set(data.get("gvn_always_numberable_opcodes", [])) | set(
        data.get("gvn_type_gated_numberable_opcodes", [])
    )
    constant_keyed = {
        row["opcode"]
        for row in data.get("gvn_value_keyed_constant_opcodes", [])
        if isinstance(row, dict) and isinstance(row.get("opcode"), str)
    }
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError(
                "gvn_numberable_attr_key_opcodes rows must be inline tables"
            )
        unknown = set(row) - {"opcode", "key", "attrs"}
        if unknown:
            raise OpKindTableError(
                "gvn_numberable_attr_key_opcodes row has unknown fields "
                f"{sorted(unknown)}: {row}"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(
                f"gvn_numberable_attr_key_opcodes row missing opcode: {row}"
            )
        opcode_row = opcodes.get(opcode)
        if opcode_row is None:
            raise OpKindTableError(
                f"gvn_numberable_attr_key_opcodes opcode {opcode!r} is not a known OpCode"
            )
        if opcode in seen:
            raise OpKindTableError(
                f"duplicate gvn_numberable_attr_key_opcodes opcode: {opcode}"
            )
        seen.add(opcode)
        if opcode in constant_keyed:
            raise OpKindTableError(
                f"gvn_numberable_attr_key_opcodes {opcode}: constants must use "
                "gvn_value_keyed_constant_opcodes"
            )
        if opcode not in numberable:
            raise OpKindTableError(
                f"gvn_numberable_attr_key_opcodes {opcode}: opcode must be in "
                "gvn_always_numberable_opcodes or gvn_type_gated_numberable_opcodes"
            )
        if opcode_row.get("result_arity") != "one":
            raise OpKindTableError(
                f"gvn_numberable_attr_key_opcodes {opcode}: opcode must be single-result"
            )
        key = row.get("key")
        if key not in _GVN_VALUE_KEY_KINDS or key == "none_singleton":
            raise OpKindTableError(
                f"gvn_numberable_attr_key_opcodes {opcode}: key must be one of "
                f"{sorted(k for k in _GVN_VALUE_KEY_KINDS if k != 'none_singleton')}"
            )
        attrs = row.get("attrs")
        if not isinstance(attrs, list) or not attrs:
            raise OpKindTableError(
                f"gvn_numberable_attr_key_opcodes {opcode}: key {key!r} "
                "requires a non-empty attrs list"
            )
        if not all(
            isinstance(attr, str) and re.fullmatch(r"[_a-z][a-z0-9_]*", attr)
            for attr in attrs
        ):
            raise OpKindTableError(
                f"gvn_numberable_attr_key_opcodes {opcode}: attrs must be "
                "attribute-name strings"
            )
        if len(set(attrs)) != len(attrs):
            raise OpKindTableError(
                f"gvn_numberable_attr_key_opcodes {opcode}: duplicate attrs"
            )


def _validate_negated_predicates(data: dict, opcodes: list[dict]) -> None:
    """Each row pairs a predicate with the one it negates, at equal arity.

    A negating opcode never negates another negation, so one lookup gives the
    canonical predicate and its polarity.
    """
    rows = data.get("negated_predicates", [])
    if not isinstance(rows, list):
        raise OpKindTableError("negated_predicates must be an array of tables")
    arity = {row["name"]: row.get("operand_arity") for row in opcodes}
    negating: dict[str, str] = {}
    for row in rows:
        if not isinstance(row, dict) or set(row) != {"opcode", "negates"}:
            raise OpKindTableError(
                f"negated_predicates rows need exactly opcode and negates: {row}"
            )
        opcode, negates = row["opcode"], row["negates"]
        for name in (opcode, negates):
            if name not in arity:
                raise OpKindTableError(
                    f"negated_predicates names unknown OpCode {name!r}"
                )
        if opcode == negates or opcode in negating:
            raise OpKindTableError(f"negated_predicates {opcode}: invalid or duplicate")
        if arity[opcode] != arity[negates]:
            raise OpKindTableError(
                f"negated_predicates {opcode}: operand_arity differs from {negates}"
            )
        negating[opcode] = negates
    chained = sorted(set(negating) & set(negating.values()))
    if chained:
        raise OpKindTableError(f"negated_predicates chain through {chained}")


def _validate_opcode_rule_rows(
    data: dict,
    key: str,
    opcodes: set[str],
    allowed_rules: dict[str, str],
    label: str,
) -> None:
    rows = data.get(key, [])
    if not isinstance(rows, list):
        raise OpKindTableError(f"{key} must be an array of tables")
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError(f"{key} rows must be inline tables")
        unknown = set(row) - {"opcode", "rule"}
        if unknown:
            raise OpKindTableError(
                f"{key} row has unknown fields {sorted(unknown)}: {row}"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(f"{key} row missing opcode: {row}")
        if opcode not in opcodes:
            raise OpKindTableError(f"{key} opcode {opcode!r} is not a known OpCode")
        if opcode in seen:
            raise OpKindTableError(f"duplicate {key} opcode: {opcode}")
        seen.add(opcode)
        rule = row.get("rule")
        if rule not in allowed_rules:
            raise OpKindTableError(
                f"{key} {opcode}: {label} must be one of {sorted(allowed_rules)}"
            )


def _validate_counted_loop_comparison_roles(data: dict, opcodes: set[str]) -> None:
    rows = data.get("counted_loop_comparison_roles", [])
    if not isinstance(rows, list):
        raise OpKindTableError(
            "counted_loop_comparison_roles must be an array of tables"
        )
    seen: set[str] = set()
    inverse_by_opcode: dict[str, str] = {}
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError(
                "counted_loop_comparison_roles rows must be inline tables"
            )
        unknown = set(row) - {"opcode", "role", "inverse"}
        if unknown:
            raise OpKindTableError(
                "counted_loop_comparison_roles row has unknown fields "
                f"{sorted(unknown)}: {row}"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(
                f"counted_loop_comparison_roles row missing opcode: {row}"
            )
        if opcode not in opcodes:
            raise OpKindTableError(
                f"counted_loop_comparison_roles opcode {opcode!r} is not a known OpCode"
            )
        if opcode in seen:
            raise OpKindTableError(
                f"duplicate counted_loop_comparison_roles opcode: {opcode}"
            )
        seen.add(opcode)
        role = row.get("role")
        if role not in _COUNTED_LOOP_COMPARISON_ROLES:
            raise OpKindTableError(
                f"counted_loop_comparison_roles {opcode}: role must be one of "
                f"{sorted(_COUNTED_LOOP_COMPARISON_ROLES)}"
            )
        inverse = row.get("inverse")
        if not isinstance(inverse, str) or inverse not in opcodes:
            raise OpKindTableError(
                f"counted_loop_comparison_roles {opcode}: inverse must name an OpCode"
            )
        if inverse == opcode:
            raise OpKindTableError(
                f"counted_loop_comparison_roles {opcode}: inverse must differ"
            )
        inverse_by_opcode[opcode] = inverse
    for opcode, inverse in inverse_by_opcode.items():
        if inverse_by_opcode.get(inverse) != opcode:
            raise OpKindTableError(
                "counted_loop_comparison_roles inverses must be symmetric: "
                f"{opcode}->{inverse}, but {inverse}->{inverse_by_opcode.get(inverse)}"
            )


def _validate_module_concurrency_marker_source_roles(
    data: dict, opcodes: set[str]
) -> None:
    rows = data.get("module_concurrency_marker_source_roles", [])
    if not isinstance(rows, list):
        raise OpKindTableError(
            "module_concurrency_marker_source_roles must be an array of tables"
        )
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError(
                "module_concurrency_marker_source_roles rows must be inline tables"
            )
        unknown = set(row) - {"opcode", "role", "attrs"}
        if unknown:
            raise OpKindTableError(
                "module_concurrency_marker_source_roles row has unknown fields "
                f"{sorted(unknown)}: {row}"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(
                f"module_concurrency_marker_source_roles row missing opcode: {row}"
            )
        if opcode not in opcodes:
            raise OpKindTableError(
                "module_concurrency_marker_source_roles opcode "
                f"{opcode!r} is not a known OpCode"
            )
        if opcode in seen:
            raise OpKindTableError(
                f"duplicate module_concurrency_marker_source_roles opcode: {opcode}"
            )
        seen.add(opcode)
        role = row.get("role")
        if role not in _MODULE_CONCURRENCY_MARKER_SOURCE_ROLES or role == "none":
            raise OpKindTableError(
                f"module_concurrency_marker_source_roles {opcode}: role must be one of "
                f"{sorted(k for k in _MODULE_CONCURRENCY_MARKER_SOURCE_ROLES if k != 'none')}"
            )
        attrs = row.get("attrs")
        if not isinstance(attrs, list) or not attrs:
            raise OpKindTableError(
                f"module_concurrency_marker_source_roles {opcode}: attrs must be "
                "a non-empty list"
            )
        if not all(
            isinstance(attr, str) and re.fullmatch(r"[_a-z][a-z0-9_]*", attr)
            for attr in attrs
        ):
            raise OpKindTableError(
                f"module_concurrency_marker_source_roles {opcode}: attrs must be "
                "attribute-name strings"
            )
        if len(set(attrs)) != len(attrs):
            raise OpKindTableError(
                f"module_concurrency_marker_source_roles {opcode}: duplicate attrs"
            )


def _validate_module_slot_access_roles(data: dict, opcodes: set[str]) -> None:
    rows = data.get("module_slot_access_roles", [])
    if not isinstance(rows, list):
        raise OpKindTableError("module_slot_access_roles must be an array of tables")
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError(
                "module_slot_access_roles rows must be inline tables"
            )
        unknown = set(row) - {"opcode", "role"}
        if unknown:
            raise OpKindTableError(
                "module_slot_access_roles row has unknown fields "
                f"{sorted(unknown)}: {row}"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(
                f"module_slot_access_roles row missing opcode: {row}"
            )
        if opcode not in opcodes:
            raise OpKindTableError(
                f"module_slot_access_roles opcode {opcode!r} is not a known OpCode"
            )
        if opcode in seen:
            raise OpKindTableError(
                f"duplicate module_slot_access_roles opcode: {opcode}"
            )
        seen.add(opcode)
        role = row.get("role")
        if role not in _MODULE_SLOT_ACCESS_ROLES or role == "none":
            raise OpKindTableError(
                f"module_slot_access_roles {opcode}: role must be one of "
                f"{sorted(k for k in _MODULE_SLOT_ACCESS_ROLES if k != 'none')}"
            )


def _validate_vectorize_opcode_facts(data: dict, opcodes: set[str]) -> None:
    rows = data.get("vectorize_opcode_facts", [])
    if not isinstance(rows, list) or not rows:
        raise OpKindTableError(
            "vectorize_opcode_facts must be a non-empty array of tables"
        )
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError("vectorize_opcode_facts rows must be inline tables")
        unknown = set(row) - {
            "opcode",
            "body",
            "reduction",
            "annotation_target",
        }
        if unknown:
            raise OpKindTableError(
                f"vectorize_opcode_facts row has unknown fields "
                f"{sorted(unknown)}: {row}"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(f"vectorize_opcode_facts row missing opcode: {row}")
        if opcode not in opcodes:
            raise OpKindTableError(
                f"vectorize_opcode_facts opcode {opcode!r} is not a known OpCode"
            )
        if opcode in seen:
            raise OpKindTableError(f"duplicate vectorize_opcode_facts opcode: {opcode}")
        seen.add(opcode)

        body = row.get("body", "reject")
        if body not in _VECTORIZE_BODY_ACTIONS or body == "reject":
            allowed = sorted(k for k in _VECTORIZE_BODY_ACTIONS if k != "reject")
            raise OpKindTableError(
                f"vectorize_opcode_facts {opcode}: body must be one of "
                f"{allowed}, got {body!r}"
            )
        reduction = row.get("reduction")
        if reduction is not None and reduction not in _VECTOR_REDUCTION_RULES:
            raise OpKindTableError(
                f"vectorize_opcode_facts {opcode}: reduction must be one of "
                f"{sorted(_VECTOR_REDUCTION_RULES)}, got {reduction!r}"
            )
        if not isinstance(row.get("annotation_target", False), bool):
            raise OpKindTableError(
                f"vectorize_opcode_facts {opcode}: annotation_target must be bool"
            )
        if reduction is not None and body != "scalar_arithmetic":
            raise OpKindTableError(
                f"vectorize_opcode_facts {opcode}: reduction requires "
                "body='scalar_arithmetic'"
            )
        if row.get("annotation_target", False) and body != "iteration_control":
            raise OpKindTableError(
                f"vectorize_opcode_facts {opcode}: annotation_target requires "
                "body='iteration_control'"
            )


def _validate_ssa_attr_transport(
    data: dict,
    opcodes: set[str],
    mapper_opcode_by_spelling: dict[str, str],
) -> None:
    rows = data.get("ssa_s_value_attr_keys", [])
    if not isinstance(rows, list) or not rows:
        raise OpKindTableError("ssa_s_value_attr_keys must be a non-empty array")
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError("ssa_s_value_attr_keys rows must be inline tables")
        unknown = set(row) - {"opcode", "attr"}
        if unknown:
            raise OpKindTableError(
                f"ssa_s_value_attr_keys row has unknown fields {sorted(unknown)}: {row}"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(f"ssa_s_value_attr_keys row missing opcode: {row}")
        if opcode not in opcodes:
            raise OpKindTableError(
                f"ssa_s_value_attr_keys opcode {opcode!r} is not a known OpCode"
            )
        if opcode in seen:
            raise OpKindTableError(f"duplicate ssa_s_value_attr_keys opcode: {opcode}")
        seen.add(opcode)
        attr = row.get("attr")
        if attr not in _SSA_S_VALUE_ATTR_KEYS:
            raise OpKindTableError(
                f"ssa_s_value_attr_keys {opcode}: attr must be one of "
                f"{sorted(_SSA_S_VALUE_ATTR_KEYS)}, got {attr!r}"
            )

    preserve = data.get("ssa_original_kind_preserving_kinds", [])
    if not isinstance(preserve, list) or not preserve:
        raise OpKindTableError(
            "ssa_original_kind_preserving_kinds must be a non-empty list"
        )
    if not all(isinstance(kind, str) and kind for kind in preserve):
        raise OpKindTableError(
            "ssa_original_kind_preserving_kinds must contain non-empty strings"
        )
    if len(set(preserve)) != len(preserve):
        raise OpKindTableError("ssa_original_kind_preserving_kinds has duplicates")
    valid_opcodes = {
        "Copy",
        "Call",
        "CallClassCandidate",
        "CallBuiltin",
        "LoadAttr",
        "StoreAttr",
        "DelAttr",
        "Index",
        "StoreIndex",
        "DelIndex",
    }
    for kind in preserve:
        opcode = mapper_opcode_by_spelling.get(kind)
        if opcode is None:
            raise OpKindTableError(
                f"ssa_original_kind_preserving_kinds kind {kind!r} is not a "
                "known mapper spelling"
            )
        if opcode not in valid_opcodes:
            raise OpKindTableError(
                f"ssa_original_kind_preserving_kinds {kind!r} maps to "
                f"OpCode::{opcode}, which is not an SSA original-kind transport opcode"
            )
        if opcode == "Copy" and kind != "store_var":
            raise OpKindTableError(
                "ssa_original_kind_preserving_kinds only store_var may preserve "
                "for OpCode::Copy"
            )
    for forbidden in ("copy", "load_var", "copy_var"):
        if forbidden in preserve:
            raise OpKindTableError(
                f"ssa_original_kind_preserving_kinds must not include {forbidden!r}"
            )


def _validate_range_devirt_roles(data: dict, opcodes: set[str]) -> None:
    rows = data.get("range_devirt_roles", [])
    if not isinstance(rows, list) or not rows:
        raise OpKindTableError("range_devirt_roles must be a non-empty array of tables")
    seen: set[str] = set()
    expected_opcode_by_role = {
        "range_call_candidate": "CallBuiltin",
        "iterator_candidate": "GetIter",
        "next_unboxed_candidate": "IterNextUnboxed",
    }
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError("range_devirt_roles rows must be inline tables")
        unknown = set(row) - {"opcode", "role"}
        if unknown:
            raise OpKindTableError(
                f"range_devirt_roles row has unknown fields {sorted(unknown)}: {row}"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(f"range_devirt_roles row missing opcode: {row}")
        if opcode not in opcodes:
            raise OpKindTableError(
                f"range_devirt_roles opcode {opcode!r} is not a known OpCode"
            )
        if opcode in seen:
            raise OpKindTableError(f"duplicate range_devirt_roles opcode: {opcode}")
        seen.add(opcode)
        role = row.get("role")
        if role not in _RANGE_DEVIRT_ROLES or role == "none":
            allowed = sorted(k for k in _RANGE_DEVIRT_ROLES if k != "none")
            raise OpKindTableError(
                f"range_devirt_roles {opcode}: role must be one of {allowed}, "
                f"got {role!r}"
            )
        expected_opcode = expected_opcode_by_role[role]
        if opcode != expected_opcode:
            raise OpKindTableError(
                f"range_devirt_roles {opcode}: role {role!r} is reserved for "
                f"OpCode::{expected_opcode}"
            )


def _validate_generator_fusion_iter_use_roles(data: dict, opcodes: set[str]) -> None:
    rows = data.get("generator_fusion_iter_use_roles", [])
    if not isinstance(rows, list) or not rows:
        raise OpKindTableError(
            "generator_fusion_iter_use_roles must be a non-empty array of tables"
        )
    seen: set[str] = set()
    expected_opcode_by_role = {
        "next_use": "IterNextUnboxed",
        "none_guard": "Is",
        "exit_release": "DecRef",
    }
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError(
                "generator_fusion_iter_use_roles rows must be inline tables"
            )
        unknown = set(row) - {"opcode", "role"}
        if unknown:
            raise OpKindTableError(
                "generator_fusion_iter_use_roles row has unknown fields "
                f"{sorted(unknown)}: {row}"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(
                f"generator_fusion_iter_use_roles row missing opcode: {row}"
            )
        if opcode not in opcodes:
            raise OpKindTableError(
                f"generator_fusion_iter_use_roles opcode {opcode!r} is not a known OpCode"
            )
        if opcode in seen:
            raise OpKindTableError(
                f"duplicate generator_fusion_iter_use_roles opcode: {opcode}"
            )
        seen.add(opcode)
        role = row.get("role")
        if role not in _GENERATOR_FUSION_ITER_USE_ROLES or role == "none":
            allowed = sorted(k for k in _GENERATOR_FUSION_ITER_USE_ROLES if k != "none")
            raise OpKindTableError(
                f"generator_fusion_iter_use_roles {opcode}: role must be one of "
                f"{allowed}, got {role!r}"
            )
        expected_opcode = expected_opcode_by_role[role]
        if opcode != expected_opcode:
            raise OpKindTableError(
                f"generator_fusion_iter_use_roles {opcode}: role {role!r} is "
                f"reserved for OpCode::{expected_opcode}"
            )


def _validate_exception_region_nesting_roles(data: dict, opcodes: set[str]) -> None:
    rows = data.get("exception_region_nesting_roles", [])
    if not isinstance(rows, list) or not rows:
        raise OpKindTableError(
            "exception_region_nesting_roles must be a non-empty array of tables"
        )
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError(
                "exception_region_nesting_roles rows must be inline tables"
            )
        unknown = set(row) - {"opcode", "role"}
        if unknown:
            raise OpKindTableError(
                f"exception_region_nesting_roles row has unknown fields "
                f"{sorted(unknown)}: {row}"
            )
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(
                f"exception_region_nesting_roles row missing opcode: {row}"
            )
        if opcode not in opcodes:
            raise OpKindTableError(
                f"exception_region_nesting_roles opcode {opcode!r} is not a known OpCode"
            )
        if opcode in seen:
            raise OpKindTableError(
                f"duplicate exception_region_nesting_roles opcode: {opcode}"
            )
        seen.add(opcode)
        role = row.get("role")
        if role not in _EXCEPTION_REGION_NESTING_ROLES or role == "none":
            allowed = sorted(k for k in _EXCEPTION_REGION_NESTING_ROLES if k != "none")
            raise OpKindTableError(
                f"exception_region_nesting_roles {opcode}: role must be one of "
                f"{allowed}, got {role!r}"
            )
        expected_opcode = {"enter": "TryStart", "exit": "TryEnd"}[role]
        if opcode != expected_opcode:
            raise OpKindTableError(
                f"exception_region_nesting_roles {opcode}: role {role!r} is "
                f"reserved for OpCode::{expected_opcode}"
            )


def _validate_async_work_poll_after_kinds(
    data: dict, mapper_opcode_by_spelling: dict[str, str]
) -> None:
    members = data.get("async_work_poll_after_kinds", [])
    if not isinstance(members, list) or not members:
        raise OpKindTableError(
            "async_work_poll_after_kinds must be a non-empty array of strings"
        )
    if not all(isinstance(kind, str) and kind for kind in members):
        raise OpKindTableError(
            "async_work_poll_after_kinds must contain only non-empty strings"
        )
    if len(set(members)) != len(members):
        raise OpKindTableError("async_work_poll_after_kinds has duplicate members")
    for kind in members:
        opcode = mapper_opcode_by_spelling.get(kind)
        # An explicitly registered owned Copy result may acquire its value
        # through Python callbacks (for example builtin namespace lookup).
        # This table places its call-return async-work observation.
        if opcode is None and kind in data.get("classifier_owned_value", []):
            continue
        if opcode is None:
            raise OpKindTableError(
                f"async_work_poll_after_kinds kind {kind!r} is not a known kind spelling"
            )
        if opcode not in {"Call", "CallClassCandidate", "CallMethod"}:
            raise OpKindTableError(
                f"async_work_poll_after_kinds {kind!r} maps to OpCode::{opcode}; "
                "call-return Copy observations require a source call opcode"
            )


def _simpleir_var_forbidden_spellings(data: dict) -> list[str]:
    kinds = {row["canonical"]: row for row in data.get("kind", [])}
    # Preserved Copy operations have canonical shapes without mapper rows.
    # Their explicit classifier registrations own those wire spellings.
    preserved = {member for table in _CLASSIFIER_SETS for member in data.get(table, [])}
    shaped = {
        row.get("kind")
        for row in data.get("simpleir_op_shape", [])
        if isinstance(row, dict) and isinstance(row.get("kind"), str)
    }
    spellings: list[str] = []
    for member in data.get("simpleir_var_forbidden_kinds", []):
        if (member not in kinds and member not in preserved) or member not in shaped:
            raise OpKindTableError(
                "simpleir_var_forbidden_kinds requires a canonical shaped kind: "
                f"{member!r}"
            )
        spellings.extend((member, *kinds.get(member, {}).get("aliases", [])))
    return spellings


def _validate_simpleir_field_roles(data: dict) -> None:
    var_field_members: dict[str, str] = {}
    for key in _SIMPLEIR_FIELD_ROLE_FACT_SETS:
        members = data.get(key, [])
        if not isinstance(members, list) or not all(
            isinstance(member, str) and member for member in members
        ):
            raise OpKindTableError(f"{key} must be a list of non-empty strings")
        if len(set(members)) != len(members):
            raise OpKindTableError(f"{key} has duplicate members")
        if key == "simpleir_out_metadata_kinds":
            continue
        if key == "simpleir_var_forbidden_kinds":
            members = _simpleir_var_forbidden_spellings(data)
        for member in members:
            prior = var_field_members.setdefault(member, key)
            if prior != key:
                raise OpKindTableError(
                    f"SimpleIR var field kind {member!r} appears in both {prior} and {key}"
                )
    return_terminators = {
        row["kind"]
        for row in data.get("simpleir_control_kind", [])
        if row.get("return_shape") is not None
    }
    conflicting_return_roles = return_terminators.intersection(var_field_members)
    if conflicting_return_roles:
        raise OpKindTableError(
            "SimpleIR return terminators cannot declare another var field role: "
            + ", ".join(sorted(conflicting_return_roles))
        )


def _validate_simpleir_op_shapes(data: dict) -> None:
    rows = data.get("simpleir_op_shape", [])
    if not isinstance(rows, list):
        raise OpKindTableError("simpleir_op_shape must be an array of tables")
    registered = _simpleir_registered_runtime_kinds(data)
    for table in _CLASSIFIER_SETS:
        registered.update(data.get(table, []))
    aliases = {
        alias for row in data.get("kind", []) for alias in row.get("aliases", [])
    }
    kinds = {row["canonical"]: row for row in data.get("kind", [])}
    opcodes = {row["name"]: row for row in data.get("opcode", [])}
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict) or set(row) != {
            "kind",
            "family",
            "operands",
            "value_rule",
        }:
            raise OpKindTableError(
                "simpleir_op_shape requires exactly kind, family, operands and value_rule"
            )
        kind = row["kind"]
        if not isinstance(kind, str) or kind not in registered or kind in aliases:
            raise OpKindTableError(
                f"simpleir_op_shape requires a registered canonical kind: {kind!r}"
            )
        if kind in seen:
            raise OpKindTableError(f"duplicate simpleir_op_shape: {kind}")
        seen.add(kind)
        if not isinstance(row["family"], str) or not re.fullmatch(
            r"[a-z][a-z0-9_]*", row["family"]
        ):
            raise OpKindTableError(f"simpleir_op_shape {kind}: invalid family")
        if type(row["operands"]) is not int or row["operands"] < 0:
            raise OpKindTableError(
                f"simpleir_op_shape {kind}: operands must be a nonnegative integer"
            )
        # Fixed TIR arity owns the count for directly mapped operations. Copy
        # fallbacks and variable-arity opcodes can have separate wire shapes.
        opcode = kinds.get(kind, {}).get("mapper_opcode")
        arity = opcodes.get(opcode, {}).get("operand_arity")
        if type(arity) is int and row["operands"] != arity:
            raise OpKindTableError(
                f"simpleir_op_shape {kind}: operands must match "
                f"OpCode::{opcode} operand_arity {arity}"
            )
        if (
            not isinstance(row["value_rule"], str)
            or row["value_rule"] not in _SIMPLEIR_OP_VALUE_RULES
        ):
            raise OpKindTableError(f"simpleir_op_shape {kind}: invalid value_rule")


def _validate_simpleir_control_kinds(data: dict) -> None:
    rows = data.get("simpleir_control_kind", [])
    if not isinstance(rows, list):
        raise OpKindTableError("simpleir_control_kind must be an array of tables")
    aliases = {
        alias: row["canonical"]
        for row in data.get("kind", [])
        for alias in row.get("aliases", [])
    }
    seen: set[str] = set()
    region_roles: dict[str, dict[str, str]] = {}
    label_definitions: set[str] = set()
    label_references: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            raise OpKindTableError(f"simpleir_control_kind row must be a table: {row}")
        kind = row.get("kind")
        if not isinstance(kind, str) or not re.fullmatch(r"[a-z][a-z0-9_]*", kind):
            raise OpKindTableError(
                f"simpleir_control_kind row has invalid kind spelling: {row}"
            )
        if kind in seen:
            raise OpKindTableError(f"duplicate simpleir_control_kind: {kind}")
        if kind in aliases:
            raise OpKindTableError(
                f"simpleir_control_kind {kind!r} is an alias of {aliases[kind]!r}; "
                "control facts must be declared once on the canonical kind"
            )
        seen.add(kind)
        for field in _SIMPLEIR_CONTROL_FACT_FIELDS:
            if not isinstance(row.get(field, False), bool):
                raise OpKindTableError(
                    f"simpleir_control_kind {kind}: {field!r} must be a bool"
                )
        for field in _SIMPLEIR_VERIFIER_CONTROL_FACT_FIELDS:
            if field in row and not isinstance(row[field], bool):
                raise OpKindTableError(
                    f"simpleir_control_kind {kind}: {field!r} must be a bool"
                )
        region = row.get("verifier_region")
        region_role = row.get("verifier_region_role")
        if (region is None) != (region_role is None):
            raise OpKindTableError(
                f"simpleir_control_kind {kind}: verifier_region and "
                "verifier_region_role must be declared together"
            )
        if region is not None:
            if not isinstance(region, str) or not region:
                raise OpKindTableError(
                    f"simpleir_control_kind {kind}: verifier_region must be non-empty"
                )
            if region_role not in {"start", "end", "alternate"}:
                raise OpKindTableError(
                    f"simpleir_control_kind {kind}: invalid verifier_region_role "
                    f"{region_role!r}"
                )
            owners = region_roles.setdefault(region, {})
            if region_role in owners:
                raise OpKindTableError(
                    f"SimpleIR verifier region {region!r} has duplicate "
                    f"{region_role!r} owners"
                )
            owners[region_role] = kind
        if row.get("verifier_label_definition", False):
            label_definitions.add(kind)
        if row.get("verifier_label_reference", False):
            label_references.add(kind)
        return_shape = row.get("return_shape")
        if return_shape is not None and return_shape not in _SIMPLEIR_RETURN_SHAPES:
            raise OpKindTableError(
                f"simpleir_control_kind {kind}: return_shape must be one of "
                f"{sorted(_SIMPLEIR_RETURN_SHAPES)}, got {return_shape!r}"
            )
        unknown = set(row) - {
            "kind",
            "return_shape",
            *_SIMPLEIR_CONTROL_FACT_FIELDS,
            *_SIMPLEIR_VERIFIER_CONTROL_FACT_FIELDS,
            "verifier_region",
            "verifier_region_role",
        }
        if unknown:
            raise OpKindTableError(
                f"simpleir_control_kind {kind}: unknown fields {sorted(unknown)}"
            )
        if row["ssa_only"] and any(
            row.get(field, False)
            for field in _SIMPLEIR_CONTROL_FACT_FIELDS
            if field != "ssa_only"
        ):
            raise OpKindTableError(
                f"simpleir_control_kind {kind}: ssa_only cannot overlap runtime facts"
            )
        if row["repoll"] and not (row["suspend"] and row["block_leader"]):
            raise OpKindTableError(
                f"simpleir_control_kind {kind}: repoll requires suspend and block_leader"
            )
        if row["suspend"] and not row["block_ender"]:
            raise OpKindTableError(
                f"simpleir_control_kind {kind}: suspend requires block_ender"
            )
        if row["terminator"] and not row["structural"]:
            raise OpKindTableError(
                f"simpleir_control_kind {kind}: terminator requires structural"
            )
        if return_shape is not None and not row["terminator"]:
            raise OpKindTableError(
                f"simpleir_control_kind {kind}: return_shape requires terminator"
            )
        if (
            return_shape is None
            and region is None
            and not any(
                row.get(field, False)
                for field in (
                    *_SIMPLEIR_CONTROL_FACT_FIELDS,
                    *_SIMPLEIR_VERIFIER_CONTROL_FACT_FIELDS,
                )
            )
        ):
            raise OpKindTableError(
                f"simpleir_control_kind {kind}: at least one fact must be true"
            )
    if overlap := label_definitions & label_references:
        raise OpKindTableError(
            "SimpleIR label kinds cannot both define and reference labels: "
            f"{sorted(overlap)}"
        )
    exception_label_opcodes = set(data.get("exception_label_attr_opcodes", []))
    exception_label_kinds = {
        row["canonical"]
        for row in data.get("kind", [])
        if row.get("mapper_opcode") in exception_label_opcodes
    }
    if missing := exception_label_kinds - label_references:
        raise OpKindTableError(
            "SimpleIR exception-label kinds must be verifier label references: "
            f"{sorted(missing)}"
        )
    for region, roles in region_roles.items():
        if "start" not in roles or "end" not in roles:
            raise OpKindTableError(
                f"SimpleIR verifier region {region!r} must own start and end roles"
            )


def _validate_alias_slot_observation_sets(data: dict) -> None:
    owners: dict[str, str] = {}
    for key in _ALIAS_SLOT_OBSERVATION_SETS:
        for opcode in data.get(key, []):
            if opcode in owners:
                raise OpKindTableError(
                    f"alias slot observation opcode {opcode!r} appears in both "
                    f"{owners[opcode]} and {key}"
                )
            owners[opcode] = key


def _validate_pass_delta_opcode_facts(data: dict) -> None:
    generic = set(data.get("pass_delta_generic_call_opcodes", []))
    for key in (
        "pass_delta_direct_call_opcodes",
        "pass_delta_method_call_opcodes",
        "pass_delta_runtime_helper_call_opcodes",
    ):
        extra = sorted(set(data.get(key, [])) - generic)
        if extra:
            raise OpKindTableError(
                f"{key} must be a subset of pass_delta_generic_call_opcodes: {extra}"
            )

    rc_events = set(data.get("pass_delta_rc_event_opcodes", []))
    for key in (
        "pass_delta_inc_ref_opcodes",
        "pass_delta_dec_ref_opcodes",
        "pass_delta_del_boundary_opcodes",
    ):
        extra = sorted(set(data.get(key, [])) - rc_events)
        if extra:
            raise OpKindTableError(
                f"{key} must be a subset of pass_delta_rc_event_opcodes: {extra}"
            )


def _validate_alias_memory_region_sets(data: dict) -> None:
    owners: dict[str, str] = {}
    for key in _ALIAS_MEMORY_REGION_SETS:
        for opcode in data.get(key, []):
            if opcode in owners:
                raise OpKindTableError(
                    f"alias memory-region opcode {opcode!r} appears in both "
                    f"{owners[opcode]} and {key}"
                )
            owners[opcode] = key


def _validate_binding_views(data: dict) -> None:
    """Structurally validate ``classifier_binding_view`` (fail-loud). A binding
    view spelling (a frame home store, cell store or load) returns a view of a
    frame binding: the object its home holds, valid until the next write to its
    slot, with no reference of its own. ``OwnershipRootFacts`` never releases
    one and joins views through block arguments, and ``copy_kind_mints_*``
    must agree: the spelling sits in the explicit transparent-alias bucket and
    in no bucket that mints, moves or marks a reference."""
    transparent = set(data.get("classifier_transparent_alias", []))
    for view in data.get("classifier_binding_view", []):
        if view not in transparent:
            raise OpKindTableError(
                f"classifier_binding_view {view!r} must also be in "
                "classifier_transparent_alias: a binding view's result holds no "
                "reference of its own"
            )
        for bucket in (
            "classifier_owned_value",
            "classifier_owned_alias",
            "classifier_exception_creation_ref",
            "classifier_inert_marker",
            "classifier_no_heap_move",
        ):
            if view in data.get(bucket, []):
                raise OpKindTableError(
                    f"classifier_binding_view {view!r} is also in {bucket}: a "
                    "binding view neither mints, moves nor marks a reference"
                )


def _validate_python_value_forwarding(data: dict) -> None:
    """Every successful result represents the supplied Python value and its exact type.

    Runtime admission additionally requires exactly one result. The retained
    Copy carrier has variable result arity, so the registry's operand shape
    cannot grant a fact to malformed zero/multiple-result operations.
    Owned aliases already require one semantic source at wire admission (args
    or var); their normalized TIR shape is checked by forwarded_python_value_source.
    """
    members = data.get("classifier_python_value_forward", [])
    if (
        not isinstance(members, list)
        or any(not isinstance(member, str) for member in members)
        or len(set(members)) != len(members)
    ):
        raise OpKindTableError(
            "classifier_python_value_forward requires unique string spellings"
        )
    shapes = {row["kind"]: row for row in data.get("simpleir_op_shape", [])}
    views = set(data.get("classifier_binding_view", []))
    aliases = set(data.get("classifier_owned_alias", []))
    for member in members:
        if member in aliases:
            continue
        shape = shapes.get(member)
        if (
            member not in views
            or shape is None
            or type(shape["operands"]) is not int
            or shape["operands"] != 1
        ):
            raise OpKindTableError(
                f"classifier_python_value_forward {member!r} requires a declared unary binding view or owned alias"
            )


def _validate_consuming_kinds(data: dict, valid_spellings: dict[str, str]) -> None:
    """Structurally validate the ``[[consuming_kind]]`` operand-ownership
    overrides (fail-loud). Each row pins one wire-kind SPELLING to the operand
    position its operation consumes, read through ``kind_consumed_operand_table``
    by the one taking query (``op_transferred_operands``).

    The spelling is a known ``[[kind]]`` mapper spelling (canonical or alias), or
    a Copy-lifted spelling whose operation moves the operand's reference into
    storage it owns: an inert marker with no surviving result, a binding view
    (``classifier_binding_view``, a frame home store whose result views the home
    it stored into), or a fresh value that takes it into its own result. Any
    other transparent, no-heap or owned-alias Copy names the operand's object in
    its result without declaring storage that owns it, so it cannot consume it.
    The selector is ``"last"`` or a non-negative integer, and it names an operand
    of the spelling's ``[[simpleir_op_shape]]`` where one is declared.
    """
    rows = data.get("consuming_kind", [])
    if not isinstance(rows, list):
        raise OpKindTableError("[[consuming_kind]] must be an array of tables")
    consuming_copies = (
        set(data.get("classifier_inert_marker", []))
        | set(data.get("classifier_binding_view", []))
        | set(data.get("classifier_owned_value", []))
    )
    declared_operands = {
        row["kind"]: row["operands"]
        for row in data.get("simpleir_op_shape", [])
        if isinstance(row, dict) and type(row.get("operands")) is int
    }
    seen: set[str] = set()
    for row in rows:
        kind = row.get("kind")
        if not isinstance(kind, str) or not kind:
            raise OpKindTableError(f"[[consuming_kind]] row missing 'kind': {row}")
        if kind in seen:
            raise OpKindTableError(f"duplicate consuming_kind: {kind}")
        seen.add(kind)
        if kind not in valid_spellings and kind not in consuming_copies:
            raise OpKindTableError(
                f"consuming_kind {kind!r} is neither a known [[kind]] mapper "
                "spelling (canonical or alias) nor a Copy-lifted inert-marker, "
                "binding-view or fresh-value spelling — a consume override on an "
                "unknown or aliasing spelling would silently never fire, or take a "
                "reference no declared storage owns (the C6 double-free it must "
                "retire)"
            )
        sel = row.get("consumed_operand")
        if sel != "last" and (
            isinstance(sel, bool) or not isinstance(sel, int) or sel < 0
        ):
            raise OpKindTableError(
                f"consuming_kind {kind}: 'consumed_operand' must be \"last\" or a "
                f"non-negative operand index, got {sel!r}"
            )
        operands = declared_operands.get(kind)
        if operands is not None and (
            operands == 0 if sel == "last" else sel >= operands
        ):
            raise OpKindTableError(
                f"consuming_kind {kind}: 'consumed_operand' {sel!r} names no operand "
                f"of its {operands}-operand [[simpleir_op_shape]]"
            )


def _validate_source_call_kinds(data: dict, valid_spellings: dict[str, str]) -> None:
    """Structurally validate the ``[[source_call_kind]]`` rows (fail-loud).

    Each row admits typed ``argument_custody`` on every operand of one source
    Python call spelling. The spelling must be a known mapper spelling. An
    optional ``callable_operand`` names the callable, which an ordinary call
    adopts; it must be operand 0.
    """
    rows = data.get("source_call_kind", [])
    if not isinstance(rows, list):
        raise OpKindTableError("[[source_call_kind]] must be an array of tables")
    seen: set[str] = set()
    for row in rows:
        kind = row.get("kind")
        if not isinstance(kind, str) or not kind:
            raise OpKindTableError(f"[[source_call_kind]] row missing 'kind': {row}")
        if kind in seen:
            raise OpKindTableError(f"duplicate source_call_kind: {kind}")
        seen.add(kind)
        if kind not in valid_spellings:
            raise OpKindTableError(
                f"source_call_kind {kind!r} is not a known [[kind]] mapper spelling"
            )
        unknown = set(row) - {"kind", "callable_operand"}
        if unknown:
            raise OpKindTableError(
                f"source_call_kind {kind}: unknown field(s) {sorted(unknown)}"
            )
        if "callable_operand" in row:
            callable_operand = row["callable_operand"]
            if isinstance(callable_operand, bool) or callable_operand != 0:
                raise OpKindTableError(
                    f"source_call_kind {kind}: 'callable_operand' must be 0, "
                    f"got {callable_operand!r}"
                )


# How far the checked build tests a witness's claim (HF-1029).
WITNESS_COVERAGE = ("checked", "partial", "pending")


def _validate_proof_witnesses(data: dict) -> tuple[str, ...]:
    """Structurally validate ``[[proof_witness]]`` rows and return their names.

    A witness names its coverage; a partial or pending witness states in
    ``note`` what the checked build does not yet test.
    """
    rows = data.get("proof_witness", [])
    if not isinstance(rows, list) or not rows:
        raise OpKindTableError("[[proof_witness]] must be a non-empty array of tables")
    names: list[str] = []
    for row in rows:
        unknown = set(row) - {"name", "coverage", "note"}
        if unknown:
            raise OpKindTableError(
                f"[[proof_witness]] row has unknown keys {sorted(unknown)}: {row}"
            )
        name, coverage, note = row.get("name"), row.get("coverage"), row.get("note")
        if not (isinstance(name, str) and name.isidentifier() and name == name.lower()):
            raise OpKindTableError(
                f"[[proof_witness]] name must be a snake_case identifier: {row}"
            )
        if coverage not in WITNESS_COVERAGE:
            raise OpKindTableError(
                f"[[proof_witness]] {name}: coverage {coverage!r} is not one of "
                f"{WITNESS_COVERAGE}"
            )
        if not (isinstance(note, str) and note.strip()):
            raise OpKindTableError(f"[[proof_witness]] {name}: note is required")
        if name in names:
            raise OpKindTableError(f"[[proof_witness]] duplicate name: {name}")
        names.append(name)
    return tuple(names)


def _validate_proofs(data: dict) -> None:
    """Structurally validate ``[[proof]]`` rows (HF-1029).

    Every proof kind names its TIR attribute, its claim and its runtime witness.
    A kind without a witness is refused: a pass may only record a proof the
    checked build can assert at the op.
    """
    witnesses = _validate_proof_witnesses(data)
    rows = data.get("proof", [])
    if not isinstance(rows, list) or not rows:
        raise OpKindTableError("[[proof]] must be a non-empty array of tables")
    names: set[str] = set()
    attrs: set[str] = set()
    for row in rows:
        unknown = set(row) - {"name", "attr", "claim", "witness"}
        if unknown:
            raise OpKindTableError(
                f"[[proof]] row has unknown keys {sorted(unknown)}: {row}"
            )
        name, attr, claim, witness = (
            row.get("name"),
            row.get("attr"),
            row.get("claim"),
            row.get("witness"),
        )
        if not (isinstance(name, str) and name[:1].isupper() and name.isidentifier()):
            raise OpKindTableError(
                f"[[proof]] name must be a CamelCase identifier: {row}"
            )
        if not (isinstance(attr, str) and attr.isidentifier() and attr == attr.lower()):
            raise OpKindTableError(
                f"[[proof]] {name}: attr must be a snake_case identifier"
            )
        if not (isinstance(claim, str) and claim.strip()):
            raise OpKindTableError(f"[[proof]] {name}: claim is required")
        if witness not in witnesses:
            raise OpKindTableError(
                f"[[proof]] {name}: witness {witness!r} is not a [[proof_witness]] "
                "row; a proof without a runtime witness cannot be recorded (HF-1029)"
            )
        if name in names or attr in attrs:
            raise OpKindTableError(f"[[proof]] duplicate name or attr: {name} / {attr}")
        names.add(name)
        attrs.add(attr)
    unused = set(witnesses) - {row["witness"] for row in rows}
    if unused:
        raise OpKindTableError(
            f"[[proof_witness]] rows serve no [[proof]]: {sorted(unused)}"
        )


def _validate_absorbing_kinds(data: dict, mapper_spellings: dict[str, str]) -> None:
    """Structurally validate ``[[absorbing_kind]]`` rows.

    These are Copy-lifted fresh constructor spellings whose RESULT owns operand
    lifetimes. They are intentionally not first-class ``[[kind]]`` aliases:
    aliasing would hide backend/backconversion spelling differences instead of
    carrying the ownership fact explicitly.
    """
    rows = data.get("absorbing_kind", [])
    if not isinstance(rows, list):
        raise OpKindTableError("[[absorbing_kind]] must be an array of tables")
    fresh_members = set(data.get("classifier_owned_value", []))
    seen: set[str] = set()
    for row in rows:
        kind = row.get("kind")
        if not isinstance(kind, str) or not kind:
            raise OpKindTableError(f"[[absorbing_kind]] row missing 'kind': {row}")
        if kind in seen:
            raise OpKindTableError(f"duplicate absorbing_kind: {kind}")
        seen.add(kind)
        if kind in mapper_spellings:
            raise OpKindTableError(
                f"absorbing_kind {kind!r} overlaps a [[kind]] mapper spelling; "
                "record first-class opcode absorption on the opcode row instead"
            )
        if kind not in fresh_members:
            raise OpKindTableError(
                f"absorbing_kind {kind!r} must also be in classifier_owned_value "
                "(a result cannot absorb operand ownership unless it mints a fresh "
                "owned container result)"
            )


def _validate_absorbing_operand_kinds(data: dict) -> None:
    """Structurally validate Copy-lifted existing-container store facts.

    These rows name preserved SimpleIR spellings whose operand is retained by an
    existing container/store. The caller still owns and drops its operand ref;
    the fact only tells finalizer-boundary placement that the producer temp's
    Python-visible obligation ended at this statement.
    """
    rows = data.get("absorbing_operand_kind", [])
    if not isinstance(rows, list):
        raise OpKindTableError("[[absorbing_operand_kind]] must be an array of tables")
    seen: set[str] = set()
    for row in rows:
        kind = row.get("kind")
        if not isinstance(kind, str) or not kind:
            raise OpKindTableError(
                f"[[absorbing_operand_kind]] row missing 'kind': {row}"
            )
        if kind in seen:
            raise OpKindTableError(f"duplicate absorbing_operand_kind: {kind}")
        seen.add(kind)
        sel = row.get("absorbed_operand")
        if sel == "last":
            continue
        if isinstance(sel, bool) or not isinstance(sel, int) or sel < 0:
            raise OpKindTableError(
                f"absorbing_operand_kind {kind}: 'absorbed_operand' must be "
                f'"last" or a non-negative operand index, got {sel!r}'
            )


def _validate_result_finalizer_source_kinds(data: dict) -> None:
    """Validate Copy-lifted extraction facts whose fresh result can carry a
    finalizer-sensitive value from one source operand."""
    rows = data.get("result_finalizer_source_kind", [])
    if not isinstance(rows, list):
        raise OpKindTableError(
            "[[result_finalizer_source_kind]] must be an array of tables"
        )
    fresh_members = set(data.get("classifier_owned_value", []))
    seen: set[str] = set()
    for row in rows:
        kind = row.get("kind")
        if not isinstance(kind, str) or not kind:
            raise OpKindTableError(
                f"[[result_finalizer_source_kind]] row missing 'kind': {row}"
            )
        if kind in seen:
            raise OpKindTableError(f"duplicate result_finalizer_source_kind: {kind}")
        seen.add(kind)
        if kind not in fresh_members:
            raise OpKindTableError(
                f"result_finalizer_source_kind {kind!r} must also be in "
                "classifier_owned_value (the result must carry its own owned ref)"
            )
        sel = row.get("source_operand")
        if sel == "last":
            continue
        if isinstance(sel, bool) or not isinstance(sel, int) or sel < 0:
            raise OpKindTableError(
                f"result_finalizer_source_kind {kind}: 'source_operand' must be "
                f'"last" or a non-negative operand index, got {sel!r}'
            )


def _validate_result_validity(data: dict, opcodes: set[str]) -> None:
    """Validate per-opcode result-validity rows.

    These rows encode result slots whose bits are only valid on a specific
    outgoing edge, currently the `IterNextUnboxed` value-out result. Missing or
    misspelled rows must fail at generation rather than silently reintroduce a
    drop-insertion hand list.
    """
    rows = data.get("result_validity", [])
    if not isinstance(rows, list):
        raise OpKindTableError("[[result_validity]] must be an array of tables")
    seen: set[tuple[str, int]] = set()
    for row in rows:
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(f"[[result_validity]] row missing 'opcode': {row}")
        if opcode not in opcodes:
            raise OpKindTableError(
                f"result_validity opcode {opcode!r} is not a known OpCode"
            )
        result = row.get("result")
        if isinstance(result, bool) or not isinstance(result, int) or result < 0:
            raise OpKindTableError(
                f"result_validity {opcode}: 'result' must be a non-negative "
                f"result index, got {result!r}"
            )
        validity = row.get("validity")
        if validity not in _RESULT_VALIDITY_VALUES:
            raise OpKindTableError(
                f"result_validity {opcode}: 'validity' must be one of "
                f"{sorted(_RESULT_VALIDITY_VALUES)}, got {validity!r}"
            )
        key = (opcode, result)
        if key in seen:
            raise OpKindTableError(
                f"duplicate result_validity row for opcode {opcode} result {result}"
            )
        seen.add(key)


def _validate_explicit_release_operands(data: dict, opcodes: dict[str, dict]) -> None:
    """Validate opcodes that explicitly release Python-owned operand roots.

    These rows encode release boundaries such as `DecRef` (all operands) and
    `DeleteVar` (the old slot value at operand 1). The fact is intentionally
    distinct from operand ownership: it is a Python lifetime boundary consumed by
    DropInsertion, not an ABI consume/borrow rule.
    """
    rows = data.get("explicit_release_operand", [])
    if not isinstance(rows, list):
        raise OpKindTableError(
            "[[explicit_release_operand]] must be an array of tables"
        )
    seen: set[str] = set()
    for row in rows:
        opcode = row.get("opcode")
        if not isinstance(opcode, str) or not opcode:
            raise OpKindTableError(
                f"[[explicit_release_operand]] row missing 'opcode': {row}"
            )
        opcode_row = opcodes.get(opcode)
        if opcode_row is None:
            raise OpKindTableError(
                f"explicit_release_operand opcode {opcode!r} is not a known OpCode"
            )
        if opcode in seen:
            raise OpKindTableError(f"duplicate explicit_release_operand row: {opcode}")
        seen.add(opcode)
        operand = row.get("operand")
        if operand in {"all", "last"}:
            continue
        if isinstance(operand, bool) or not isinstance(operand, int) or operand < 0:
            raise OpKindTableError(
                f"explicit_release_operand {opcode}: 'operand' must be \"all\", "
                f'"last", or a non-negative operand index, got {operand!r}'
            )
        ownership = opcode_row.get("operand_ownership")
        if not isinstance(ownership, list):
            raise OpKindTableError(
                f"explicit_release_operand {opcode}: numeric operand {operand} "
                "requires a fixed per-position operand_ownership list"
            )
        if operand >= len(ownership):
            raise OpKindTableError(
                f"explicit_release_operand {opcode}: operand index {operand} "
                f"is out of range for {len(ownership)} declared operands"
            )


def _validate_terminators(data: dict) -> None:
    """Structurally validate the ``[[terminator]]`` per-terminator operand
    ownership (design 27 §2.4, fail-loud). Each row classifies one ``Terminator``
    enum variant's two operand categories (``direct`` / ``branch_arg``) as a
    ``_TERMINATOR_OWNERSHIP_LEAVES`` value. The section MUST be EXHAUSTIVE over
    the ``Terminator`` enum (a new variant unclassified is a generation-time
    failure — the kill for a terminator silently inheriting a transfer/borrow
    assumption, mirroring the [[opcode]] exhaustiveness discipline)."""
    rows = data.get("terminator", [])
    if not isinstance(rows, list) or not rows:
        raise OpKindTableError("table has no [[terminator]] rows")
    seen: set[str] = set()
    for row in rows:
        name = row.get("name")
        if not isinstance(name, str) or not name:
            raise OpKindTableError(f"[[terminator]] row missing 'name': {row}")
        if name in seen:
            raise OpKindTableError(f"duplicate [[terminator]] name: {name}")
        seen.add(name)
        for col in ("direct", "branch_arg"):
            leaf = row.get(col)
            if leaf not in _TERMINATOR_OWNERSHIP_LEAVES:
                raise OpKindTableError(
                    f"terminator {name}: {col!r} must be one of "
                    f"{sorted(_TERMINATOR_OWNERSHIP_LEAVES)}, got {leaf!r}"
                )
    source = tir_path("blocks.rs").read_text(encoding="utf-8")
    variants = set(parse_rust_enum_variants(source, "Terminator"))
    if seen != variants:
        raise OpKindTableError(
            "[[terminator]] must be EXHAUSTIVE over the Terminator enum "
            "(an unclassified variant would silently inherit a transfer/borrow "
            "assumption in drop_insertion's transfer carve-out): "
            f"table-only={sorted(seen - variants)} "
            f"enum-only={sorted(variants - seen)}"
        )


__all__ = [
    name
    for name in globals()
    if name in {"OpKindTableError", "load_table", "_opcode_role_members"}
    or name.startswith("_validate")
    or name.startswith("_frontend")
]
