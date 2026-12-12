"""SerializationMixin: the IR -> JSON op emitter (map_ops_to_json) and its
string-split scalarization/fusion helpers.

Move-only extraction from frontend/__init__.py (F1 phase 1). This is the
largest single seam in the generator: map_ops_to_json walks the emitted MoltOp
stream and produces the JSON IR consumed by the backend. self.<method>/<attr>
references resolve through the SimpleTIRGenerator MRO at runtime; the
GeneratorMixinBase (the generated protocol) gives them static checking.
"""

from __future__ import annotations

from molt import compiled_symbols
from molt.frontend.lowering.op_kinds_generated import (
    SIMPLEIR_FUNCTION_REFERENCE_KINDS,
    FrontendOpKind,
    WireKinds,
    WireOpKind,
    validate_frontend_kind,
    validate_serialized_kind,
)

from collections.abc import Mapping
from typing import (
    TYPE_CHECKING,
    Any,
    Literal,
    cast,
)

from molt.compiler_analysis.python_binding_flow import frame_locals_exposed
from molt.frontend._types import _MOLT_CLOSURE_PARAM, ClassId, MoltOp, MoltValue
from molt.frontend.module_publication import (
    FunctionAssemblyMetadata,
    inspect_source_module_publication,
    operation_string_operands,
    parse_source_module_publication,
)
from molt.frontend.lowering.serialization_basic_ops import SerializationBasicOpsMixin
from molt.frontend.lowering.serialization_collection_ops import (
    SerializationCollectionOpsMixin,
)
from molt.frontend.lowering.serialization_context import (
    SerializationContext,
    SimpleIROp,
)
from molt.frontend.lowering.serialization_exception_ops import (
    SerializationExceptionOpsMixin,
)
from molt.frontend.lowering.serialization_function_ops import (
    SerializationFunctionOpsMixin,
)
from molt.frontend.lowering.serialization_loop_string_async_ops import (
    SerializationLoopStringAsyncOpsMixin,
)
from molt.frontend.lowering.serialization_object_attr_ops import (
    SerializationObjectAttrOpsMixin,
)

if TYPE_CHECKING:
    from molt.source_callable_bodies import SourceCallableBody, SourceFrameTemplate


_MAP_OPS_TO_JSON_KINDS_1: frozenset[FrontendOpKind] = frozenset({"ret_void", "ret"})
_STRING_SPLIT_REWRITE_INPUTS: frozenset[WireOpKind] = frozenset(
    {WireKinds.STRING_SPLIT, WireKinds.STRING_SPLIT_FIELD}
)
_FUSE_STRING_SPLIT_FIELD_CONSUMERS_JSON_KINDS_1: frozenset[WireOpKind] = frozenset(
    {"const", "const_bool"}
)


class SerializationMixin(
    SerializationBasicOpsMixin,
    SerializationFunctionOpsMixin,
    SerializationExceptionOpsMixin,
    SerializationObjectAttrOpsMixin,
    SerializationCollectionOpsMixin,
    SerializationLoopStringAsyncOpsMixin,
):
    @staticmethod
    def _require_async_poll_target(kind: FrontendOpKind, target: Any) -> str:
        if not isinstance(target, str) or not target:
            raise ValueError(
                f"{kind} requires a nonempty table-addressable task target symbol; "
                f"got {target!r}"
            )
        return target

    def _serialization_field_offset(
        self, expected_class: ClassId, attr: str
    ) -> int | None:
        """The field offset of the class the op was emitted for (frozen facts)."""
        class_info = self.classes.get(expected_class)
        if class_info is None:
            return None
        return class_info.layout.offset(attr)

    @staticmethod
    def _serialization_control_value(op: MoltOp) -> int:
        raw = op.args[0]
        if isinstance(raw, bool):
            return int(raw)
        if isinstance(raw, int):
            return raw
        if isinstance(raw, str):
            text = raw.strip()
            if text.startswith(("+", "-")):
                sign = text[0]
                digits = text[1:]
                if digits.isdigit():
                    return int(f"{sign}{digits}")
            elif text.isdigit():
                return int(text)
        raise RuntimeError(
            f"Control-flow op {op.kind} requires int label, got {raw!r} ({type(raw).__name__})"
        )

    @staticmethod
    def _scalarize_string_split_fields_json(
        json_ops: list[SimpleIROp],
    ) -> list[SimpleIROp]:
        const_ints: dict[str, int] = {}
        const_nones: set[str] = set()
        const_strings: dict[str, str] = {}

        class SplitCandidate:
            def __init__(self, op_index: int, hay: str, sep: str, region: int) -> None:
                self.op_index: int = op_index
                self.hay: str = hay
                self.sep: str = sep
                self.region: int = region
                self.alias_op_indexes: set[int] = set()
                self.index_values_by_op_index: dict[int, int] = {}
                self.unsafe: bool = False

        candidates: dict[str, SplitCandidate] = {}
        alias_to_split: dict[str, tuple[str, int]] = {}
        local_to_split: dict[str, tuple[str, int]] = {}
        split_locals_crossing_control: dict[str, str] = {}
        local_to_const_string: dict[str, tuple[str, int]] = {}
        current_region = 0
        control_depth = 0
        arg_user_kinds: dict[str, set[WireOpKind]] = {}
        for op in json_ops:
            kind = op.get("kind")
            args = op.get("args")
            if not isinstance(kind, str) or not isinstance(args, list):
                continue
            for arg in args:
                if isinstance(arg, str):
                    arg_user_kinds.setdefault(arg, set()).add(kind)
        cleanup_load_outputs = {
            out
            for op in json_ops
            if op.get("kind") == WireKinds.LOAD_VAR
            and isinstance((out := op.get("out")), str)
            and arg_user_kinds.get(out, set()).issubset({"del_boundary"})
        }
        control_boundary_kinds: set[WireOpKind] = {
            "if",
            "else",
            "end_if",
            "jump",
            "label",
            "loop_start",
            "loop_index_start",
            "loop_index_next",
            "loop_break_if_true",
            "loop_break_if_false",
            "loop_break_if_exception",
            "loop_break",
            "loop_continue",
            "loop_end",
        }

        def split_root(name: Any) -> str | None:
            if not isinstance(name, str):
                return None
            if name in candidates:
                candidate = candidates[name]
                return name if candidate.region == current_region else None
            alias = alias_to_split.get(name)
            if alias is None:
                return None
            root, region = alias
            return root if region == current_region else None

        def invalidate_branch_locals(depth: int) -> None:
            for var, (root, assigned_depth) in list(local_to_split.items()):
                if assigned_depth >= depth:
                    split_locals_crossing_control[var] = root
                    local_to_split.pop(var, None)
            for var, (_value, assigned_depth) in list(local_to_const_string.items()):
                if assigned_depth >= depth:
                    local_to_const_string.pop(var, None)

        def invalidate_loop_crossing_locals() -> None:
            for var, (root, _assigned_depth) in local_to_split.items():
                split_locals_crossing_control[var] = root
            local_to_split.clear()
            local_to_const_string.clear()

        for op_index, op in enumerate(json_ops):
            kind = op.get("kind")
            if kind in control_boundary_kinds:
                current_region += 1
                alias_to_split.clear()
                if kind == WireKinds.IF:
                    control_depth += 1
                elif kind == WireKinds.ELSE:
                    invalidate_branch_locals(control_depth)
                elif kind == WireKinds.END_IF:
                    invalidate_branch_locals(control_depth)
                    control_depth = max(0, control_depth - 1)
                else:
                    invalidate_loop_crossing_locals()
            out = op.get("out")
            if kind == WireKinds.CONST and isinstance(out, str):
                value = op.get("value")
                if isinstance(value, int) and not isinstance(value, bool):
                    const_ints[out] = value
                if isinstance(value, str):
                    const_strings[out] = value
                args = op.get("args")
                if (
                    value is None
                    and isinstance(args, list)
                    and args
                    and isinstance(args[0], int)
                    and not isinstance(args[0], bool)
                ):
                    const_ints[out] = args[0]
                continue
            if kind == WireKinds.CONST_STR and isinstance(out, str):
                s_value = op.get("s_value")
                if isinstance(s_value, str):
                    const_strings[out] = s_value
                continue
            if kind == WireKinds.CONST_NONE and isinstance(out, str):
                const_nones.add(out)
                continue
            if kind == WireKinds.STRING_SPLIT and isinstance(out, str):
                args = op.get("args")
                if (
                    isinstance(args, list)
                    and len(args) == 2
                    and isinstance(args[1], str)
                    and args[1] in const_strings
                    and args[1] not in const_nones
                ):
                    candidates[out] = SplitCandidate(
                        op_index, args[0], args[1], current_region
                    )
                continue
            if kind == WireKinds.STORE_VAR:
                args = op.get("args")
                var = op.get("var")
                root = (
                    split_root(args[0])
                    if isinstance(args, list) and len(args) == 1
                    else None
                )
                if root is not None and isinstance(var, str):
                    local_to_split[var] = (root, control_depth)
                    split_locals_crossing_control.pop(var, None)
                    candidates[root].alias_op_indexes.add(op_index)
                elif isinstance(var, str):
                    local_to_split.pop(var, None)
                    split_locals_crossing_control.pop(var, None)
                if (
                    isinstance(var, str)
                    and isinstance(args, list)
                    and len(args) == 1
                    and isinstance(args[0], str)
                    and args[0] in const_strings
                ):
                    local_to_const_string[var] = (
                        const_strings[args[0]],
                        control_depth,
                    )
                elif isinstance(var, str):
                    local_to_const_string.pop(var, None)
                continue
            if kind == WireKinds.LOAD_VAR:
                var = op.get("var")
                if isinstance(var, str) and isinstance(out, str):
                    if out in cleanup_load_outputs:
                        continue
                    escaped_root = split_locals_crossing_control.get(var)
                    if escaped_root is not None and escaped_root in candidates:
                        candidates[escaped_root].unsafe = True
                    split_alias = local_to_split.get(var)
                    if split_alias is not None:
                        root, _assigned_depth = split_alias
                        alias_to_split[out] = (root, current_region)
                        candidates[root].alias_op_indexes.add(op_index)
                    const_string = local_to_const_string.get(var)
                    if const_string is not None:
                        const_strings[out] = const_string[0]
                continue

            args = op.get("args")
            if not isinstance(args, list):
                continue
            arg_roots = [split_root(arg) for arg in args]
            used_roots = {root for root in arg_roots if root is not None}
            if not used_roots:
                continue
            if kind == WireKinds.INDEX and len(args) >= 2 and arg_roots[0] is not None:
                root = arg_roots[0]
                index_value = const_ints.get(args[1])
                if index_value is not None and index_value >= 0:
                    candidates[root].index_values_by_op_index[op_index] = index_value
                    for other_root in used_roots - {root}:
                        candidates[other_root].unsafe = True
                else:
                    candidates[root].unsafe = True
                    for other_root in used_roots - {root}:
                        candidates[other_root].unsafe = True
            else:
                for root in used_roots:
                    candidates[root].unsafe = True

        replace_indexes: dict[int, SplitCandidate] = {}
        remove_indexes: set[int] = set()
        for root, candidate in candidates.items():
            if candidate.unsafe or not candidate.index_values_by_op_index:
                continue
            remove_indexes.add(candidate.op_index)
            remove_indexes.update(candidate.alias_op_indexes)
            for op_index in candidate.index_values_by_op_index:
                replace_indexes[op_index] = candidate

        if not remove_indexes and not replace_indexes:
            return json_ops

        rewritten: list[SimpleIROp] = []
        materialized_fields: dict[tuple[int, int], str] = {}
        for op_index, op in enumerate(json_ops):
            candidate = replace_indexes.get(op_index)
            if candidate is not None:
                args = op.get("args", [])
                output = op.get("out")
                field_key = (
                    candidate.op_index,
                    candidate.index_values_by_op_index[op_index],
                )
                existing_output = materialized_fields.get(field_key)
                if existing_output is None:
                    rewritten_op: SimpleIROp = {
                        "kind": "string_split_field",
                        "args": [candidate.hay, candidate.sep, args[1]],
                        "out": output,
                    }
                    if isinstance(output, str):
                        materialized_fields[field_key] = output
                else:
                    rewritten_op: SimpleIROp = {
                        "kind": "copy_var",
                        "args": [existing_output],
                        "out": output,
                    }
                if "source_line" in op:
                    rewritten_op["source_line"] = op["source_line"]
                if "col_offset" in op:
                    rewritten_op["col_offset"] = op["col_offset"]
                if "end_col_offset" in op:
                    rewritten_op["end_col_offset"] = op["end_col_offset"]
                rewritten.append(rewritten_op)
                continue
            if op_index in remove_indexes:
                if op.get("kind") == WireKinds.STRING_SPLIT:
                    validate_op: SimpleIROp = {
                        "kind": "string_split_validate",
                        "args": op.get("args", []),
                        "out": op.get("out"),
                    }
                    if "source_line" in op:
                        validate_op["source_line"] = op["source_line"]
                    if "col_offset" in op:
                        validate_op["col_offset"] = op["col_offset"]
                    if "end_col_offset" in op:
                        validate_op["end_col_offset"] = op["end_col_offset"]
                    rewritten.append(validate_op)
                continue
            rewritten.append(op)
        return rewritten

    @staticmethod
    def _fuse_string_split_field_consumers_json(
        json_ops: list[SimpleIROp],
    ) -> list[SimpleIROp]:
        const_strings: dict[str, str] = {}
        # Values provably equal to the integer 0 / boolean False at lowering time
        # (the `has_base` flag of a no-base `int(field)` is a CONST_BOOL False).
        const_falsey: set[str] = set()
        use_counts: dict[str, int] = {}
        split_fields_by_out: dict[str, tuple[int, list[str]]] = {}

        for op_index, op in enumerate(json_ops):
            out = op.get("out")
            kind = op.get("kind")
            if kind == WireKinds.CONST_STR and isinstance(out, str):
                s_value = op.get("s_value")
                if isinstance(s_value, str):
                    const_strings[out] = s_value
            if kind in _FUSE_STRING_SPLIT_FIELD_CONSUMERS_JSON_KINDS_1 and isinstance(
                out, str
            ):
                value = op.get("value")
                if value in (0, False):
                    const_falsey.add(out)
            args = op.get("args")
            if isinstance(args, list):
                for arg in args:
                    if isinstance(arg, str):
                        use_counts[arg] = use_counts.get(arg, 0) + 1
            if kind == WireKinds.STRING_SPLIT_FIELD and isinstance(out, str):
                if isinstance(args, list) and len(args) == 3:
                    str_args = [arg for arg in args if isinstance(arg, str)]
                    if len(str_args) == 3:
                        split_fields_by_out[out] = (op_index, str_args)

        remove_indexes: set[int] = set()
        replace_ops: dict[int, SimpleIROp] = {}

        def copy_source_site(src: SimpleIROp, dst: SimpleIROp) -> None:
            if "source_line" in src:
                dst["source_line"] = src["source_line"]
            if "col_offset" in src:
                dst["col_offset"] = src["col_offset"]
            if "end_col_offset" in src:
                dst["end_col_offset"] = src["end_col_offset"]

        for op_index, op in enumerate(json_ops):
            args = op.get("args")
            if not isinstance(args, list):
                continue
            kind = op.get("kind")
            if (
                kind == WireKinds.LEN
                and len(args) == 1
                and isinstance(args[0], str)
                and use_counts.get(args[0], 0) == 1
            ):
                field = split_fields_by_out.get(args[0])
                if field is not None:
                    field_op_index, field_args = field
                    rewritten: SimpleIROp = {
                        "kind": "string_split_field_len",
                        "args": field_args,
                        "out": op.get("out"),
                    }
                    copy_source_site(op, rewritten)
                    replace_ops[op_index] = rewritten
                    remove_indexes.add(field_op_index)
                continue
            if kind == WireKinds.EQ and len(args) == 2:
                left, right = args
                field_var: str | None = None
                expected_var: str | None = None
                if (
                    isinstance(left, str)
                    and isinstance(right, str)
                    and right in const_strings
                    and use_counts.get(left, 0) == 1
                    and left in split_fields_by_out
                ):
                    field_var = left
                    expected_var = right
                elif (
                    isinstance(left, str)
                    and isinstance(right, str)
                    and left in const_strings
                    and use_counts.get(right, 0) == 1
                    and right in split_fields_by_out
                ):
                    field_var = right
                    expected_var = left
                if field_var is not None and expected_var is not None:
                    field_op_index, field_args = split_fields_by_out[field_var]
                    rewritten: SimpleIROp = {
                        "kind": "string_split_field_eq",
                        "args": [*field_args, expected_var],
                        "out": op.get("out"),
                    }
                    copy_source_site(op, rewritten)
                    replace_ops[op_index] = rewritten
                    remove_indexes.add(field_op_index)
                continue
            # int(s.split(sep)[k]) — parse the int directly from the field bytes,
            # eliminating the per-field `alloc_string`. `int_from_obj` args are
            # [value, base, has_base]; fire only when the field is read once here
            # and `has_base` is provably False (no explicit base ⇒ base 10, which
            # `string_split_field_to_int` matches byte-for-byte). The explicit-base
            # form keeps the materializing path (correct, just not specialized).
            if (
                kind == WireKinds.INT_FROM_OBJ
                and len(args) == 3
                and isinstance(args[0], str)
                and isinstance(args[2], str)
                and args[2] in const_falsey
                and use_counts.get(args[0], 0) == 1
                and args[0] in split_fields_by_out
            ):
                field_op_index, field_args = split_fields_by_out[args[0]]
                rewritten: SimpleIROp = {
                    "kind": "string_split_field_to_int",
                    "args": field_args,
                    "out": op.get("out"),
                }
                copy_source_site(op, rewritten)
                replace_ops[op_index] = rewritten
                remove_indexes.add(field_op_index)

        if not remove_indexes and not replace_ops:
            return json_ops

        rewritten_ops: list[SimpleIROp] = []
        for op_index, op in enumerate(json_ops):
            if op_index in remove_indexes:
                continue
            replacement = replace_ops.get(op_index)
            rewritten_ops.append(replacement if replacement is not None else op)
        return rewritten_ops

    def map_ops_to_json(
        self,
        ops: list[MoltOp],
        *,
        function_name: str | None = None,
        module_init_symbol: str | None = None,
    ) -> list[SimpleIROp]:
        diagnostic_function = function_name or "<direct>"
        json_ops: list[SimpleIROp] = []
        json_list_int_containers = set(getattr(self, "_list_int_containers", set()))
        function_owns_frame = self._function_needs_frame_trace(function_name)
        ctx = SerializationContext(
            json_ops=json_ops,
            json_list_int_containers=json_list_int_containers,
            function_name=function_name,
            module_init_symbol=module_init_symbol,
        )

        # Track json_ops start index for each MoltOp so we can inject
        # expression-level col_offset after the main serialization loop.
        _col_inject: list[tuple[int, MoltOp]] = []
        for op in ops:
            validate_frontend_kind(op.kind, diagnostic_function)
            serialized_start = len(json_ops)
            _col_inject.append((serialized_start, op))
            if self._serialize_basic_op(op, ctx):
                pass
            elif self._serialize_function_op(op, ctx):
                pass
            elif self._serialize_exception_op(op, ctx):
                pass
            elif self._serialize_object_attr_op(op, ctx):
                pass
            elif self._serialize_collection_op(op, ctx):
                pass
            elif not self._serialize_loop_string_async_op(op, ctx):
                raise ValueError(
                    f"function {diagnostic_function!r}: no serializer for registered op kind {op.kind!r}"
                )
            if op.metadata and "source_module_publication_boundary" in op.metadata:
                if op.metadata["source_module_publication_boundary"] is not True:
                    raise ValueError(
                        "source module publication boundary marker must be true"
                    )
                if (
                    function_name in self.funcs_map
                    and "source_module_publication" not in self.funcs_map[function_name]
                ):
                    raise ValueError("unowned source module publication boundary")
                if (
                    len(json_ops) != serialized_start + 1
                    or json_ops[-1].get("kind") != WireKinds.FRAME_LOCALS_SET
                ):
                    raise ValueError(
                        "source module publication boundary must serialize as one "
                        "frame_locals_set operation"
                    )
                json_ops[-1]["source_module_publication_boundary"] = op.metadata[
                    "source_module_publication_boundary"
                ]

        if (
            ops
            and ops[-1].kind not in _MAP_OPS_TO_JSON_KINDS_1
            and not function_owns_frame
        ):
            json_ops.append({"kind": "ret_void"})

        # Post-pass: inject expression-level col_offset/end_col_offset into
        # JSON dicts emitted by raising ops.  This is done after serialization
        # so we don't need to modify every json_ops.append site.
        for ci_idx, (start_idx, mop) in enumerate(_col_inject):
            end_idx = (
                _col_inject[ci_idx + 1][0]
                if ci_idx + 1 < len(_col_inject)
                else len(json_ops)
            )
            if end_idx > start_idx:
                if mop.class_frame is not None:
                    for entry in json_ops[start_idx:end_idx]:
                        entry["class_frame"] = mop.class_frame.body_code_symbol
                if mop.exception_source is not None:
                    for entry in json_ops[start_idx:end_idx]:
                        if entry["kind"] not in {
                            WireKinds.CHECK_EXCEPTION,
                            WireKinds.ASYNC_WORK_POLL,
                        }:
                            entry.setdefault("exception_source", mop.exception_source)
                last_entry = json_ops[end_idx - 1]
                if mop.source_line is not None:
                    for entry in json_ops[start_idx:end_idx]:
                        entry.setdefault("source_line", mop.source_line)
                        entry.setdefault(
                            "source_end_line", mop.source_end_line or mop.source_line
                        )
                if mop.col_offset is not None and "col_offset" not in last_entry:
                    last_entry["col_offset"] = mop.col_offset
                    if mop.end_col_offset is not None:
                        last_entry["end_col_offset"] = mop.end_col_offset

        active_source_line: int | None = None
        has_string_split = False
        for entry in json_ops:
            if not isinstance(entry, dict):
                continue
            kind = entry.get("kind")
            if kind in _STRING_SPLIT_REWRITE_INPUTS:
                has_string_split = True
            if kind == WireKinds.LINE:
                value = entry.get("value")
                if isinstance(value, int) and value > 0:
                    active_source_line = value
                    entry.setdefault("source_line", value)
                continue
            if active_source_line is not None:
                entry.setdefault("source_line", active_source_line)

        # The emitted wire kinds determine whether either rewrite can apply.
        # Reuse the source-line walk above to admit the two passes.
        if has_string_split:
            json_ops = self._scalarize_string_split_fields_json(json_ops)
            json_ops = self._fuse_string_split_field_consumers_json(json_ops)
        for entry in json_ops:
            validate_serialized_kind(entry["kind"], diagnostic_function)
        return json_ops

    def _ensure_code_slots_init(self) -> None:
        if self.code_slots_emitted:
            return
        self.code_slots_emitted = True
        count = len(self.func_code_ids)
        init_op = MoltOp(
            kind="CODE_SLOTS_INIT",
            args=[count],
            result=MoltValue("none"),
        )
        ops = self.funcs_map.get("molt_main", {}).get("ops")
        if ops is not None:
            ops.insert(0, init_op)

    def _reject_bodiless_local_references(
        self, funcs_json: list[dict[str, Any]]
    ) -> None:
        """Every symbol this module claimed and some op names has a body."""
        defined = {function["name"] for function in funcs_json}
        if self.source_callable_bodies is None:
            read_strings = operation_string_operands
        else:
            from molt.source_callable_bodies import string_operands

            read_strings = string_operands

        missing = [
            f"{function['name']} op {index} {kind} -> {target}"
            for function in funcs_json
            for index, kind, _, target in read_strings(function)
            if kind in SIMPLEIR_FUNCTION_REFERENCE_KINDS
            and target in self.func_symbol_names
            and target not in defined
            and not (target in self.declaration_only_symbols and kind == "func_new")
        ]
        if missing:
            suffix = ", ..." if len(missing) > 8 else ""
            raise ValueError(
                "module lowering references local functions without bodies: "
                + ", ".join(missing[:8])
                + suffix
            )

    def to_json(
        self,
        *,
        scope: Literal["program", "module"] = "program",
        publish_source_frames: bool = False,
        external_code_declarations: Mapping[str, int] | None = None,
    ) -> dict[str, Any]:
        if scope not in {"program", "module"}:
            raise ValueError(f"unsupported IR serialization scope: {scope}")
        module_init_symbol = (
            compiled_symbols.module_init_symbol(self.module_name)
            if scope == "module"
            else None
        )
        if scope == "program":
            self._ensure_code_slots_init()
        funcs_json: list[dict[str, Any]] = []
        function_metadata: dict[str, FunctionAssemblyMetadata] = {}
        source_frames: dict[str, tuple[SourceCallableBody, SourceFrameTemplate]] = {}
        frame_exposed = frame_locals_exposed(
            self.target_python, self._frame_locals_writer()
        )
        # DETERMINISM: sort to ensure stable output regardless of dict insertion order
        for name, data in sorted(self.funcs_map.items()):
            if external_code_declarations is not None and name == "molt_main":
                if data["ops"]:
                    raise ValueError(
                        "body supplier emitted a Python module initializer"
                    )
                continue
            source_body = data.get("source_callable_body")
            frame = (
                source_body.direct_frame()
                if source_body is not None
                and (publish_source_frames or source_body.nested is not None)
                else None
            )
            if frame is not None and source_body is not None:
                source_frames[name] = (source_body, frame)
                json_ops = None
            elif source_body is None:
                json_ops = self.map_ops_to_json(
                    data["ops"],
                    function_name=name,
                    module_init_symbol=module_init_symbol,
                )
            else:
                json_ops = cast(list[SimpleIROp], source_body.materialize_ops(name))
            func_entry: dict[str, Any] = {
                "name": module_init_symbol
                if name == "molt_main" and module_init_symbol is not None
                else name,
                "params": list(data["params"]),
                "return_abi": data["return_abi"],
                "ops": json_ops,
            }
            # The module that owns a function travels with it; no consumer
            # parses it back out of the symbol. A program-scope ``molt_main``
            # is the program entry and belongs to no module.
            if name != "molt_main" or module_init_symbol is not None:
                func_entry["module"] = self.module_name
                if self.c_glue_module:
                    func_entry["execution_kind"] = "native"
            if self._function_binds_homes(name):
                # A synchronous frame's entry adopts every Python argument: its
                # prologue moves each into the argument's home. The closure
                # transport parameter stays borrowed. Backends derive the
                # function object's entry custody from this declaration.
                custody = [
                    "borrowed" if param == _MOLT_CLOSURE_PARAM else "transferred"
                    for param in data["params"]
                ]
                # The wire contract omits all-borrowed custody, including
                # zero-argument entries and closure-only functions. Their
                # homes still own local bindings, but entry transfers none.
                if "transferred" in custody:
                    func_entry["parameter_custody"] = custody
            metadata: FunctionAssemblyMetadata = {}
            if source_body is not None and (publish_source_frames or frame is not None):
                metadata["source_callable_body"] = True
            if declaration := self.callable_declarations.get(name):
                metadata["callable_declaration"] = declaration
            if "gpu_body_origin" in data:
                metadata["gpu_body_origin"] = dict(data["gpu_body_origin"])
            if "source_module_publication" in data:
                boundaries = []
                assert json_ops is not None
                for index, op in enumerate(json_ops):
                    if "source_module_publication_boundary" in op:
                        if op.pop("source_module_publication_boundary") is not True:
                            raise ValueError(
                                "source module publication boundary marker must be true"
                            )
                        boundaries.append(index)
                if len(boundaries) != 1:
                    raise ValueError(
                        "source module init must retain exactly one native publication boundary"
                    )
                metadata["source_module_publication"] = {
                    "publication": parse_source_module_publication(
                        data["source_module_publication"]
                    ),
                    "boundary_index": boundaries[0],
                }
                inspect_source_module_publication(func_entry, metadata)
            if name in self.module_chunk_symbols:
                func_entry["execution_context"] = "inherited"
                # A module-body chunk runs once: the backend optimizes it for
                # size and keeps its values boxed (`CodeTemperature::Cold`).
                func_entry["code_temperature"] = "cold"
            elif frame is not None or any(
                op.get("kind") == WireKinds.TRACE_ENTER_SLOT for op in json_ops or ()
            ):
                func_entry["execution_context"] = "local"
            # Before 3.13 an observer can close a suspended generator through
            # its frame. The poll must keep its continuation if a bracket survives.
            if frame_exposed or (
                self.target_python < (3, 13)
                and (
                    WireKinds.STATE_YIELD in frame.kinds
                    if frame
                    else any(
                        op.get("kind") == WireKinds.STATE_YIELD for op in json_ops or ()
                    )
                )
            ):
                func_entry["frame_locals_exposed"] = True
            if (sites := self.initializer_sites.get(name)) is not None:
                runtime_calls = [
                    site for site in sites if site not in self.direct_constructions
                ]
                if runtime_calls:
                    # A runtime class call enters the generic body unseen.
                    self.constructor_fallbacks.setdefault(name, []).append(
                        f"{self.module_name}:{name}: unseen callers may enter "
                        f"the initializer: the construction at line "
                        f"{runtime_calls[0][0]} keeps the runtime class call"
                    )
                else:
                    func_entry["entries_resolved"] = True
            if name in self.constructor_fallbacks:
                metadata["constructor_fallbacks"] = list(
                    self.constructor_fallbacks[name]
                )
            if name == "molt_main" and self.is_entry_module:
                metadata["app_callable_bindings"] = [
                    dict(self.app_callable_bindings[binding_name])
                    for binding_name in sorted(self.app_callable_bindings)
                ]
            # Always emit param_types so the backend creates Cranelift block
            # params for function arguments. Without this, parameters are
            # uninitialized (read as 0x0 = float +0.0 in NaN-boxing).
            explicit_types = list(data.get("param_types") or [])
            if data["params"]:
                if len(explicit_types) < len(data["params"]):
                    explicit_types.extend(
                        ["i64"] * (len(data["params"]) - len(explicit_types))
                    )
                func_entry["param_types"] = explicit_types
            if self.source_path:
                func_entry["source_file"] = self.source_path
            if frame is not None:
                from molt.source_callable_bodies import (
                    PublishedSourceFunction,
                    SourceAssemblyFacts,
                )

                func_entry = PublishedSourceFunction(
                    func_entry,
                    frame.bind(name),
                    SourceAssemblyFacts(
                        frame.entry_value,
                        frame.tail_len + 1,
                        tuple(sorted(frame.kinds)),
                        (
                            (0, WireKinds.TRACE_ENTER_SLOT, None, name),
                            *frame.string_operands,
                        ),
                    ),
                )
            funcs_json.append(func_entry)
            if metadata:
                function_metadata[func_entry["name"]] = metadata
        if self.declaration_only_symbols and scope != "module":
            raise ValueError("declaration-only bodies require integrated module scope")
        for symbol in sorted(self.declaration_only_symbols):
            function_metadata[symbol] = {
                "callable_declaration": self.callable_declarations[symbol],
                "declaration_only": True,
            }
        self._reject_bodiless_local_references(funcs_json)
        from molt.frontend.lowering.frame_locations import publish_frame_locations

        publication_anchors = {
            function["name"]: function["ops"][publication["boundary_index"]]
            for function in funcs_json
            if (
                publication := function_metadata.get(function["name"], {}).get(
                    "source_module_publication"
                )
            )
            is not None
        }
        external_locations = publish_frame_locations(
            funcs_json,
            module_code_symbol=module_init_symbol or "molt_main",
            source_frames=source_frames,
            external_declarations=external_code_declarations,
        )
        # A selected parent already contains its nested code and class
        # location tables. Attach those exact executables after location binding.
        for body, _ in source_frames.values():
            if body.nested is None:
                continue
            for child in body.nested.functions:
                symbol = child["name"]
                if (
                    symbol in function_metadata
                    or symbol in self.funcs_map
                    or symbol not in self.func_code_ids
                ):
                    raise ValueError("nested source body has no unique code slot")
                function_metadata[symbol] = body.nested.declarations[symbol].metadata(
                    child
                )
                funcs_json.append(child)
        for function in funcs_json:
            if function["name"] in publication_anchors:
                function_metadata[function["name"]]["source_module_publication"][
                    "boundary_index"
                ] = next(
                    index
                    for index, op in enumerate(function["ops"])
                    if op is publication_anchors[function["name"]]
                )
        if external_code_declarations is not None:
            if set(external_code_declarations) != {
                function["name"] for function in funcs_json
            }:
                raise ValueError("body supplier emitted an unissued code owner")
            return {
                "functions": funcs_json,
                "external_code_locations": external_locations,
            }
        return {
            "functions": funcs_json,
            "function_metadata": function_metadata,
            "code_slots": {
                module_init_symbol
                if symbol == "molt_main" and module_init_symbol is not None
                else symbol: code_id
                for symbol, code_id in self.func_code_ids.items()
            },
        }
