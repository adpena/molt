"""ComprehensionMixin: list/set/dict comprehension + generator-expression
lowering (F1 decomposition).

Move-only extraction from frontend/__init__.py (F1 phase). Covers visit_ListComp,
visit_SetComp, visit_DictComp, and visit_GeneratorExp, plus the owned
comprehension materialization helpers for inline/range/list/set/dict lowering.
Shared pattern recognizers, scope/free-var collectors, and generator framing
remain on sibling mixins and resolve through the MRO via ``self.<method>``.
"""

from __future__ import annotations

from molt.frontend.lowering.op_kinds_generated import FrontendKinds, FrontendOpKind

import ast
from typing import (
    Any,
    Callable,
    Sequence,
    cast,
)

from molt.frontend._mixin_base import GeneratorMixinBase
from molt.frontend._types import (
    GEN_CONTROL_SIZE,
    MoltOp,
    MoltValue,
    ScratchCell,
    TypeHint,
)
from molt.frontend.diagnostics import FrontendDiagnostic as Diagnostic
from molt.frontend.diagnostics import FrontendRejection
from molt.frontend.sema import stateful_function_frame_plan
from molt.compiler_analysis.python_function_kind import FunctionKind
from molt.target_python_policy import TargetPythonFeature, target_python_has


class ComprehensionMixin(GeneratorMixinBase):
    _list_int_containers: set[str]

    def visit_ListComp(self, node: ast.ListComp) -> Any:
        if not self._lexical_dependencies().expression_contains_await(node):
            simple_range = self._match_simple_range_list_comp(node)
            if simple_range is not None:
                return self._emit_range_list(*simple_range)
            fill_value = self._match_const_int_range_list_comp(node)
            if fill_value is not None:
                return self._emit_const_int_range_list_comp(node, fill_value)
            fill_node = self._match_const_range_list_comp(node)
            if fill_node is not None:
                return self._emit_const_range_list_comp(node, fill_node)
        return self._emit_inline_list_comp(node)

    def visit_SetComp(self, node: ast.SetComp) -> Any:
        return self._emit_inline_set_comp(node)

    def visit_DictComp(self, node: ast.DictComp) -> Any:
        return self._emit_inline_dict_comp(node)

    def visit_GeneratorExp(self, node: ast.GeneratorExp) -> Any:
        # An async generator expression is legal in any scope: building it
        # awaits nothing. Its outermost iterable runs in the enclosing scope,
        # where visit_Await enforces placement.
        async_needed = self._lexical_dependencies().summary(node).contains_await or any(
            comp.is_async for comp in node.generators
        )
        # Both protocols acquire the outer iterator once, before the generator
        # escapes. CPython 3.15 keeps the original iterable in .0 and carries
        # the prepared iterator separately, on the suspended operand stack.
        keeps_outer_iterable = target_python_has(
            self.target_python, TargetPythonFeature.GENEXPR_KEEPS_OUTER_ITERABLE
        )
        func_symbol = self._genexpr_symbol()
        poll_func_name = f"{func_symbol}_poll"
        outer = node.generators[0]
        outer_value = self.visit(outer.iter)
        if outer_value is None:
            raise FrontendRejection(
                Diagnostic.OPERAND_VALUE,
                "Unsupported generator-expression outer iterable",
            )
        outer_iter = (
            self._emit_aiter(outer_value)
            if outer.is_async
            else self._emit_iter_new(outer_value)
        )
        outer_parameter = outer_value if keeps_outer_iterable else outer_iter
        cell_plan = self._callable_cell_plan(node)
        cell_vars = cell_plan.cellvars

        module_namedexpr_targets: set[str] = set()
        if self.current_func_name == "molt_main":
            module_namedexpr_targets = self._collect_namedexpr_targets_comprehension(
                node
            )
            if module_namedexpr_targets:
                self.module_global_mutations.update(module_namedexpr_targets)
                # Invalidate local SSA cache for walrus targets so that
                # subsequent reads at module scope re-read from the module
                # dict (which the genexpr writes to via global_decls).
                # Pop from both locals and globals — the compiler uses
                # whichever it finds first for module-scope name reads.
                for name in module_namedexpr_targets:
                    self.locals.pop(name, None)
                    self.globals.pop(name, None)
                    self.exact_locals.pop(name, None)
                    self.boxed_locals.pop(name, None)
        free_vars, free_var_hints, closure_val, has_closure = (
            self._capture_lexical_closure(
                self._lexical_dependencies().summary(node).body.lexical
            )
        )
        frame_plan = stateful_function_frame_plan(
            kind=FunctionKind.ASYNC_GENERATOR
            if async_needed
            else FunctionKind.GENERATOR,
            poll_symbol=poll_func_name,
            # .0 is the only Python parameter, including when the task also
            # owns the prepared iterator in a private slot.
            param_count=1,
            has_closure=has_closure,
            gen_control_size=GEN_CONTROL_SIZE,
        )
        yield_stmt = ast.Expr(value=ast.Yield(value=node.elt))
        body = self._build_comprehension_body(node.generators, [yield_stmt])
        assigned = self._collect_assigned_names(body)
        del_targets = self._collect_deleted_names(body)
        with self._function_state_scope():
            self.start_function(
                poll_func_name,
                stateful_frame_plan=frame_plan,
                python_first_arg=".0",
                params=["self"],
                compiler_params={"self"},
                type_facts_name=func_symbol,
            )
            self.current_method_first_param = None
            self.global_decls = set(module_namedexpr_targets)
            self.del_targets = del_targets
            self.scope_assigned = assigned - self.nonlocal_decls - self.global_decls
            self.unbound_check_names = set(self.scope_assigned)
            self.in_generator = True
            self.async_locals_base = frame_plan.async_locals_base
            if has_closure:
                self.async_closure_offset = frame_plan.async_closure_offset
                self.free_vars = {name: idx for idx, name in enumerate(free_vars)}
                self.free_var_hints = free_var_hints
            # Keep the capture prefix in task construction order. Only .0
            # appears as a parameter in the code object and f_locals.
            self.async_public_hints[".0"] = outer_parameter.type_hint or "Any"
            parameter_slot = self._async_local_offset(".0")
            iterator_slot = (
                self._new_async_internal_slot()
                if keeps_outer_iterable
                else parameter_slot
            )
            self.emit(MoltOp(kind="STATE_SWITCH", args=[], result=MoltValue("none")))
            self._prebox_scope_cell_vars(
                cell_plan.captured, private_cells=cell_plan.private
            )
            self._publish_python_frame_context()
            self._push_qualname("<genexpr>", True)
            try:
                iterator = self._reload_async_value(iterator_slot, outer_iter.type_hint)
                (outer_loop,) = body
                if isinstance(outer_loop, ast.AsyncFor):
                    self._visit_async_for(outer_loop, iterator=iterator)
                else:
                    assert isinstance(outer_loop, ast.For)
                    self._visit_for(outer_loop, iterator=iterator)
            finally:
                self._pop_qualname()
            self._emit_implicit_return(node)
            closure_size = self._seal_stateful_frame(frame_plan)
            locals_layout = self._stateful_locals_layout(
                frame_plan,
                [".0"],
                free_vars,
                prepared_iterator_offset=iterator_slot
                if keeps_outer_iterable
                else None,
            )
        callable_val = MoltValue(
            self.next_var(), type_hint=frame_plan.function_type_hint(closure_size)
        )
        if has_closure:
            assert closure_val is not None
        task_metadata = frame_plan.callable_task_metadata(closure_size)
        self.emit(
            MoltOp(
                kind="FUNC_NEW_CLOSURE" if has_closure else "FUNC_NEW",
                args=(
                    [poll_func_name, 1, closure_val]
                    if has_closure
                    else [poll_func_name, 1]
                ),
                result=callable_val,
                metadata=task_metadata,
            )
        )
        name_layout = self._collect_callable_name_layout(
            posonly_params=[],
            pos_or_kw_params=[".0"],
            kwonly_params=[],
            vararg=None,
            varkw=None,
            body=body,
            free_vars=free_vars,
            cell_vars=cell_vars,
        )
        self._emit_function_metadata(
            callable_val,
            code_symbol=poll_func_name,
            name="<genexpr>",
            qualname=self._qualname_for_def("<genexpr>"),
            trace_lineno=node.lineno,
            posonly_params=[],
            pos_or_kw_params=[".0"],
            kwonly_params=[],
            vararg=None,
            varkw=None,
            defaults=self._emit_function_default_values([], [], []),
            docstring=None,
            execution_kind=frame_plan.kind,
            varnames=list(name_layout.varnames),
            code_names=list(name_layout.names),
            freevars=free_vars,
            cellvars=cell_vars,
        )
        self._emit_stateful_locals_register(locals_layout, poll_func_name)
        res = MoltValue(self.next_var(), type_hint=frame_plan.result_type_hint)
        payload = (
            [outer_parameter, outer_iter] if keeps_outer_iterable else [outer_iter]
        )
        if closure_val is not None:
            payload.insert(0, closure_val)
        self.emit(
            MoltOp(
                kind=FrontendKinds.ALLOC_TASK,
                args=[
                    poll_func_name,
                    closure_size,
                    task_metadata["task_kind"],
                    callable_val,
                    *payload,
                ],
                result=res,
            )
        )
        return res

    def _emit_range_list(
        self, start: MoltValue, stop: MoltValue, step: MoltValue
    ) -> MoltValue:
        res = MoltValue(self.next_var(), type_hint="list")
        self.emit(MoltOp(kind="LIST_FROM_RANGE", args=[start, stop, step], result=res))
        # Range always produces int elements.
        if self.current_func_name == "molt_main":
            self.global_elem_hints[res.name] = "int"
        else:
            self.container_elem_hints[res.name] = "int"
        return res

    def _emit_list_int_filled(self, count: MoltValue, fill: MoltValue) -> MoltValue:
        res = MoltValue(self.next_var(), type_hint="list")
        self.emit(MoltOp(kind="LIST_INT_NEW", args=[count, fill], result=res))
        if self.current_func_name == "molt_main":
            self.global_elem_hints[res.name] = "int"
        else:
            self.container_elem_hints[res.name] = "int"
        self._list_int_containers = getattr(self, "_list_int_containers", set())
        self._list_int_containers.add(res.name)
        return res

    def _emit_list_filled(
        self, count: MoltValue, fill: MoltValue, elem_hint: str | None
    ) -> MoltValue:
        res = MoltValue(self.next_var(), type_hint="list")
        self.emit(MoltOp(kind="LIST_FILL_NEW", args=[count, fill], result=res))
        if elem_hint and elem_hint not in {"Any", "Unknown"}:
            if self.current_func_name == "molt_main":
                self.global_elem_hints[res.name] = elem_hint
            else:
                self.container_elem_hints[res.name] = elem_hint
        return res

    def _emit_const_int_range_list_comp(
        self, node: ast.ListComp, fill_value: int
    ) -> MoltValue:
        comp = node.generators[0]
        parsed = self._parse_range_call(comp.iter)
        if parsed is None:
            raise FrontendRejection(
                Diagnostic.SYNTAX_FORM,
                "Unsupported range in list comprehension",
            )
        start, stop, step = parsed
        range_obj = self._emit_range_obj_from_args(start, stop, step)
        count = MoltValue(self.next_var(), type_hint="int")
        self.emit(MoltOp(kind="LEN", args=[range_obj], result=count))
        fill = MoltValue(self.next_var(), type_hint="int")
        self.emit(MoltOp(kind="CONST", args=[fill_value], result=fill))
        return self._emit_list_int_filled(count, fill)

    def _emit_const_range_list_comp(
        self, node: ast.ListComp, fill_node: ast.Constant
    ) -> MoltValue:
        comp = node.generators[0]
        parsed = self._parse_range_call(comp.iter)
        if parsed is None:
            raise FrontendRejection(
                Diagnostic.SYNTAX_FORM,
                "Unsupported range in list comprehension",
            )
        start, stop, step = parsed
        range_obj = self._emit_range_obj_from_args(start, stop, step)
        count = MoltValue(self.next_var(), type_hint="int")
        self.emit(MoltOp(kind="LEN", args=[range_obj], result=count))
        fill = self.visit(fill_node)
        if fill is None:
            raise FrontendRejection(
                Diagnostic.SYNTAX_FORM,
                "Unsupported list comprehension fill value",
            )
        elem_hint = fill.type_hint if isinstance(fill, MoltValue) else None
        return self._emit_list_filled(count, fill, elem_hint)

    def _emit_list_from_iter(self, iterable: MoltValue) -> MoltValue:
        res = MoltValue(self.next_var(), type_hint="list")
        self.emit(MoltOp(kind="LIST_NEW", args=[], result=res))
        elem_hint = self._iterable_element_hint(iterable) or "Any"
        iter_obj = self._emit_iter_new(iterable)
        zero = MoltValue(self.next_var(), type_hint="int")
        self.emit(MoltOp(kind="CONST", args=[0], result=zero))
        one = MoltValue(self.next_var(), type_hint="int")
        self.emit(MoltOp(kind="CONST", args=[1], result=one))
        self.emit(MoltOp(kind="LOOP_START", args=[], result=MoltValue("none")))
        pair = self._emit_iter_next_checked(iter_obj)
        done = MoltValue(self.next_var(), type_hint="bool")
        self.emit(MoltOp(kind="INDEX", args=[pair, one], result=done))
        self.emit(
            MoltOp(kind="LOOP_BREAK_IF_TRUE", args=[done], result=MoltValue("none"))
        )
        item = MoltValue(self.next_var(), type_hint=elem_hint)
        self.emit(MoltOp(kind="INDEX", args=[pair, zero], result=item))
        self.emit(
            MoltOp(kind="LIST_APPEND", args=[res, item], result=MoltValue("none"))
        )
        self.emit(MoltOp(kind="LOOP_CONTINUE", args=[], result=MoltValue("none")))
        self.emit(MoltOp(kind="LOOP_END", args=[], result=MoltValue("none")))
        if elem_hint not in {"Any", "Unknown"}:
            if self.current_func_name == "molt_main":
                self.global_elem_hints[res.name] = elem_hint
            else:
                self.container_elem_hints[res.name] = elem_hint
        return res

    def _emit_set_from_iter(self, iterable: MoltValue) -> MoltValue:
        # CPython's set(iterable) is set_update_internal on a new set: set
        # entries and a dict's stored hashes are reused, not hashed again.
        res = MoltValue(self.next_var(), type_hint="set")
        self.emit(MoltOp(kind="SET_NEW", args=[], result=res))
        self.emit(
            MoltOp(kind="SET_UPDATE", args=[res, iterable], result=MoltValue("none"))
        )
        return res

    def _emit_dict_fill_from_iter(self, target: MoltValue, iterable: MoltValue) -> None:
        iter_obj = self._emit_iter_new(iterable)
        zero = MoltValue(self.next_var(), type_hint="int")
        self.emit(MoltOp(kind="CONST", args=[0], result=zero))
        one = MoltValue(self.next_var(), type_hint="int")
        self.emit(MoltOp(kind="CONST", args=[1], result=one))
        self.emit(MoltOp(kind="LOOP_START", args=[], result=MoltValue("none")))
        pair = self._emit_iter_next_checked(iter_obj)
        done = MoltValue(self.next_var(), type_hint="bool")
        self.emit(MoltOp(kind="INDEX", args=[pair, one], result=done))
        self.emit(
            MoltOp(kind="LOOP_BREAK_IF_TRUE", args=[done], result=MoltValue("none"))
        )
        item = MoltValue(self.next_var(), type_hint="Any")
        self.emit(MoltOp(kind="INDEX", args=[pair, zero], result=item))
        # Validate that the yielded item has at least 2 elements before
        # indexing, so non-tuple / short-sequence inputs produce a clear
        # ValueError instead of an opaque crash.
        two = MoltValue(self.next_var(), type_hint="int")
        self.emit(MoltOp(kind="CONST", args=[2], result=two))
        item_len = MoltValue(self.next_var(), type_hint="int")
        self.emit(MoltOp(kind="LEN", args=[item], result=item_len))
        item_too_short = MoltValue(self.next_var(), type_hint="bool")
        self.emit(MoltOp(kind="LT", args=[item_len, two], result=item_too_short))
        self.emit(MoltOp(kind="IF", args=[item_too_short], result=MoltValue("none")))
        err_msg = MoltValue(self.next_var(), type_hint="str")
        self.emit(
            MoltOp(
                kind="CONST_STR",
                args=["dictionary update sequence element has length less than 2"],
                result=err_msg,
            )
        )
        err_exc = self._emit_exception_new("ValueError", err_msg)
        self._emit_raise(err_exc, origin=True)
        self.emit(MoltOp(kind="END_IF", args=[], result=MoltValue("none")))
        key = MoltValue(self.next_var(), type_hint="Any")
        self.emit(MoltOp(kind="INDEX", args=[item, zero], result=key))
        val = MoltValue(self.next_var(), type_hint="Any")
        self.emit(MoltOp(kind="INDEX", args=[item, one], result=val))
        self.emit(
            MoltOp(
                kind="STORE_INDEX",
                args=[target, key, val],
                result=MoltValue("none"),
            )
        )
        self.emit(MoltOp(kind="LOOP_CONTINUE", args=[], result=MoltValue("none")))
        self.emit(MoltOp(kind="LOOP_END", args=[], result=MoltValue("none")))

    def _build_comprehension_body(
        self,
        generators: list[ast.comprehension],
        inner: list[ast.stmt],
    ) -> list[ast.stmt]:
        body: list[ast.stmt] = list(inner)
        for comp in reversed(generators):
            for test in reversed(comp.ifs):
                body = [ast.If(test=test, body=list(body), orelse=[])]
            if comp.is_async:
                body = [
                    ast.AsyncFor(
                        target=comp.target,
                        iter=comp.iter,
                        body=list(body),
                        orelse=[],
                    )
                ]
            else:
                body = [
                    ast.For(
                        target=comp.target,
                        iter=comp.iter,
                        body=list(body),
                        orelse=[],
                    )
                ]
        return body

    def _inline_simple_comp_exprs(
        self, node: ast.ListComp | ast.SetComp | ast.DictComp
    ) -> list[ast.expr]:
        if isinstance(node, ast.DictComp):
            return [node.key, node.value]
        return [node.elt]

    def _comprehension_frame_can_fuse(
        self, node: ast.GeneratorExp | ast.ListComp | ast.SetComp | ast.DictComp
    ) -> bool:
        """Prove this reducer's frame-eliding optimization preserves ownership."""
        target_names = {
            name
            for comp in node.generators
            for name in self._collect_target_names(comp.target)
        }
        if target_names.intersection(self.comprehension_bindings):
            # Reducer local substitution cannot replace an active scoped slot.
            return False
        if not isinstance(node, ast.GeneratorExp):
            return True
        authority = self._lexical_dependencies()
        names = (
            authority.summary(node).body.lexical | authority.declarations(node).bound
        )
        # A real generator owns .0; counted fusion has no iterator frame.
        # Retain the real frame when class-cell observation can distinguish it.
        if "__class__" in names:
            return False
        refusal = self._removed_frame_exception_exit_refusal(node.generators[0])
        if refusal is None:
            return True
        self.constructor_fallbacks.setdefault(self.current_func_name, []).append(
            f"{self.module_name}:{node.lineno} generator expression keeps its "
            f"frame: an exception may leave it while {refusal}"
        )
        return False

    def _removed_frame_exception_exit_refusal(
        self, comp: ast.comprehension
    ) -> str | None:
        """Why removing this generator's frame is unproven on an exception
        edge, or None (design 20, "A removed frame's exception exit").

        CPython keeps the frame with the traceback, so `.0` and the target
        bindings clear only when the handler drops the exception. Removing the
        frame ends them on the exception edge instead. That is unobservable
        only when neither release can run Python code: the binding analysis's
        release facts prove it. A missing fact refuses.
        """
        index = self.python_binding_index
        fact = None if index is None else index.iteration_fact(comp)
        if fact is None:
            return "its iteration has no binding-analysis fact"
        if fact.release_effects:
            return "releasing its iterable may run a finalizer"
        if fact.element_result.release_may_call:
            return "releasing an item it binds may run a finalizer"
        return None

    def _can_inline_simple_comp(
        self,
        generators: list[ast.comprehension],
        exprs: Sequence[ast.AST],
    ) -> bool:
        """Check whether a comprehension can be lowered as an inline loop.

        Requirements: single generator, no async, simple target (Name or a
        flat Tuple of Names), no nested comprehensions in emitted element
        expressions. This is a reducer-fusion shape predicate, not a choice of
        Python executing frame; materialized comprehensions always stay inline.

        Tuple targets such as ``for i, value in enumerate(values)`` are
        accepted: the inline emitter assigns to a temp Name and emits an
        explicit unpack, matching the semantics of CPython's tuple-target
        ``for`` loops without forcing the comprehension onto the
        generator-poll path (which has known Cranelift codegen
        fragility for large surrounding functions).
        """
        if len(generators) != 1:
            return False
        comp = generators[0]
        if comp.is_async:
            return False
        if isinstance(comp.target, ast.Name):
            pass
        elif isinstance(comp.target, ast.Tuple):
            # Only accept flat tuples of plain Name elements (no nested
            # tuples, no Starred/Subscript/Attribute targets).
            if not comp.target.elts:
                return False
            for elt in comp.target.elts:
                if not isinstance(elt, ast.Name):
                    return False
        else:
            return False
        # Reducer fusion currently accepts no nested expression scopes.
        # Their materialization visitor remains fully caller-frame preserving.
        for expr in exprs:
            for child in ast.walk(expr):
                if isinstance(
                    child, (ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)
                ):
                    return False
        return True

    def _inline_simple_comp_target(
        self, comp: ast.comprehension, temp_prefix: str
    ) -> tuple[str, list[str] | None]:
        if isinstance(comp.target, ast.Name):
            return comp.target.id, None
        if isinstance(comp.target, ast.Tuple) and all(
            isinstance(e, ast.Name) for e in comp.target.elts
        ):
            tuple_target_names = [cast(ast.Name, e).id for e in comp.target.elts]
            target_name = f"{temp_prefix}_{self.next_var()}"
            return target_name, tuple_target_names
        raise FrontendRejection(
            Diagnostic.SYNTAX_FORM,
            "Only simple comprehension targets supported",
        )

    def _emit_materialized_comprehension(
        self,
        node: ast.ListComp | ast.SetComp | ast.DictComp,
        *,
        result_type_hint: str,
        result_op: FrontendOpKind,
        emit_result_values: Callable[[MoltValue, list[MoltValue]], None],
    ) -> MoltValue:
        """PEP 709: all materialized shapes execute in the enclosing frame.

        Nested/multi-for/async forms share scoped bindings and loop emission;
        none is rewritten into a generator's distinct Python code-object frame.
        """
        exprs = self._inline_simple_comp_exprs(node)
        async_needed = self._lexical_dependencies().expression_contains_await(node)
        if async_needed and not self._in_coroutine_body():
            self._raise_syntax_error(
                "asynchronous comprehension outside of an asynchronous function",
                node,
            )
        outer = node.generators[0]
        outer_value = self.visit(outer.iter)
        if outer_value is None:
            raise FrontendRejection(
                Diagnostic.OPERAND_VALUE, "Unsupported comprehension iterable"
            )
        outer_iterator = (
            self._emit_aiter(outer_value)
            if outer.is_async
            else self._emit_iter_new(outer_value)
        )
        result = MoltValue(self.next_var(), type_hint=result_type_hint)
        self.emit(MoltOp(kind=result_op, args=[], result=result))
        result_storage = (
            self._new_scratch_cell(result, type_hint=result_type_hint)
            if self.is_async()
            else None
        )
        walrus_names = self._collect_namedexpr_targets_comprehension(node)
        prior_unbound = set(self.unbound_check_names)
        self._prepare_mutable_control_flow_bindings(walrus_names)

        def emit_leaf() -> None:
            values = self._emit_expr_list(exprs)
            current_result = (
                self._load_scratch_cell(result_storage)
                if result_storage is not None
                else result
            )
            emit_result_values(current_result, values)

        try:
            with self._comprehension_scope(node):
                self._emit_comprehension_generators(
                    node.generators,
                    0,
                    outer_iterator,
                    emit_leaf,
                    self._iteration_element_hint(outer, outer_value) or "Any",
                )
        finally:
            # A zero-iteration comprehension cannot prove a walrus bound.
            self.unbound_check_names.update(prior_unbound & walrus_names)
            self._evict_module_control_flow_bindings(walrus_names)
        return (
            self._consume_scratch_cell(result_storage)
            if result_storage is not None
            else result
        )

    def _emit_comprehension_generators(
        self,
        generators: list[ast.comprehension],
        index: int,
        iterator: MoltValue,
        emit_leaf: Callable[[], None],
        item_hint: TypeHint,
    ) -> None:
        """Lower one clause, recursively retaining each iterator across awaits."""
        comp = generators[index]
        iterator_storage = (
            self._new_scratch_cell(iterator, type_hint=iterator.type_hint)
            if self.is_async()
            else None
        )
        sentinel_storage: ScratchCell | None = None
        if comp.is_async:
            sentinel = MoltValue(self.next_var(), type_hint="list")
            self.emit(MoltOp(kind="LIST_NEW", args=[], result=sentinel))
            sentinel_storage = self._new_scratch_cell(sentinel, type_hint="list")
        zero = MoltValue(self.next_var(), type_hint="int")
        one = MoltValue(self.next_var(), type_hint="int")
        self.emit(MoltOp(kind="CONST", args=[0], result=zero))
        self.emit(MoltOp(kind="CONST", args=[1], result=one))
        self.emit(MoltOp(kind="LOOP_START", args=[], result=MoltValue("none")))
        current_iterator = (
            self._load_scratch_cell(iterator_storage)
            if iterator_storage is not None
            else iterator
        )
        if sentinel_storage is not None:
            sentinel = self._load_scratch_cell(sentinel_storage)
            item = self._emit_await_anext(
                current_iterator, default_val=sentinel, has_default=True
            )
            sentinel = self._load_scratch_cell(sentinel_storage)
            done = MoltValue(self.next_var(), type_hint="bool")
            self.emit(MoltOp(kind="IS", args=[item, sentinel], result=done))
        else:
            pair = self._emit_iter_next_checked(current_iterator)
            item = MoltValue(self.next_var(), type_hint=item_hint)
            done = MoltValue(self.next_var(), type_hint="bool")
            self.emit(MoltOp(kind="INDEX", args=[pair, one], result=done))
        self.emit(
            MoltOp(kind="LOOP_BREAK_IF_TRUE", args=[done], result=MoltValue("none"))
        )
        if sentinel_storage is None:
            self.emit(MoltOp(kind="INDEX", args=[pair, zero], result=item))
        self._emit_assign_target(comp.target, item, None)
        for condition in comp.ifs:
            condition_value = self._emit_condition(condition)
            self.emit(
                MoltOp(kind="IF", args=[condition_value], result=MoltValue("none"))
            )
        if index + 1 == len(generators):
            emit_leaf()
        else:
            child = generators[index + 1]
            value = self.visit(child.iter)
            if value is None:
                raise FrontendRejection(
                    Diagnostic.OPERAND_VALUE, "Unsupported comprehension iterable"
                )
            child_iterator = (
                self._emit_aiter(value)
                if child.is_async
                else self._emit_iter_new(value)
            )
            self._emit_comprehension_generators(
                generators,
                index + 1,
                child_iterator,
                emit_leaf,
                self._iteration_element_hint(child, value) or "Any",
            )
        for _ in comp.ifs:
            self.emit(MoltOp(kind="END_IF", args=[], result=MoltValue("none")))
        self.emit(MoltOp(kind="LOOP_CONTINUE", args=[], result=MoltValue("none")))
        self.emit(MoltOp(kind="LOOP_END", args=[], result=MoltValue("none")))

    def _emit_inline_list_comp(self, node: ast.ListComp) -> MoltValue:
        def emit_list_value(res: MoltValue, values: list[MoltValue]) -> None:
            elt_val = values[0]
            self.emit(
                MoltOp(
                    kind="LIST_APPEND",
                    args=[res, elt_val],
                    result=MoltValue("none"),
                )
            )
            # Propagate element type hint to the result list.
            elt_hint = elt_val.type_hint if isinstance(elt_val, MoltValue) else None
            if elt_hint and elt_hint not in {"Any", "Unknown"}:
                if self.current_func_name == "molt_main":
                    self.global_elem_hints[res.name] = elt_hint
                else:
                    self.container_elem_hints[res.name] = elt_hint

        return self._emit_materialized_comprehension(
            node,
            result_type_hint="list",
            result_op="LIST_NEW",
            emit_result_values=emit_list_value,
        )

    def _emit_inline_set_comp(self, node: ast.SetComp) -> MoltValue:
        def emit_set_value(res: MoltValue, values: list[MoltValue]) -> None:
            self.emit(
                MoltOp(
                    kind="SET_ADD",
                    args=[res, values[0]],
                    result=MoltValue("none"),
                )
            )

        return self._emit_materialized_comprehension(
            node,
            result_type_hint="set",
            result_op="SET_NEW",
            emit_result_values=emit_set_value,
        )

    def _emit_inline_dict_comp(self, node: ast.DictComp) -> MoltValue:
        def emit_dict_item(res: MoltValue, values: list[MoltValue]) -> None:
            key_val, item_val = values
            self.emit(
                MoltOp(
                    kind="DICT_SET",
                    args=[res, key_val, item_val],
                    result=MoltValue("none"),
                )
            )

        return self._emit_materialized_comprehension(
            node,
            result_type_hint="dict",
            result_op="DICT_NEW",
            emit_result_values=emit_dict_item,
        )
