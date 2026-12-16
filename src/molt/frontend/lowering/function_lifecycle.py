"""FunctionLifecycleMixin: function frame setup, state, returns, and exits.

Move-only extraction from frontend/__init__.py. These helpers own per-function
lifecycle state: locals-call scans, function entry reset, nested-function state
capture/restore, and the return and exception exit paths shared by function,
async, module, and control-flow visitors.
"""

from __future__ import annotations

from molt.compiler_analysis.python_binding_flow import frame_locals_exposed
from molt.compiler_analysis.python_function_kind import FunctionKind
from molt.compiler_analysis.python_binding_facts import reachable_statement_prefix
from molt.python_private_names import python_definition_name
from molt.compiler_analysis.python_source_keys import (
    PythonSourceKey,
    python_node_source_key,
)
from molt.frontend.lowering.op_kinds_generated import ExceptionEdgeKind

from molt.frontend.lowering.op_kinds_generated import (
    FrontendKinds,
    FrontendOpKind,
)


import ast
from contextlib import contextmanager
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Callable, Generator

from molt.frontend._mixin_base import GeneratorMixinBase
from molt.frontend._types import (
    _MOLT_CLOSURE_PARAM,
    GEN_CONTROL_SIZE,
    GEN_RESUME_RETURNED,
    FRAME_ENTRY_STATEFUL,
    CodeSlotDeclaration,
    FuncInfo,
    MoltOp,
    MoltValue,
    SourceCallableDecision,
    TypeHint,
)
from molt.frontend.diagnostics import FrontendDiagnostic as Diagnostic
from molt.frontend.diagnostics import FrontendRejection


if TYPE_CHECKING:
    from molt.compiler_analysis.python_lexical_scope import PythonCellStoragePlan
    from molt.frontend.sema.funcmeta import (
        StatefulFunctionFramePlan,
        StatefulLocalsLayout,
    )


@dataclass(frozen=True)
class PythonFrameContextScope:
    cleanup_label: int
    done_label: int
    outer_handler: int | None


@dataclass(frozen=True)
class FrameRestoreScope:
    """A region whose normal and exceptional exits both run ``restore``."""

    cleanup_label: int
    done_label: int
    outer_handler: int | None
    restore: Callable[[], object]


@contextmanager
def direct_callable_scope(
    frontend: GeneratorMixinBase,
    node: ast.FunctionDef,
    *,
    symbol: str,
    type_facts_name: str,
    parameters: list[str],
    code_slots: CodeSlotDeclaration,
    free_var_hints: dict[str, TypeHint],
    inherit_free_var_imports: bool,
) -> Generator[None]:
    """Open an executable frame using the caller's issued code declaration."""
    with frontend._function_state_scope() as previous:
        transport, bindings = frontend._function_transport_params(
            parameters, has_closure=bool(code_slots.freevars)
        )
        frontend.current_method_first_param = parameters[0] if parameters else None
        frontend.start_function(
            symbol,
            python_first_arg=frontend._python_first_positional_arg(node.args),
            params=transport,
            type_facts_name=type_facts_name,
            # The selected body producer owns its handler stack.
            has_exception_handlers=False,
            code_slots=code_slots,
            source_node=node,
        )
        if inherit_free_var_imports:
            frontend._inherit_free_var_import_resolution(
                list(code_slots.freevars), previous
            )
        frontend.parameter_bindings = bindings
        if code_slots.freevars:
            frontend.free_vars = {
                name: index for index, name in enumerate(code_slots.freevars)
            }
            frontend.free_var_hints = free_var_hints
            frontend.compiler_bindings[_MOLT_CLOSURE_PARAM] = MoltValue(
                _MOLT_CLOSURE_PARAM, type_hint="tuple"
            )
        frontend.global_decls = frontend._collect_global_decls(node.body)
        frontend.nonlocal_decls = frontend._collect_nonlocal_decls(node.body)
        frontend.scope_assigned = (
            frontend._collect_assigned_names(node.body)
            - frontend.nonlocal_decls
            - frontend.global_decls
        )
        frontend.del_targets = frontend._collect_deleted_names(node.body)
        frontend.unbound_check_names = set(frontend.scope_assigned)
        yield


def emit_direct_method_body(
    frontend: GeneratorMixinBase,
    node: ast.FunctionDef,
    parameters: list[str],
    qualname: str,
) -> None:
    """Lower the executable statements of an already declared method."""
    frontend._emit_frame_home_prologue(parameters)
    frontend._publish_python_frame_context()
    frontend._push_qualname(python_definition_name(node), True, qualname=qualname)
    try:
        for statement in reachable_statement_prefix(
            node.body, frontend.python_binding_index
        ):
            frontend.visit(statement)
    finally:
        frontend._pop_qualname()
    frontend._emit_implicit_return(node.body[-1])


def emit_stateful_callable_body(
    frontend: GeneratorMixinBase,
    node: ast.FunctionDef | ast.AsyncFunctionDef,
    frame: StatefulFunctionFramePlan,
    *,
    qualname: str,
    arguments: list[ast.arg],
    cell_plan: PythonCellStoragePlan,
    free_vars: list[str],
    free_var_hints: dict[str, TypeHint],
    inherit_free_var_imports: bool,
    receiver_hint: Callable[[int], TypeHint | None] | None = None,
    type_facts_name: str | None = None,
) -> tuple[int, StatefulLocalsLayout]:
    """Lower a suspended body and report the completed payload to its publisher."""
    generator = frame.kind != FunctionKind.ASYNC
    parameters = [argument.arg for argument in arguments]
    with frontend._function_state_scope() as previous:
        if receiver_hint is not None:
            frontend.current_method_first_param = parameters[0] if parameters else None
        frontend.start_function(
            frame.poll_symbol,
            stateful_frame_plan=frame,
            python_first_arg=frontend._python_first_positional_arg(node.args),
            params=["self"],
            compiler_params={"self"},
            type_facts_name=type_facts_name or qualname,
        )
        if inherit_free_var_imports:
            frontend._inherit_free_var_import_resolution(free_vars, previous)
        if isinstance(node, ast.AsyncFunctionDef):
            frontend.current_method_first_param = parameters[0] if parameters else None
        frontend.global_decls = frontend._collect_global_decls(node.body)
        frontend.nonlocal_decls = frontend._collect_nonlocal_decls(node.body)
        frontend.del_targets = frontend._collect_deleted_names(node.body)
        frontend.scope_assigned = (
            frontend._collect_assigned_names(node.body)
            - frontend.nonlocal_decls
            - frontend.global_decls
        )
        frontend.unbound_check_names = set(frontend.scope_assigned)
        frontend.in_generator = generator
        frontend.async_locals_base = frame.async_locals_base
        if frame.has_closure:
            frontend.async_closure_offset = frame.async_closure_offset
            frontend.free_vars = {name: index for index, name in enumerate(free_vars)}
            frontend.free_var_hints = free_var_hints
        for index, argument in enumerate(arguments):
            frontend._async_local_offset(argument.arg)
            hint = receiver_hint(index) if receiver_hint is not None else None
            if frontend._hints_enabled():
                explicit = frontend._bind_parameter_hint(argument, node.args)
                if explicit is not None:
                    hint = explicit
            if hint is not None:
                frontend.async_public_hints[argument.arg] = hint
        frontend.emit(MoltOp(kind="STATE_SWITCH", args=[], result=MoltValue("none")))
        frontend._init_scope_async_locals(arguments)
        frontend._prebox_scope_cell_vars(
            cell_plan.captured, private_cells=cell_plan.private
        )
        frontend._publish_python_frame_context()
        frontend._push_qualname(python_definition_name(node), True, qualname=qualname)
        try:
            for statement in node.body:
                frontend.visit(statement)
                if generator and isinstance(statement, (ast.Return, ast.Raise)):
                    break
        finally:
            frontend._pop_qualname()
        frontend._emit_implicit_return(node.body[-1])
        size = frontend._seal_stateful_frame(frame)
        layout = frontend._stateful_locals_layout(frame, parameters, free_vars)
    return size, layout


class FunctionLifecycleMixin(GeneratorMixinBase):
    def _enter_direct_callable(
        self,
        node: ast.FunctionDef | ast.Lambda,
        parameters: list[str],
        *,
        generated: bool = False,
    ) -> SourceCallableDecision:
        """Only a closure or a compiler-generated body needs the AST visitor."""
        owner = python_node_source_key(node)
        slots = self.frame_code_slots
        if generated:
            decision = SourceCallableDecision.GENERATED
        elif slots is not None and (slots.freevars or slots.cellvars):
            decision = SourceCallableDecision.CLOSURE
        else:
            self._bind_source_callable(node, parameters)
            decision = SourceCallableDecision.ACCEPTED
        self.source_callable_decisions.setdefault(decision, []).append(owner)
        if (
            decision != SourceCallableDecision.ACCEPTED
            and isinstance(node, ast.FunctionDef)
            and self._body_has_exception_handlers(node.body)
        ):
            self._enter_exception_stack()
        return decision

    def _bind_source_callable(
        self,
        node: ast.FunctionDef | ast.Lambda,
        parameters: list[str],
    ) -> None:
        body = self._source_callable_nodes.get(node)
        data = self.funcs_map[self.current_func_name]
        where = f"{self.source_path or self.module_name}:{node.lineno}:{node.col_offset + 1} ({self.current_func_name})"
        if body is None:
            raise FrontendRejection(
                Diagnostic.INTERNAL_INVARIANT,
                f"{where} has no compiler-issued source body",
            )
        slots = self.frame_code_slots
        if (
            slots is None
            or slots.parameters != body.parameters
            or slots.varnames != body.parameters + body.locals
            or slots.cellvars
            or slots.freevars
            or data["params"] != parameters
            or self.frame_home_slots is None
            or self.function_exception_label != 1
            or data.get("frame_entry_failure_label") != 2
            or len(self.current_ops) != 2
            or self.current_ops[0].kind != FrontendKinds.TRACE_ENTER_SLOT
            or self.current_ops[1].kind != FrontendKinds.CHECK_EXCEPTION
            or self.current_ops[0].args
            != [self.current_func_name, slots.frame_entry_value(self.target_python)]
            or self.current_ops[1].args != [2]
        ):
            raise FrontendRejection(
                Diagnostic.INTERNAL_INVARIANT,
                f"{where} source body disagrees with its frame layout",
            )
        if not body.live_frame and frame_locals_exposed(
            self.target_python, self._frame_locals_writer()
        ):
            raise FrontendRejection(
                Diagnostic.INTERNAL_INVARIANT,
                f"{where} source body requires stable frame locals",
            )
        # Rust resolves local slots and emits the unbound checks. Keep a
        # captured operand unless its use is proven safe through consumption.
        required: set[PythonSourceKey] = set()
        for capture in body.captures:
            fact = (
                self.python_binding_index.expression_fact_at(capture.read)
                if self.python_binding_index is not None
                else None
            )
            if (
                fact is None
                or fact.name_lookup != "lexical"
                or not fact.binding_is_bound
                or fact.binding_capture_required
                or (body.live_frame and fact.binding_invalidated)
            ):
                required.add(capture.read)
        bound = body.bind_captures(required)
        # The fast class rows need a field layout or a callee entry that Rust
        # discovery does not hold yet. The site stays a generic attribute or
        # call operation; the build diagnostics name each loss.
        if bound.declines:
            counts = self.class_fact_declines.setdefault(self.current_func_name, {})
            for site in bound.declines:
                counts[site.missing] = counts.get(site.missing, 0) + 1
            self.constructor_fallbacks.setdefault(self.current_func_name, []).extend(
                f"{where}: line {site.line}: {site.name}: Rust lacks the {site.missing} fact"
                for site in bound.declines
            )
        if bound.nested is not None:
            self.source_callable_decisions.setdefault(
                SourceCallableDecision.ACCEPTED, []
            ).extend(
                child.owner
                for child in bound.nested.declarations.values()
                if child.owner is not None
            )
            for symbol in bound.nested.slots:
                self._register_code_symbol(symbol)
        data["source_callable_body"] = bound
        self.current_ops.clear()

    def _publish_python_frame_context(
        self,
        *,
        argument_zero: MoltValue | None = None,
        argument_kind: int | None = None,
    ) -> None:
        """Publish live Python argument custody, never inferred ABI/locals snapshots.

        A synchronous frame publishes nothing: zero-argument ``super()`` reads
        its code's ``co_argcount``, home 0 and the home of its ``__class__``
        free variable, as CPython's ``super_init_without_args`` does. A
        stateful frame publishes nothing either: ``super()`` reads its task
        payload's first parameter slot and its closure's ``__class__`` cell.
        """
        if self.python_class_frame_owner is None and self.is_async():
            self.python_frame_context_active = True
            return
        if self.frame_home_slots is not None and self.python_class_frame_owner is None:
            declaration = self.frame_code_slots
            if "__class__" in self.free_vars and (
                declaration is None or "__class__" not in declaration.freevars
            ):
                raise FrontendRejection(
                    Diagnostic.INTERNAL_INVARIANT,
                    f"{self.current_func_name} captures __class__ outside its "
                    "code object's free variables",
                )
            self.python_frame_context_active = True
            return
        # Publication forwards frame custody; it does not own an error transfer.
        with self._suppress_check_exception(emit_on_exit=False):
            no_value = MoltValue(self.next_var(), type_hint="None")
            self.emit(MoltOp(kind="CONST_NONE", args=[], result=no_value))
            class_body = self.python_class_frame_owner is not None
            name = None if class_body else self.current_python_first_arg
            kind = 0
            value = no_value
            if name is not None:
                if self.frame_home_slots is not None:
                    # A synchronous frame's first code slot is argument zero,
                    # which `super()` reads from its home when called: a
                    # rebinding, `del` or proxy write needs no publication.
                    kind = 3
                elif argument_zero is not None:
                    value, kind = (
                        argument_zero,
                        argument_kind if argument_kind is not None else 1,
                    )
                elif isinstance(name, MoltValue):
                    # A compiler-supplied Python argument (annotation format)
                    # is an explicit SSA owner, never a source-name lookup.
                    value, kind = name, 1
                else:
                    cell = self._load_boxed_cell(name)
                    if cell is not None:
                        value, kind = cell, 2
                    else:
                        loaded = self._load_python_first_arg()
                        if loaded is None:
                            raise AssertionError(
                                f"Python argument-zero storage missing: {name}"
                            )
                        value, kind = loaded, 1
            class_cell = None if class_body else self._load_free_var_cell("__class__")
            mode = MoltValue(self.next_var(), type_hint="int")
            self.emit(MoltOp(kind="CONST", args=[kind], result=mode))
            self.emit(
                MoltOp(
                    kind="FRAME_CONTEXT_SET",
                    args=[value, mode, class_cell or no_value],
                    result=MoltValue("none"),
                )
            )
        self.python_frame_context_active = True

    def _update_python_argument_zero(
        self, name: str, value: MoltValue, *, cell: bool = False
    ) -> None:
        if (
            self.python_frame_context_active
            and self.frame_home_slots is None
            and self.python_class_frame_owner is None
            and name == self.current_python_first_arg
            and (cell or not self._python_argument_zero_is_cell(name))
        ):
            # Publish before STORE/DELETE releases the old local edge. A real
            # cell is itself authoritative, including nonlocal replacement.
            self._publish_python_frame_context(
                argument_zero=value, argument_kind=2 if cell else 1
            )

    def _python_argument_zero_is_cell(self, name: str) -> bool:
        binding = self.comprehension_bindings.get(name)
        return binding.is_cell if binding is not None else name in self.boxed_locals

    def _enter_python_frame_context_scope(self) -> PythonFrameContextScope:
        scope = PythonFrameContextScope(
            self.next_label(),
            self.next_label(),
            self.try_end_labels[-1]
            if self.try_end_labels
            else self.function_exception_label,
        )
        self.try_end_labels.append(scope.cleanup_label)
        self._publish_python_frame_context()
        return scope

    def _exit_python_frame_context_scope(
        self, scope: PythonFrameContextScope, *, emit_cleanup: bool = True
    ) -> None:
        assert self.try_end_labels.pop() == scope.cleanup_label
        if not emit_cleanup:
            return
        # The caller has restored compiler scope before this emission. Both
        # normal and exceptional runtime edges restore that same outer frame.
        self._emit_scope_exits(
            scope.cleanup_label,
            scope.done_label,
            scope.outer_handler,
            self._publish_python_frame_context,
        )

    def _enter_frame_restore_scope(
        self, restore: Callable[[], object]
    ) -> FrameRestoreScope:
        """Open a region whose normal and exceptional exits both run ``restore``."""
        scope = FrameRestoreScope(
            self.next_label(),
            self.next_label(),
            self.try_end_labels[-1]
            if self.try_end_labels
            else self.function_exception_label,
            restore,
        )
        self.try_end_labels.append(scope.cleanup_label)
        return scope

    def _exit_frame_restore_scope(self, scope: FrameRestoreScope) -> None:
        assert self.try_end_labels.pop() == scope.cleanup_label

        def restore() -> None:
            # The exceptional exit runs with its exception still pending.
            with self._suppress_check_exception(emit_on_exit=False):
                scope.restore()

        self._emit_scope_exits(
            scope.cleanup_label, scope.done_label, scope.outer_handler, restore
        )

    def _emit_scope_exits(
        self,
        cleanup_label: int,
        done_label: int,
        outer_handler: int | None,
        on_exit: Callable[[], object],
    ) -> None:
        """Run ``on_exit`` on a scope's normal exit and on its exceptional exit,
        which then continues to the enclosing handler."""
        on_exit()
        self.emit(MoltOp(kind="JUMP", args=[done_label], result=MoltValue("none")))
        self.emit(MoltOp(kind="LABEL", args=[cleanup_label], result=MoltValue("none")))
        on_exit()
        if outer_handler is None:
            raise AssertionError("scope has no exception continuation")
        self.emit(MoltOp(kind="JUMP", args=[outer_handler], result=MoltValue("none")))
        self.emit(MoltOp(kind="LABEL", args=[done_label], result=MoltValue("none")))

    def _task_closure_size(
        self, payload_slots: int, *, include_gen_control: bool
    ) -> int:
        base = self.async_locals_base + len(self.async_frame_slots) * 8
        required = payload_slots * 8
        if include_gen_control:
            required += GEN_CONTROL_SIZE
        if base < required:
            return required
        return base

    @staticmethod
    def _body_has_exception_handlers(body: list[ast.stmt]) -> bool:
        """Return True if the body contains try/with handler constructs.

        This gates ONLY the exception-STACK depth bookkeeping
        (EXCEPTION_STACK_ENTER/DEPTH/SET_DEPTH/EXIT), which is needed solely
        when the function pushes/pops the runtime exception-handler stack — i.e.
        it contains ``try``/``with`` (and their async/star variants).

        It does NOT gate exception OBSERVATION: every function unconditionally
        carries a function-level exception label and the per-may-raise-op
        CHECK_EXCEPTION routing, so a raising callee's pending exception is
        always observed.  Decoupling these two concerns is the C2 fix — the old
        ``_function_needs_exception_stack`` conflated them and (by opting a
        function out of *observation*) caused silent-wrong exception
        propagation.  A bare ``raise`` does NOT require depth bookkeeping: it
        sets the pending flag and jumps to the function label, whose handler's
        depth-restore is a no-op when no handler stack was ever pushed.
        """
        stack: list[ast.AST] = list(body)
        while stack:
            current = stack.pop()
            if isinstance(current, (ast.Try, ast.TryStar, ast.With, ast.AsyncWith)):
                return True
            if isinstance(
                current,
                (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda),
            ):
                continue
            stack.extend(ast.iter_child_nodes(current))
        return False

    def _emit_checked_frame_entry(
        self, code_symbol: str, failure_label: int, *, frame: int | None = None
    ) -> None:
        # Entry can initialize builtins and fail before pushing a Python frame.
        # No body or frame-local mutation may run while that failure is
        # pending; the frame's exit pops only a record the entry linked.
        # `frame` is a synchronous frame's home count and clear order
        # (`CodeSlotDeclaration.frame_entry_value`), which lets compiled code
        # push and pop its record inline.
        self._register_code_symbol(code_symbol)
        self.emit(
            MoltOp(
                kind="TRACE_ENTER_SLOT",
                args=[code_symbol] if frame is None else [code_symbol, frame],
                result=MoltValue("none"),
            )
        )
        self.emit(
            MoltOp(
                kind="CHECK_EXCEPTION",
                exception_edge=ExceptionEdgeKind.ORIGIN,
                args=[failure_label],
                result=MoltValue("none"),
            )
        )

    def _function_binds_homes(self, name: str) -> bool:
        """Whether ``name`` is a synchronous Python frame, whose homes own its
        bindings and whose entry therefore adopts every Python argument.

        A stateful activation keeps its bindings in its task payload and
        module code binds its namespace; their entries borrow. This one
        predicate decides a function's homes (``start_function``), its
        FunctionIR ``parameter_custody`` and the custody of a direct call.
        """
        info = self.funcs_map.get(name)
        return (
            info is not None
            and "stateful_frame_plan" not in info
            and self._function_needs_frame_trace(name)
        )

    def start_function(
        self,
        name: str,
        params: list[str] | None = None,
        compiler_params: set[str] | None = None,
        param_types: list[str] | None = None,
        type_facts_name: str | None = None,
        has_exception_handlers: bool = True,
        python_first_arg: str | MoltValue | None = None,
        stateful_frame_plan: StatefulFunctionFramePlan | None = None,
        code_slots: CodeSlotDeclaration | None = None,
        source_node: ast.FunctionDef | None = None,
    ) -> None:
        if name not in self.funcs_map:
            self.funcs_map[name] = FuncInfo(
                params=params or [],
                param_types=param_types or [],
                return_abi="value",
                return_hint=None,
                ops=[],
            )
        else:
            self.funcs_map[name]["params"] = params or []
            self.funcs_map[name]["param_types"] = param_types or []
            self.funcs_map[name]["return_abi"] = "value"
            self.funcs_map[name].setdefault("return_hint", None)
            self.funcs_map[name]["ops"].clear()
        # A body origin belongs to this exact source generation. Methods and
        # ordinary functions share this publication boundary; restarting a
        # synthetic body must not inherit an earlier source attestation.
        self.funcs_map[name].pop("source_callable_body", None)
        self.funcs_map[name].pop("gpu_body_origin", None)
        if source_node is not None:
            if origin := self._gpu_body_origin_candidates.get(id(source_node)):
                self.funcs_map[name]["gpu_body_origin"] = dict(origin)
        if stateful_frame_plan is None:
            self.funcs_map[name].pop("stateful_frame_plan", None)
        else:
            if stateful_frame_plan.poll_symbol != name:
                raise ValueError(
                    "stateful frame plan must belong to the exact function target"
                )
            self.funcs_map[name]["stateful_frame_plan"] = stateful_frame_plan
        self.current_func_name = name
        self.current_ops = self.funcs_map[name]["ops"]
        self._reset_local_binding_state(reset_del_targets=True)
        if self._function_binds_homes(name):
            # The frame's homes are laid out as its code object's slots
            # (`code_slots`, the declaration its metadata published).
            if code_slots is None:
                raise FrontendRejection(
                    Diagnostic.INTERNAL_INVARIANT,
                    f"synchronous frame {name} has no code slot declaration",
                )
            home_slots: dict[str, int] = {}
            for index, slot_name in enumerate(code_slots.slots()):
                home_slots.setdefault(slot_name, index)
            self.frame_code_slots = code_slots
            self.frame_home_slots = home_slots
        self.current_python_first_arg = python_first_arg
        for param in compiler_params or ():
            self.compiler_bindings[param] = MoltValue(param, type_hint="Any")
        self._reset_import_resolution_state(reset_module_attr_mutations=True)
        for param in params or ():
            self._clear_import_binding_origin(param)
        self._reset_async_scope_state()
        self._reset_type_hint_scope_state(reset_bytearray_len=False)
        self._reset_function_cache_state()
        self._reset_control_flow_state(reset_function_exception_label=False)
        # ── Exception model (C2): two decoupled concerns ──────────────────
        # 1. OBSERVATION — every function unconditionally carries a
        #    function-level exception label.  `emit()` auto-routes a pending
        #    exception to this label after every may-raise op (the redundant
        #    checks are removed later by the oracle-driven `check_exception_elim`
        #    TIR pass).  A raising callee sets the runtime exception-pending flag
        #    regardless of the caller's syntactic shape, so there is NO sound way
        #    to opt a function out of observation without re-opening the
        #    silent-wrong-propagation bug class (a lambda that calls
        #    `int("x")` returning None instead of raising).  Hence the label is
        #    ALWAYS created.
        #
        # 2. STACK-DEPTH bookkeeping (EXCEPTION_STACK_ENTER/DEPTH and the
        #    matching SET_DEPTH/EXIT at returns) — needed ONLY when the function
        #    pushes/pops the runtime exception-handler stack, i.e. it contains a
        #    `try`/`with` handler.  A function without handlers never changes the
        #    depth, so the ENTER/DEPTH baselines (and their per-return restore)
        #    are pure overhead.  Gating them on `has_exception_handlers` keeps a
        #    trivial leaf like `lambda x: x + 1` cheap (label + post-op check
        #    only) — the same cost CPython pays — while preserving full
        #    correctness for handler-bearing functions.
        self.function_exception_label = self.next_label()
        if self._function_needs_frame_trace():
            entry_failure_label = self.next_label()
            self.funcs_map[name]["frame_entry_failure_label"] = entry_failure_label
            if stateful_frame_plan is not None:
                frame: int | None = FRAME_ENTRY_STATEFUL
            elif code_slots is not None and self.frame_home_slots is not None:
                frame = code_slots.frame_entry_value(self.target_python)
            else:
                frame = None
            self._emit_checked_frame_entry(name, entry_failure_label, frame=frame)
        else:
            self.funcs_map[name].pop("frame_entry_failure_label", None)
        if has_exception_handlers:
            self._enter_exception_stack()
        else:
            self.exception_stack_prev_baseline = None
            self.exception_stack_depth_baseline = None
        self._apply_type_facts(type_facts_name or name)

    def _enter_exception_stack(self) -> None:
        self.exception_stack_prev_baseline = MoltValue(self.next_var(), type_hint="int")
        self.emit(
            MoltOp(
                kind="EXCEPTION_STACK_ENTER",
                args=[],
                result=self.exception_stack_prev_baseline,
            )
        )
        self.exception_stack_depth_baseline = MoltValue(
            self.next_var(), type_hint="int"
        )
        self.emit(
            MoltOp(
                kind="EXCEPTION_STACK_DEPTH",
                args=[],
                result=self.exception_stack_depth_baseline,
            )
        )

    @staticmethod
    def _python_first_positional_arg(arguments: ast.arguments) -> str | None:
        positional = arguments.posonlyargs or arguments.args
        return positional[0].arg if positional else None

    def _load_python_first_arg(self) -> MoltValue | None:
        """Read the current source frame's live argument-zero slot.

        PEP 709 bindings can temporarily shadow source names. A compiler-owned
        Python argument has an explicit MoltValue identity; closure/task ABI
        parameters are never inferred as candidates. Generator .0 remains mapped
        through its live task slot at frame entry.
        """
        name = self.current_python_first_arg
        if name is None or isinstance(name, MoltValue):
            return name
        value = self._load_local_value(name, guard_unbound=False)
        if value is None:
            value = self.compiler_bindings.get(name)
        return value

    def _capture_function_state(self) -> dict[str, Any]:
        return self._capture_function_scope_state()

    def _restore_function_state(self, state: dict[str, Any]) -> None:
        self._restore_function_scope_state(state)

    @contextmanager
    def _function_state_scope(self) -> Generator[dict[str, Any]]:
        """Restore the enclosing compiler frame on every Python exit.

        Runtime exception-handler IR belongs only to a successfully lowered
        child. A rejected child must not emit finalization while its parent
        class/function scopes unwind the original diagnostic.
        """
        previous_function = self.current_func_name
        previous_ops = self.current_ops
        previous_state = self._capture_function_state()
        previous_counters = self.var_count, self.state_count
        # Operand and block identities belong to the child body. Its
        # materialization must leave the enclosing body's numbering intact.
        self.var_count = 0
        self.state_count = 0
        try:
            yield previous_state
            self.resume_function(previous_function)
        finally:
            self.current_func_name = previous_function
            self.current_ops = previous_ops
            self.var_count, self.state_count = previous_counters
            self._restore_function_state(previous_state)

    def _inherit_free_var_import_resolution(
        self, free_vars: list[str], enclosing_state: dict[str, Any]
    ) -> None:
        """Project captured imports as possibilities, never activation identity.

        Canonical binding flow widens free cells at every deferred activation:
        a nonlocal writer or cell_contents assignment can replace them before
        this call or between calls. Retain conservative capability provenance,
        but only an acquisition executed in this activation may restore exact
        import identity. Clear module-global defaults across the cell boundary.
        """
        if not free_vars:
            return
        enclosing_provenance = enclosing_state["imported_module_provenance"]
        possible_modules = self._join_imported_module_provenance(
            {
                name: enclosing_provenance[name]
                for name in free_vars
                if name in enclosing_provenance
            },
            {},
        )
        for name in free_vars:
            self._set_imported_module_binding(
                name, None, provenance=possible_modules.get(name)
            )
            self.imported_names.pop(name, None)
            self.imported_attr_names.pop(name, None)
            self.local_imported_names.discard(name)

    def _emit_return_value(
        self, value: MoltValue, source_node: ast.AST | None = None
    ) -> None:
        with self._source_location_scope(source_node):
            # Implicit expression returns (lambdas and generated evaluators) share
            # the source-return owner. An earlier unwind capture is already owned.
            # A binding view is captured here, before the frame's exit releases
            # the homes it borrows from. The exit (`trace_exit`) releases or
            # retires every binding the frame still holds; no compiled release
            # precedes it.
            value = self._capture_expression_reference(value)
            self._emit_restore_exception_stack_depth(
                check_pending=(
                    self.in_generator or self.exception_stack_depth_baseline is not None
                )
            )
            self._emit_normal_return_terminator(value)

    def _emit_implicit_return(self, source_node: ast.AST) -> None:
        if self._ends_with_return():
            return
        value = MoltValue(self.next_var(), type_hint="None")
        self.emit(MoltOp(kind="CONST_NONE", args=[], result=value))
        self._emit_return_value(value, source_node)

    def _emit_normal_return_terminator(self, value: MoltValue) -> None:
        """Emit the single canonical normal-return lifecycle boundary.

        Generated pollers, comprehensions, annotation helpers, class methods,
        and exception exits all terminate functions. They may not spell raw
        ``ret`` independently because local execution contexts require exactly
        one adjacent ``TRACE_EXIT``. Keeping the adjacency here makes it
        constructional rather than a validator-only invariant.
        """

        self._emit_return_terminator("ret", [value])

    def _emit_void_return_terminator(self) -> None:
        self._emit_return_terminator("ret_void", [])

    def _emit_unwind_terminator(self) -> None:
        self._emit_return_terminator("ret_void", [], unwind=True)

    def _emit_return_terminator(
        self, kind: FrontendOpKind, args: list[MoltValue], *, unwind: bool = False
    ) -> None:
        function = self.funcs_map[self.current_func_name]
        if kind == FrontendKinds.ret and function["return_abi"] != "value":
            raise ValueError("a void function ABI cannot return a value")
        plan = function.get("stateful_frame_plan")
        if kind == FrontendKinds.ret and plan is not None and plan.include_gen_control:
            # A generator body's normal return reports completion through its
            # resume label; the poll returns the value itself, as a yield does
            # (no ``(value, done)`` tuple). Every completion passes this one
            # boundary, after any ``finally`` that may still yield, and the
            # report precedes the frame exit that must stay adjacent to ``ret``.
            if (
                self.current_ops
                and self.current_ops[-1].kind == FrontendKinds.TRACE_EXIT
            ):
                raise ValueError(
                    "a generator return reports completion before TRACE_EXIT"
                )
            self.emit(
                MoltOp(
                    kind="STATE_SET",
                    args=[GEN_RESUME_RETURNED],
                    result=MoltValue("none"),
                )
            )
        if self._function_needs_frame_trace() and (
            not self.current_ops
            or self.current_ops[-1].kind != FrontendKinds.TRACE_EXIT
        ):
            self.emit(MoltOp(kind="TRACE_EXIT", args=[], result=MoltValue("none")))
        self.emit(
            MoltOp(
                kind=kind,
                args=args,
                result=MoltValue("none"),
                unwind=unwind,
            )
        )

    def _emit_restore_exception_stack_depth(
        self, *, check_pending: bool = False
    ) -> None:
        baseline = self.exception_stack_depth_baseline
        if baseline is not None:
            self.emit(
                MoltOp(
                    kind="EXCEPTION_STACK_SET_DEPTH",
                    args=[baseline],
                    result=MoltValue("none"),
                )
            )
        # Depth restoration can release handled exceptions. Route any
        # failure from a normal exit with the function baseline still active.
        if check_pending:
            self._emit_raise_if_pending()
        prev_baseline = self.exception_stack_prev_baseline
        if prev_baseline is None:
            return
        self.emit(
            MoltOp(
                kind="EXCEPTION_STACK_EXIT",
                args=[prev_baseline],
                result=MoltValue("none"),
            )
        )

    def _emit_function_exception_handler(
        self,
        *,
        inherited_execution_context: bool = False,
    ) -> None:
        active_label = self.function_exception_label
        if active_label is None:
            return
        module_failure_cleanup = bool(self.module_name and self._is_module_entry())
        if module_failure_cleanup and not self._ends_with_return():
            self._emit_void_return_terminator()
        pre_frame_label = (
            self.module_pre_frame_exception_label
            if module_failure_cleanup and not inherited_execution_context
            else None
        )
        owns_module_frame_attempt = bool(
            module_failure_cleanup
            and self.module_frame_entered
            and not inherited_execution_context
        )
        # An entered module owns the trace attempt, including a failed capture
        # whose marker records that no Python frame was actually pushed.
        handler_labels = [(active_label, owns_module_frame_attempt)]
        if pre_frame_label is not None and pre_frame_label != active_label:
            handler_labels = [(active_label, True), (pre_frame_label, False)]
        prev_label = active_label
        self.function_exception_label = None
        for label, owns_entry_attempt in handler_labels:
            with self._suppress_check_exception(emit_on_exit=False):
                self.emit(MoltOp(kind="LABEL", args=[label], result=MoltValue("none")))
                # A failed import retracts its publication (importlib's
                # _load_unlocked). The entry runs as __main__ and stays
                # published after it fails, as CPython keeps sys.modules
                # ["__main__"] for a failing script or -m module; shutdown's
                # module retirement then clears that namespace like any
                # other. The entry retracts nothing: the runtime resolves a
                # retraction through the initializer's live spec name, which
                # for the entry is __main__ even when the catalog alias is
                # named.
                if module_failure_cleanup and not self.is_entry_module:
                    module_name_val = MoltValue(self.next_var(), type_hint="str")
                    self.emit(
                        MoltOp(
                            kind="CONST_STR",
                            args=[self.module_name],
                            result=module_name_val,
                        )
                    )
                    self.emit(
                        MoltOp(
                            kind="MODULE_CACHE_DEL",
                            args=[module_name_val],
                            result=MoltValue("none"),
                        )
                    )
            self._emit_restore_exception_stack_depth()
            self._emit_raise_if_pending()
            if owns_entry_attempt and module_failure_cleanup:
                self.emit(MoltOp(kind="TRACE_EXIT", args=[], result=MoltValue("none")))
            self._emit_unwind_terminator()
        entry_failure_label = self.funcs_map[self.current_func_name].get(
            "frame_entry_failure_label"
        )
        if entry_failure_label is not None:
            # Entry precedes exception-stack baselines and local initialization.
            # Its cleanup owns only the attempted frame entry;
            # the ordinary body handler would read uninitialized cleanup SSA.
            with self._suppress_check_exception(emit_on_exit=False):
                self.emit(
                    MoltOp(
                        kind="LABEL",
                        args=[entry_failure_label],
                        result=MoltValue("none"),
                    )
                )
                self._emit_unwind_terminator()
        self.function_exception_label = prev_label

    def _ends_with_return(self) -> bool:
        return bool(
            self.current_ops
            and self.current_ops[-1].kind in (FrontendKinds.ret, FrontendKinds.ret_void)
        )

    def resume_function(self, name: str) -> None:
        if (
            self.current_func_name != name
            and "source_callable_body" not in self.funcs_map[self.current_func_name]
        ):
            self._emit_function_exception_handler()
        self.current_func_name = name
        self.current_ops = self.funcs_map[name]["ops"]
