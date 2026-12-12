"""Resolve source relocations against the module's declaration authorities.

The issuer selected the live operand, binding origin, reaching store, source
position and exceptional edge. Only the module owner knows which declarations
have a stamp, an admissible constructor or a reserved machine entry.
"""

from __future__ import annotations

import ast
from typing import Any, cast

from molt.compiler_analysis.python_source_keys import (
    PythonSourceKey,
    guarded_declaration_origin,
)
from molt.frontend._mixin_base import GeneratorMixinBase
from molt.frontend._types import BuiltinClass, ClassId, MoltOp, MoltValue
from molt.frontend.class_model import (
    ConstructorPlan,
    Member,
    guarded_initializer_candidate,
)
from molt.frontend.lowering.op_kinds_generated import FrontendKinds, WireKinds
from molt.frontend.lowering.serialization_context import SerializationContext
from molt.frontend.lowering.symbol_naming import callable_candidate
from molt.frontend.visitors.call_dispatch_named import construction_entry
from molt.frontend.visitors.call_method_dispatch import inline_stores_proven
from molt.source_callable_bodies import (
    DeclarationCall,
    ReceiverField,
    SourceCallableBody,
)

type Row = dict[str, Any]


def _serialize(generator: GeneratorMixinBase, *parts: MoltOp) -> list[Row]:
    ctx = SerializationContext([], set(), generator.current_func_name)
    for op in parts:
        if not (
            generator._serialize_basic_op(op, ctx)
            or generator._serialize_function_op(op, ctx)
            or generator._serialize_object_attr_op(op, ctx)
        ):
            raise ValueError(f"unhandled declaration relocation {op.kind}")
    return cast(list[Row], ctx.json_ops)


def _field(
    generator: GeneratorMixinBase,
    site: ReceiverField,
    owner: ClassId,
    definition: str,
    exact: bool,
    op: Row,
) -> list[Row]:
    if (
        op["kind"]
        not in (WireKinds.GET_ATTR_GENERIC_OBJ, WireKinds.SET_ATTR_GENERIC_OBJ)
        or op["s_value"] != site.attribute
    ):
        raise ValueError("source field relocation does not name its attribute")
    store = op["kind"] == WireKinds.SET_ATTR_GENERIC_OBJ
    obj, *value = (MoltValue(arg) for arg in op["args"])
    out = MoltValue("none" if store else op["out"])
    if exact:
        return _serialize(
            generator,
            MoltOp(
                FrontendKinds.SETATTR if store else FrontendKinds.GETATTR,
                [obj, site.attribute, *value, owner],
                out,
            ),
        )
    version = MoltValue(site.scratch, type_hint="int")
    return _serialize(
        generator,
        MoltOp(FrontendKinds.CONST, [generator.classes[owner].layout_version], version),
        MoltOp(
            FrontendKinds.GUARDED_SETATTR if store else FrontendKinds.GUARDED_GETATTR,
            [obj, version, site.attribute, *value, owner],
            out,
            {"class_definition": definition},
        ),
    )


def _guard(target: str, definition: str | None, op: Row) -> list[Row]:
    if op["kind"] != WireKinds.CALL_FUNC:
        raise ValueError("source call relocation lost its positional operands")
    if definition is None:
        op["kind"] = WireKinds.CALL_GUARDED
    else:
        op["kind"] = WireKinds.CALL_CLASS_CANDIDATE
        op["class_definition"] = definition
    op["s_value"] = target
    return [op]


def _allocation(
    generator: GeneratorMixinBase,
    site: DeclarationCall,
    owner: ClassId,
    init: Member | None,
    op: Row,
) -> list[Row]:
    if op["kind"] != WireKinds.CALL_FUNC or len(op["args"]) - 1 != site.positional:
        raise ValueError("source constructor relocation lost its positional operands")
    ref, *args = (MoltValue(arg) for arg in op["args"])
    result = MoltValue(op["out"])
    facts = generator._object_new_bound_metadata(
        site.call[0], owner, generator.classes[owner]
    )
    parts = [MoltOp(FrontendKinds.OBJECT_NEW_BOUND, [ref], result, facts)]
    if init is not None:
        assert init.symbol is not None
        facts["initializer"] = init.symbol
        generator.direct_constructions.add(site.call)
        inline = init.inline
        # Only field projections already proved by the declaration can bind
        # directly. Other initializers enter their compiled body.
        if (
            inline is not None
            and inline.init_assigns is not None
            and all(isinstance(expr, ast.Name) for _, expr in inline.init_assigns)
            and inline_stores_proven(
                generator,
                owner,
                list(inline.init_assigns),
                list(inline.params),
                len(args),
            )
        ):
            values = dict(zip(inline.params, [result, *args], strict=True))
            for field, expr in inline.init_assigns:
                assert isinstance(expr, ast.Name)
                parts.append(
                    MoltOp(
                        FrontendKinds.SETATTR,
                        [result, field, values[expr.id], owner],
                        MoltValue("none"),
                    )
                )
        else:
            parts.append(
                MoltOp(
                    FrontendKinds.CALL,
                    [init.symbol, result, *args],
                    MoltValue(site.scratch, type_hint="None"),
                )
            )
            if (writer := generator._instance_class_writer()) is not None:
                generator.constructor_fallbacks.setdefault(
                    generator.current_func_name, []
                ).append(
                    f"{generator.module_name}:{site.call[0]} {owner.qualname}(): result declared, not exact: __class__ may be assigned at {writer}"
                )
    return _serialize(generator, *parts)


def bind_declarations(
    generator: GeneratorMixinBase,
    body: SourceCallableBody,
    receiver_class: ClassId | None,
) -> SourceCallableBody:
    facts = generator.python_binding_index
    classes = generator._class_index
    if body.nested is not None or not (body.calls or body.fields):
        return body
    rows: dict[int, list[Row]] = {}
    ops: list[Row] = []

    def operation(index: int) -> Row:
        # Keep the opaque frame when no declaration binds. Initializer
        # diagnostics follow evaluation order, including declined calls.
        nonlocal ops
        if not ops:
            ops = body.source_ops()
        if not 0 < index < len(ops) or index in rows:
            raise ValueError("invalid declaration relocation")
        return ops[index]

    results: dict[PythonSourceKey, ClassId] = {}
    for call in body.calls:
        fact = facts.expression_fact_at(call.read) if facts is not None else None
        if fact is None:
            continue
        if (
            call.positional is not None
            and (target := callable_candidate(generator, fact)) is not None
        ):
            rows[call.row] = _guard(target, None, operation(call.row))
            continue
        if classes is None:
            continue
        owner = classes.class_of_read(fact, call.binding)
        if owner is not None and (view := generator.classes.get(owner)) is not None:
            plan = view.constructor
            entry = (
                construction_entry(generator, owner, call.positional)
                if isinstance(plan, ConstructorPlan)
                else plan.reason
            )
            if not isinstance(entry, str):
                rows[call.row] = _allocation(
                    generator, call, owner, entry, operation(call.row)
                )
                results[call.call] = owner
                continue
            generator.constructor_fallbacks.setdefault(
                generator.current_func_name, []
            ).append(
                f"{generator.module_name}:{call.call[0]} {owner.qualname}(): runtime class call: {entry}"
            )
        if call.positional is None:
            continue
        origin = guarded_declaration_origin(fact.result.source_origins)
        if (
            origin is not None
            and (candidate_id := classes.definitions.get(origin)) is not None
            and (view := generator.classes.get(candidate_id)) is not None
            and (candidate := guarded_initializer_candidate(view)) is not None
        ):
            rows[call.row] = _guard(
                candidate.initializer_code,
                candidate.class_definition,
                operation(call.row),
            )
    for field in body.fields:
        if field.constructor is not None:
            owner = results.get(field.constructor)
            exact = generator._instance_class_writer() is None
        else:
            # An annotation on an ordinary parameter describes no entry
            # protocol. Only a method descriptor selects the guarded layout.
            owner = receiver_class
            if owner is None:
                continue
            receiver = generator.locals.get(body.parameters[0])
            exact = (
                not body.live_frame
                and generator._exact_class_for_value(receiver, fields=True) == owner
                and generator._instance_class_writer() is None
            )
        if (
            owner is None
            or (definition := generator._class_layout_definition(owner)) is None
        ):
            continue
        view = generator.classes[owner]
        if (
            view.layout.field(field.attribute) is None
            or generator._class_is_exception_subclass(owner)
            or BuiltinClass("type") in view.bases
        ):
            continue
        exact = exact and field.attribute in (generator._exact_field_slots(owner) or {})
        rows[field.row] = _field(
            generator, field, owner, definition, exact, operation(field.row)
        )
    return body.bind_rows(ops, rows)
