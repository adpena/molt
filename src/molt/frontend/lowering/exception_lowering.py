"""ExceptionLoweringMixin: exception construction, unwinds, and try/except CFG.

Move-only extraction from frontend/__init__.py. This lowering authority owns
exception object construction, unbound/error guards, active exception handler
cleanup, finalbody/control-flow unwinds, raise exits, pending exception checks,
and the synchronous try/except split CFG shared by control-flow, function, loop,
call, import, annotation, comprehension, and async visitors.
"""

from __future__ import annotations

from molt.frontend.lowering.op_kinds_generated import ExceptionEdgeKind

import ast
from typing import Literal, Sequence, get_args

from molt.frontend._types import (
    ActiveException,
    BuiltinLayout,
    AsyncContextExit,
    HandlerLevel,
    MoltOp,
    MoltValue,
    LoadedContextExit,
    loaded_method_self_name,
    TryScope,
)
from molt.frontend._mixin_base import GeneratorMixinBase
from molt.frontend.exception_kinds_generated import (
    BUILTIN_EXCEPTION_CODES,
    BUILTIN_EXCEPTION_LAYOUT_KINDS,
)
from molt.frontend.diagnostics import FrontendDiagnostic as Diagnostic
from molt.frontend.diagnostics import FrontendRejection, raise_compatibility_error


SyntaxErrorName = Literal[
    "SyntaxError", "IndentationError", "TabError", "UnicodeEncodeError"
]


SyntaxErrorAttribute = Literal[
    "msg",
    "filename",
    "lineno",
    "offset",
    "text",
    "end_lineno",
    "end_offset",
    "print_file_and_line",
]
SYNTAX_ERROR_ATTRIBUTES: tuple[SyntaxErrorAttribute, ...] = get_args(
    SyntaxErrorAttribute
)


class MoltSyntaxError(ast.expr):
    """Compiler-owned source rejection with a fixed builtin identity.

    Ordinary AST argument children retain normal constant/tuple lowering and
    lexical/source traversal. Only the exception class identity is protected.
    """

    _fields = ("exception_name", "args", "attribute_names", "attribute_values")

    def __init__(
        self,
        exception_name: SyntaxErrorName,
        args: list[ast.expr],
        attribute_overrides: list[tuple[SyntaxErrorAttribute, ast.expr]],
    ) -> None:
        super().__init__()
        self.exception_name = exception_name
        self.args = args
        # Keep values as ordinary AST children, so every visitor sees them.
        self.attribute_names = [name for name, _value in attribute_overrides]
        self.attribute_values = [value for _name, value in attribute_overrides]


class ExceptionLoweringMixin(GeneratorMixinBase):
    def visit_MoltSyntaxError(self, node: MoltSyntaxError) -> MoltValue:
        args = [self.visit(arg) for arg in node.args]
        error = self._emit_exception_new_from_args(node.exception_name, args)
        self._emit_raise_if_pending()
        # CPython can attach parser location state after construction without
        # updating args. Restore only the observed differences, through the
        # same typed exception attributes used by ordinary Python stores.
        for name, expression in zip(
            node.attribute_names, node.attribute_values, strict=True
        ):
            value = self.visit(expression)
            self._emit_attribute_store(error, None, None, name, value)
            self._emit_raise_if_pending()
        return error

    def _emit_exception_class(self, name: str) -> MoltValue:
        kind_val = MoltValue(self.next_var(), type_hint="str")
        self.emit(MoltOp(kind="CONST_STR", args=[name], result=kind_val))
        class_val = MoltValue(self.next_var(), type_hint="type")
        self.emit(MoltOp(kind="EXCEPTION_CLASS", args=[kind_val], result=class_val))
        return class_val

    def _emit_exception_new_from_args(
        self, kind: str, args: list[MoltValue]
    ) -> MoltValue:
        """Construct the builtin exception class ``kind`` from positional args.

        The class travels as its `BuiltinExc` tag, never as a spelling: every
        builtin exception has one (runtime/exception_kinds.toml).
        """
        kind_tag = BUILTIN_EXCEPTION_CODES[kind]
        metadata = {"exception_name": kind, "exception_tag": kind_tag}
        exc_val = MoltValue(self.next_var(), type_hint="exception")
        # The tag construction fixes the builtin layout (errno promotion keeps
        # the OSError layout), so the fact survives every callback.
        self._stamp_exact_class(
            exc_val, BuiltinLayout(BUILTIN_EXCEPTION_LAYOUT_KINDS[kind]), durable=True
        )
        if not args:
            self.emit(
                MoltOp(
                    kind="EXCEPTION_NEW_BUILTIN_EMPTY",
                    args=[],
                    result=exc_val,
                    metadata=metadata,
                )
            )
            return exc_val
        if len(args) == 1:
            self.emit(
                MoltOp(
                    kind="EXCEPTION_NEW_BUILTIN_ONE",
                    args=[args[0]],
                    result=exc_val,
                    metadata=metadata,
                )
            )
            return exc_val
        args_val = MoltValue(self.next_var(), type_hint="tuple")
        self.emit(MoltOp(kind="TUPLE_NEW", args=args, result=args_val))
        self.emit(
            MoltOp(
                kind="EXCEPTION_NEW_BUILTIN",
                args=[args_val],
                result=exc_val,
                metadata=metadata,
            )
        )
        return exc_val

    def _emit_exception_new(self, kind: str, message: str | MoltValue) -> MoltValue:
        args: list[MoltValue] = []
        if isinstance(message, MoltValue):
            if message.type_hint == "str":
                args = [message]
            else:
                args = [self._emit_str_from_obj(message)]
        elif message:
            msg_val = MoltValue(self.next_var(), type_hint="str")
            self.emit(MoltOp(kind="CONST_STR", args=[message], result=msg_val))
            args = [msg_val]
        return self._emit_exception_new_from_args(kind, args)

    def _emit_missing_value(self) -> MoltValue:
        missing = MoltValue(self.next_var(), type_hint="missing")
        self.emit(MoltOp(kind="MISSING", args=[], result=missing))
        return missing

    def _emit_unbound_local_guard(self, value: MoltValue, name: str) -> None:
        missing = self._emit_missing_value()
        is_missing = MoltValue(self.next_var(), type_hint="bool")
        self.emit(MoltOp(kind="IS", args=[value, missing], result=is_missing))
        self.emit(MoltOp(kind="IF", args=[is_missing], result=MoltValue("none")))
        if self.current_func_name == "molt_main":
            msg = f"name '{name}' is not defined"
            err_val = self._emit_exception_new("NameError", msg)
        else:
            msg = (
                "cannot access local variable "
                f"'{name}' where it is not associated with a value"
            )
            err_val = self._emit_exception_new("UnboundLocalError", msg)
        self._emit_raise(err_val, origin=True)
        self.emit(MoltOp(kind="END_IF", args=[], result=MoltValue("none")))

    def _emit_unbound_free_guard(self, value: MoltValue, name: str) -> None:
        missing = self._emit_missing_value()
        is_missing = MoltValue(self.next_var(), type_hint="bool")
        self.emit(MoltOp(kind="IS", args=[value, missing], result=is_missing))
        self.emit(MoltOp(kind="IF", args=[is_missing], result=MoltValue("none")))
        msg = (
            "cannot access free variable "
            f"'{name}' where it is not associated with a value in enclosing scope"
        )
        err_val = self._emit_exception_new("NameError", msg)
        self._emit_raise(err_val, origin=True)
        self.emit(MoltOp(kind="END_IF", args=[], result=MoltValue("none")))

    def _emit_type_error(self, message: str | MoltValue) -> None:
        err_val = self._emit_exception_new("TypeError", message)
        self._emit_raise(err_val, origin=True)

    def _emit_builtin_exception_match(
        self, exc_val: MoltValue, builtin_name: str
    ) -> MoltValue:
        """Match a builtin exception class by its `BuiltinExc` code.

        Language protocols (async iteration's termination class) use it, and so
        do source handlers whose names the binding proof resolves to builtins;
        an unproved handler name keeps the live lookup in _emit_exception_match.
        """
        tag = BUILTIN_EXCEPTION_CODES[builtin_name]
        result = MoltValue(self.next_var(), type_hint="bool")
        self.emit(
            MoltOp(
                kind="EXCEPTION_MATCH_BUILTIN",
                args=[exc_val],
                result=result,
                metadata={"exception_name": builtin_name, "exception_tag": tag},
            )
        )
        return result

    def _emit_exception_match(
        self, handler: ast.ExceptHandler, exc_val: MoltValue
    ) -> MoltValue:
        if handler.type is None:
            res = MoltValue(self.next_var(), type_hint="bool")
            self.emit(MoltOp(kind="CONST_BOOL", args=[1], result=res))
            return res
        # The dispatch cleared the pending exception, so a handler expression
        # (`except mod.Error`) evaluates with no exception pending.
        # A handler the binding proof resolves to builtin exception classes
        # matches by class code: no name lookup, no handler validation (a
        # builtin exception class is always a valid handler), no tuple.
        items = (
            handler.type.elts if isinstance(handler.type, ast.Tuple) else [handler.type]
        )
        names = [self._proven_builtin_name(item) for item in items]
        if items and all(
            name is not None
            and name in BUILTIN_EXCEPTION_CODES
            and self._builtin_exception_is_available(name)
            for name in names
        ):
            matched: MoltValue | None = None
            for name in names:
                assert name is not None
                one = self._emit_builtin_exception_match(exc_val, name)
                if matched is None:
                    matched = one
                    continue
                either = MoltValue(self.next_var(), type_hint="bool")
                self.emit(MoltOp(kind="OR", args=[matched, one], result=either))
                matched = either
            assert matched is not None
            return matched
        class_val = self.visit(handler.type)
        if class_val is None:
            self.emit(
                MoltOp(
                    kind="EXCEPTION_SET_LAST",
                    args=[exc_val],
                    result=MoltValue("none"),
                )
            )
            raise_compatibility_error(
                self.compat,
                handler,
                FrontendRejection(
                    Diagnostic.CONTROL_FLOW,
                    "except (unsupported handler)",
                    "use a lowered exception name or tuple",
                    "handler expression could not be lowered",
                ),
            )
        # Exception handlers validate every top-level tuple item before matching
        # canonical inheritance; isinstance permits invalid handlers and invokes
        # user metaclass hooks that the exception protocol must not call.
        matched = self._emit_intrinsic_call(
            "molt_exception_match_handler", [exc_val, class_val], type_hint="bool"
        )
        # The dispatch suppresses statement checks. An error from the handler
        # expression or from the match (an invalid handler's TypeError) is a
        # new exception, so it leaves through the try's pending cleanup.
        label = self._raise_exit_region_label()
        if label is not None:
            self.emit(
                MoltOp(
                    kind="CHECK_EXCEPTION",
                    exception_edge=ExceptionEdgeKind.ORIGIN,
                    args=[label],
                    result=MoltValue("none"),
                )
            )
        return matched

    def _active_exception_value(self, exc: ActiveException) -> MoltValue:
        return exc.value

    def _emit_exception_handler_exit_cleanup(
        self, exc: ActiveException | None = None
    ) -> None:
        if exc is not None:
            handlers = [exc] if exc.is_handler else []
        else:
            handlers = [entry for entry in self.active_exceptions if entry.is_handler]
        if not handlers:
            return
        cleared_ctx = MoltValue(self.next_var(), type_hint="None")
        self.emit(MoltOp(kind="CONST_NONE", args=[], result=cleared_ctx))
        self.emit(
            MoltOp(
                kind="EXCEPTION_CONTEXT_SET",
                args=[cleared_ctx],
                result=MoltValue("none"),
            )
        )
        self._emit_active_handler_name_deletes(handlers)

    def _emit_active_handler_name_deletes(
        self, handlers: list["ActiveException"]
    ) -> None:
        """Delete the `except ... as NAME` target bindings for `handlers`.

        CPython lowers `except E as e:` to an implicit ``finally: del e`` that
        runs on *every* exit edge of the handler — normal fall-through, return,
        break/continue, and an exception escaping the handler body.  The normal
        and return/break paths route through `_emit_exception_handler_exit_cleanup`
        (which also clears the handling context); a `raise` inside the handler
        must delete the same names without clearing the context it just captured
        into the new exception.  Deleting the name only drops the binding — the
        exception object itself stays alive via any reference already taken
        (e.g. `raise X from e`).
        """
        for entry in reversed(handlers):
            if entry.handler_name:
                self._emit_delete_name(entry.handler_name, allow_missing=True)

    def _emit_escaping_handler_name_deletes(self) -> None:
        """Delete `except ... as NAME` targets for handlers a `raise` escapes.

        A `raise` only leaves an active handler — and so only runs that
        handler's implicit ``del NAME`` — when it is not caught by a `try`
        opened *after* the handler body began.  `handler_try_depth` records the
        live `try` nesting at the handler's entry; a handler is escaped iff the
        current live depth is no deeper than that recorded value (no inner
        `try` is protecting the raise).  Handlers protected by a nested `try`
        (whose own cleanup deletes their name when control actually leaves them)
        are left untouched.
        """
        if not self.active_exceptions:
            return
        live_depth = len(self.try_end_labels)
        escaped = [
            entry
            for entry in self.active_exceptions
            if entry.is_handler and live_depth <= entry.handler_try_depth
        ]
        self._emit_active_handler_name_deletes(escaped)

    def _emit_try_start(self, label: int, *, level: HandlerLevel) -> None:
        """Open the lexical region of `label`. A lazy region declares that
        its handler opens the level on entry; the exception-region model
        reads that declaration (op field `lazy_handler_level`)."""
        self.emit(
            MoltOp(
                kind="TRY_START",
                args=[label],
                result=MoltValue("none"),
                lazy_handler_level=level is HandlerLevel.LAZY,
            )
        )

    def _emit_guarded_body(
        self,
        body: list[ast.stmt],
    ) -> bool:
        """Emit cleanup and report whether every normal source path leaves."""
        if not body:
            return False
        # Handler, else and finally bodies need a real cleanup continuation.
        # Per-statement checks miss exceptions inside a nonlocal unwind and
        # can dispatch past the enclosing finally. One scope also avoids the
        # old recursive lowering of long guarded statement lists.
        cleanup_label = self.next_label()
        # Zero-cost: the body opens no handler level. A normal exit only
        # closes the region; the failure continuation opens the level after
        # its region end and releases it.
        scope = TryScope(
            finalbody=None, handler_label=cleanup_label, level=HandlerLevel.LAZY
        )
        self.try_scopes.append(scope)
        self.try_end_labels.append(cleanup_label)
        self._emit_try_start(cleanup_label, level=scope.level)
        try:
            terminated = self._visit_block(body)
        finally:
            self.try_end_labels.pop()
            self.try_scopes.pop()
        done_label = None
        if not terminated:
            done_label = self.next_label()
            self.emit(
                MoltOp(kind="TRY_END", args=[cleanup_label], result=MoltValue("none"))
            )
            self.emit(MoltOp(kind="JUMP", args=[done_label], result=MoltValue("none")))
        self.emit(MoltOp(kind="LABEL", args=[cleanup_label], result=MoltValue("none")))
        self.emit(
            MoltOp(kind="TRY_END", args=[cleanup_label], result=MoltValue("none"))
        )
        self.emit(MoltOp(kind="EXCEPTION_PUSH", args=[], result=MoltValue("none")))
        self.emit(MoltOp(kind="EXCEPTION_POP", args=[], result=MoltValue("none")))
        if done_label is not None:
            self.emit(MoltOp(kind="LABEL", args=[done_label], result=MoltValue("none")))
        # Successful nonlocal exits already left. The failure continuation is
        # reachable even if every source-level path ends with return/raise.
        self.block_terminated = False
        return terminated

    def _emit_finalbody(
        self,
        scope: TryScope,
    ) -> None:
        assert scope.finalbody is not None
        prior_running = scope.finalbody_running
        prior_loops = self.loop_scopes
        scope.finalbody_running = True
        # A nonlocal transfer can inline this body inside younger loops. Its
        # break/continue destinations still belong to the try's lexical site.
        self.loop_scopes = list(scope.lexical_loops)
        self.return_unwind_depth += 1
        try:
            self._emit_guarded_body(scope.finalbody)
        finally:
            self.return_unwind_depth -= 1
            self.loop_scopes = prior_loops
            scope.finalbody_running = prior_running

    def _emit_context_entry(
        self,
        action: AsyncContextExit,
        enter: MoltValue,
    ) -> MoltValue:
        """An `async with` entry: release the captured `__aexit__` if entry
        fails, without calling it."""
        prior_suppress = self.try_suppress_depth
        self.try_suppress_depth = None
        try:
            failed = self.next_label()
            done = self.next_label()
            # Zero-cost: entry opens no handler level; the failure path opens
            # it after its region end, so a clean entry pays no push or pop.
            self.try_end_labels.append(failed)
            self._emit_try_start(failed, level=HandlerLevel.LAZY)
            try:
                awaitable = self._emit_call_bound_or_func(enter, [])
                self._emit_raise_if_pending()
                entered = self._emit_await_value(awaitable)
            finally:
                self.try_end_labels.pop()
            self.emit(MoltOp(kind="TRY_END", args=[failed], result=MoltValue("none")))
            self.emit(MoltOp(kind="JUMP", args=[done], result=MoltValue("none")))
            self.emit(MoltOp(kind="LABEL", args=[failed], result=MoltValue("none")))
            self.emit(MoltOp(kind="TRY_END", args=[failed], result=MoltValue("none")))
            self.emit(MoltOp(kind="EXCEPTION_PUSH", args=[], result=MoltValue("none")))
            with self._suppress_check_exception(emit_on_exit=False):
                self._clear_scratch_cell(action.callback)
                self.emit(
                    MoltOp(kind="EXCEPTION_POP", args=[], result=MoltValue("none"))
                )
            self._emit_raise_exit()
            self.emit(MoltOp(kind="LABEL", args=[done], result=MoltValue("none")))
            return entered
        finally:
            self.try_suppress_depth = prior_suppress

    def _emit_context_body(
        self,
        node: ast.With | ast.AsyncWith,
        entered: MoltValue,
        action: LoadedContextExit | AsyncContextExit,
    ) -> None:
        """One protected body/cleanup authority for sync and async managers."""
        handler = self.next_label()
        done = self.next_label()
        scope = TryScope(
            finalbody=None,
            handler_label=handler,
            done_label=done,
            context_exit=action,
            # Zero-cost: the body opens no handler level; the handler opens
            # it on entry, so a clean exit pays no push or pop.
            level=HandlerLevel.LAZY,
        )
        self.try_scopes.append(scope)
        self.try_end_labels.append(handler)
        self._emit_try_start(handler, level=scope.level)
        self.control_flow_depth += 1
        unbound_snapshot = set(self.unbound_check_names)
        prior_terminated = self.block_terminated
        self.block_terminated = False
        try:
            target = node.items[0].optional_vars
            if target is not None:
                self._emit_assign_target(target, entered, None)
            terminated = self._visit_block(node.body)
        finally:
            self.unbound_check_names = unbound_snapshot
            self.block_terminated = prior_terminated
            self.control_flow_depth -= 1
            self.try_end_labels.pop()
            self.try_scopes.pop()
        if not terminated:
            self.emit(MoltOp(kind="TRY_END", args=[handler], result=MoltValue("none")))
            self._emit_context_exit(action, level=scope.level)
            self.emit(MoltOp(kind="JUMP", args=[done], result=MoltValue("none")))
        self.emit(MoltOp(kind="LABEL", args=[handler], result=MoltValue("none")))
        self.emit(MoltOp(kind="TRY_END", args=[handler], result=MoltValue("none")))
        # The handler opens the level the body never paid for, before it
        # reads the pending exception, so it runs at today's depth.
        self.emit(MoltOp(kind="EXCEPTION_PUSH", args=[], result=MoltValue("none")))
        scope.level = HandlerLevel.PUSHED
        pending = MoltValue(self.next_var(), type_hint="exception")
        with self._suppress_check_exception(emit_on_exit=False):
            self.emit(MoltOp(kind="EXCEPTION_LAST_PENDING", args=[], result=pending))
            # The observer's MatchRef is released at the body frame pop.
            # Cleanup needs an independent owned root, not an SSA copy of
            # that region-owned reference. Ordinary drop insertion owns it.
            saved = MoltValue(self.next_var(), type_hint="exception")
            self.emit(MoltOp(kind="BINDING_ALIAS", args=[pending], result=saved))
            self.emit(MoltOp(kind="EXCEPTION_CLEAR", args=[], result=MoltValue("none")))
        self._emit_context_exit(action, exception=saved)
        self.emit(MoltOp(kind="LABEL", args=[done], result=MoltValue("none")))
        self._expire_exact_class_facts()

    def _emit_loaded_context_entry(
        self, manager: MoltValue
    ) -> tuple[LoadedContextExit, MoltValue]:
        """A synchronous `with`'s entry (HF-1025): `__enter__` and `__exit__`
        by type-only lookup in the target's order (`__exit__` first from 3.14),
        either missing raising before `__enter__` runs, then `__enter__`."""
        names = (
            ("__exit__", "__enter__")
            if self.target_python >= (3, 14)
            else ("__enter__", "__exit__")
        )
        pairs: dict[str, MoltValue] = {}
        for name in names:
            pairs[name] = self._emit_special_method_load(manager, name)
            self._emit_raise_if_pending()
        enter_pair = pairs["__enter__"]
        exit_pair = pairs["__exit__"]
        exit_self = loaded_method_self_name(self._op_by_result[exit_pair.name])
        receiver_builder = None
        if self.is_async():
            # The receiver word cannot cross a suspension; the builder can.
            receiver_builder = self._new_call_args_builder("stack")
            self.emit(
                MoltOp(
                    kind="CALLARGS_PUSH_METHOD_RECEIVER",
                    args=[receiver_builder],
                    result=MoltValue("none"),
                    metadata={"self_or_null": exit_self},
                )
            )
        # A builtin file's `__enter__` returns the file itself.
        hint = (
            manager.type_hint
            if manager.type_hint in {"file_text", "file_bytes"}
            else "Any"
        )
        entered = MoltValue(self.next_var(), type_hint=hint)
        self.emit(
            MoltOp(
                kind="CALL_LOADED_METHOD",
                args=[enter_pair],
                result=entered,
                metadata={
                    "self_or_null": loaded_method_self_name(
                        self._op_by_result[enter_pair.name]
                    ),
                    # The call consumes the loaded pair, as CPython's does.
                    "argument_custody": ["transferred", "transferred"],
                },
            )
        )
        self._emit_raise_if_pending()
        action = LoadedContextExit(
            pair=exit_pair,
            self_or_null=exit_self,
            receiver_builder=receiver_builder,
        )
        return action, entered

    def _context_exit_arguments(
        self, error: MoltValue, exception: MoltValue | None
    ) -> list[MoltValue]:
        """`__exit__`'s positional arguments: three Nones for a clean exit,
        else the exception's class, the exception and its traceback."""
        if exception is None:
            return [error, error, error]
        kind = MoltValue(self.next_var(), type_hint="Any")
        self.emit(MoltOp(kind="TYPE_OF", args=[error], result=kind))
        traceback = MoltValue(self.next_var(), type_hint="Any")
        self.emit(
            MoltOp(
                kind="GETATTR_GENERIC_OBJ",
                args=[error, "__traceback__"],
                result=traceback,
            )
        )
        return [kind, error, traceback]

    def _emit_context_exit(
        self,
        action: LoadedContextExit | AsyncContextExit,
        *,
        exception: MoltValue | None = None,
        level: HandlerLevel = HandlerLevel.PUSHED,
    ) -> None:
        """Retain handled context through exit invocation, await and truth test.

        The consumed body cannot catch an exit failure. A separate cleanup
        continuation restores the enclosing context on every exceptional path.
        Normal exits never truth-test the callback's ignored return value.
        `level` says whether the body's handler level exists to pop: a clean
        or nonlocal exit of a zero-cost body has none.
        """
        if level is HandlerLevel.PUSHED:
            self.emit(MoltOp(kind="EXCEPTION_POP", args=[], result=MoltValue("none")))
        guarded = exception is not None
        cleanup = self.next_label() if guarded else None
        done = self.next_label() if guarded else None
        prior_suppress = self.try_suppress_depth
        self.try_suppress_depth = None
        if cleanup is not None:
            self.emit(MoltOp(kind="EXCEPTION_PUSH", args=[], result=MoltValue("none")))
            self.try_end_labels.append(cleanup)
            self.emit(
                MoltOp(kind="TRY_START", args=[cleanup], result=MoltValue("none"))
            )
        try:
            try:
                if exception is None:
                    error = MoltValue(self.next_var(), type_hint="None")
                    self.emit(MoltOp(kind="CONST_NONE", args=[], result=error))
                else:
                    error = exception
                    self.emit(
                        MoltOp(
                            kind="EXCEPTION_CONTEXT_SET",
                            args=[error],
                            result=MoltValue("none"),
                        )
                    )
                if isinstance(action, LoadedContextExit):
                    # The `__exit__` pair loaded at entry (HF-1025). The call
                    # adopts its operands; the caller still re-raises the
                    # exception unless `__exit__` suppresses it.
                    arguments = self._context_exit_arguments(error, exception)
                    result = MoltValue(self.next_var(), type_hint="Any")
                    if action.receiver_builder is None:
                        self.emit(
                            MoltOp(
                                kind="CALL_LOADED_METHOD",
                                args=[action.pair, *arguments],
                                result=result,
                                metadata={
                                    "self_or_null": action.self_or_null,
                                    # A dynamic call adopts every operand,
                                    # as CPython's CALL does; ownership
                                    # retains what an exit still reads.
                                    "argument_custody": ["transferred"]
                                    * (2 + len(arguments)),
                                },
                            )
                        )
                    else:
                        builder = action.receiver_builder
                        for argument in arguments:
                            self.emit(
                                MoltOp(
                                    kind="CALLARGS_PUSH_POS",
                                    args=[builder, argument],
                                    result=MoltValue(self.next_var(), type_hint="None"),
                                )
                            )
                        self.emit(
                            MoltOp(
                                kind="CALL_BIND",
                                args=[action.pair, builder],
                                result=result,
                            )
                        )
                    self._emit_raise_if_pending()
                else:
                    callback = self._consume_scratch_cell(action.callback)
                    args = self._context_exit_arguments(error, exception)
                    awaitable = self._emit_call_bound_or_func(callback, args)
                    self._emit_raise_if_pending()
                    result = self._emit_await_value(awaitable)
                if exception is not None:
                    not_suppressed = MoltValue(self.next_var(), type_hint="bool")
                    self.emit(MoltOp(kind="NOT", args=[result], result=not_suppressed))
            finally:
                if cleanup is not None:
                    self.try_end_labels.pop()
            if cleanup is not None:
                assert done is not None
                if exception is not None:
                    error = exception
                self.emit(
                    MoltOp(kind="TRY_END", args=[cleanup], result=MoltValue("none"))
                )
                self.emit(
                    MoltOp(kind="EXCEPTION_POP", args=[], result=MoltValue("none"))
                )
                if exception is not None:
                    self.emit(
                        MoltOp(
                            kind="IF", args=[not_suppressed], result=MoltValue("none")
                        )
                    )
                    self._emit_raise(error, origin=False)
                    self.emit(MoltOp(kind="END_IF", args=[], result=MoltValue("none")))
                self.emit(MoltOp(kind="JUMP", args=[done], result=MoltValue("none")))
                self.emit(
                    MoltOp(kind="LABEL", args=[cleanup], result=MoltValue("none"))
                )
                self.emit(
                    MoltOp(kind="TRY_END", args=[cleanup], result=MoltValue("none"))
                )
                self.emit(
                    MoltOp(kind="EXCEPTION_POP", args=[], result=MoltValue("none"))
                )
                self._emit_raise_if_pending()
                self.emit(MoltOp(kind="LABEL", args=[done], result=MoltValue("none")))
        finally:
            self.try_suppress_depth = prior_suppress

    def _emit_control_flow_scope_unwind(
        self,
        scopes: Sequence[TryScope],
    ) -> list[int]:
        unwind_scopes = list(scopes)
        if not unwind_scopes:
            return []
        popped_labels: list[int] = []
        prior_scopes = self.try_scopes
        prior_active = self.active_exceptions
        self.try_scopes = list(prior_scopes)
        self.active_exceptions = list(prior_active)
        try:
            for scope in reversed(unwind_scopes):
                if not self.try_scopes or self.try_scopes[-1] is not scope:
                    raise AssertionError(
                        "control-flow unwind must consume a scope suffix"
                    )
                # A nested manager must finish while its enclosing handler's
                # exception and target binding remain visible to callbacks.
                for entry in reversed(self.active_exceptions):
                    if entry.is_handler and entry.scope is scope:
                        self._emit_exception_handler_exit_cleanup(entry)
                if scope.handler_label in self.try_end_labels:
                    if self.try_end_labels[-1] != scope.handler_label:
                        raise AssertionError(
                            "control-flow unwind tried to pop handler label "
                            f"{scope.handler_label}, active labels={self.try_end_labels}"
                        )
                    popped_labels.append(self.try_end_labels.pop())
                self.try_scopes.pop()
                self.active_exceptions = [
                    entry
                    for entry in self.active_exceptions
                    if entry.scope is not scope
                ]
                if scope.context_exit is not None:
                    self.emit(
                        MoltOp(
                            kind="TRY_END",
                            args=[scope.handler_label],
                            result=MoltValue("none"),
                        )
                    )
                    self._emit_context_exit(scope.context_exit, level=scope.level)
                else:
                    if scope.level is HandlerLevel.PUSHED:
                        self.emit(
                            MoltOp(
                                kind="EXCEPTION_POP", args=[], result=MoltValue("none")
                            )
                        )
                    elif scope.level is HandlerLevel.LAZY:
                        # No level to pop: close the lexical region, which the
                        # transfer leaves before its own TRY_END.
                        self.emit(
                            MoltOp(
                                kind="TRY_END",
                                args=[scope.handler_label],
                                result=MoltValue("none"),
                            )
                        )
                    self._emit_raise_if_pending()
                if scope.finalbody and not scope.finalbody_running:
                    self._emit_finalbody(scope)
                    self._emit_raise_if_pending()
        finally:
            self.try_scopes = prior_scopes
            self.active_exceptions = prior_active
        return popped_labels

    def _restore_control_flow_unwind_labels(self, popped_labels: Sequence[int]) -> None:
        for label in reversed(popped_labels):
            self.try_end_labels.append(label)

    def _emit_trace_origin(self, exc: MoltValue) -> None:
        """Record the current frame on ``exc``'s traceback, as CPython does where
        an exception originates (a ``raise X``, a failing ``assert`` or an
        error the compiler raises). A re-raise records nothing."""
        self.emit(
            MoltOp(
                kind="CALL",
                args=["molt_exception_trace_prepend", exc],
                result=MoltValue(self.next_var(), type_hint="None"),
            )
        )

    def _emit_raise(
        self, exc: MoltValue, *, origin: bool, continue_to_cleanup: bool = False
    ) -> None:
        """Raise ``exc``: the one producer of the RAISE operation.

        ``origin`` says whether the exception originates here; every caller
        states it, so no compiler-raised error loses the current frame.

        RAISE only sets the pending exception; a handler runs at the next
        CHECK_EXCEPTION. Every raise therefore leaves at once through
        `_emit_raise_exit`, so no operation after it can run with the exception
        pending (HF-213: a raise inside an `if` fell through to the merge and
        the following call consumed an unbound sentinel). The only exception is
        a handler dispatch in which no clause matched: the operations that
        follow it are that try's cleanup (finally and the pending-exception
        path), which must still run, so ``continue_to_cleanup`` falls into them.
        """
        if origin:
            self._emit_trace_origin(exc)
        self.emit(MoltOp(kind="RAISE", args=[exc], result=MoltValue("none")))
        if not continue_to_cleanup:
            self._emit_raise_exit()

    def _raise_exit_region_label(self) -> int | None:
        """The label a raise here leaves through inside this function's try.

        Inside a try body that is the try's handler. Inside a handler dispatch
        (its checks suppressed) it is the try's pending cleanup, which restores
        the handler stack before the error propagates. None: no enclosing try.
        """
        if self.try_end_labels and (
            self.try_suppress_depth is None
            or len(self.try_end_labels) > self.try_suppress_depth
        ):
            return self.try_end_labels[-1]
        if self.try_handler_scopes:
            return self.try_handler_scopes[-1].done_label
        return None

    def _emit_raise_exit(self) -> None:
        label = self._raise_exit_region_label()
        if label is not None:
            self.emit(
                MoltOp(
                    kind="CHECK_EXCEPTION",
                    exception_edge=ExceptionEdgeKind.UNWIND,
                    args=[label],
                    result=MoltValue("none"),
                )
            )
            self.emit(MoltOp(kind="JUMP", args=[label], result=MoltValue("none")))
            return
        if self.function_exception_label is not None:
            self._emit_restore_exception_stack_depth()
            self.emit(
                MoltOp(
                    kind="CHECK_EXCEPTION",
                    exception_edge=ExceptionEdgeKind.UNWIND,
                    args=[self.function_exception_label],
                    result=MoltValue("none"),
                )
            )
            self.emit(
                MoltOp(
                    kind="JUMP",
                    args=[self.function_exception_label],
                    result=MoltValue("none"),
                )
            )
            return
        self._emit_unwind_terminator()

    def _emit_raise_if_pending(self) -> None:
        # Use the same fast inline flag check as check_exception instead
        # of the exception_last → is → not → if → raise pattern.  The old
        # pattern produced stale-exception re-raise bugs because
        # exception_last() and the inline flag byte could disagree, and
        # the Cranelift-compiled if/raise/end_if sometimes executed the
        # raise unconditionally.
        handler_label: int | None
        if self.try_end_labels:
            handler_label = self.try_end_labels[-1]
        else:
            handler_label = self.function_exception_label
        if handler_label is not None:
            if self._is_module_entry():
                self._emit_line_marker_force()
            self.emit(
                MoltOp(
                    kind="CHECK_EXCEPTION",
                    exception_edge=ExceptionEdgeKind.UNWIND,
                    args=[handler_label],
                    result=MoltValue("none"),
                )
            )

    def _emit_handler_dispatch(
        self,
        handlers: list[ast.ExceptHandler],
        exc_val: MoltValue,
        scope: TryScope,
    ) -> bool:
        """Run the first clause that matches the caught exception.

        As in CPython, where PUSH_EXC_INFO precedes CHECK_EXC_MATCH, the caught
        exception is the handled one while the clauses match: an error that a
        handler expression or the match raises chains it as `__context__`.
        No clause matches: the exception is raised again into the cleanup.
        The pending exception is cleared once, first, so the handled slot never
        holds an exception that is still pending, and no clause clears again.
        """
        self.emit(MoltOp(kind="EXCEPTION_CLEAR", args=[], result=MoltValue("none")))
        self.emit(
            MoltOp(
                kind="EXCEPTION_CONTEXT_SET", args=[exc_val], result=MoltValue("none")
            )
        )
        return self._emit_handler_clauses(handlers, exc_val, scope)

    def _emit_handler_clauses(
        self,
        handlers: list[ast.ExceptHandler],
        exc_val: MoltValue,
        scope: TryScope,
    ) -> bool:
        if not handlers:
            self._emit_raise(exc_val, origin=False, continue_to_cleanup=True)
            return True
        handler = handlers[0]
        match_val = self._emit_exception_match(handler, exc_val)
        self.emit(MoltOp(kind="IF", args=[match_val], result=MoltValue("none")))
        if handler.name:
            if self.current_func_name == "molt_main":
                self.module_global_mutations.add(handler.name)
            self._clear_import_binding_origin(handler.name)
            self._store_local_value(handler.name, exc_val)
        exc_entry = ActiveException(
            value=exc_val,
            handler_name=handler.name,
            is_handler=True,
            scope=scope,
            handler_try_depth=len(self.try_end_labels),
        )
        self.active_exceptions.append(exc_entry)
        matched_terminated = self._emit_guarded_body(handler.body)
        if not self.block_terminated:
            self._emit_exception_handler_exit_cleanup(exc_entry)
        self.active_exceptions.pop()
        self.emit(MoltOp(kind="ELSE", args=[], result=MoltValue("none")))
        unmatched_terminated = self._emit_handler_clauses(handlers[1:], exc_val, scope)
        self.emit(MoltOp(kind="END_IF", args=[], result=MoltValue("none")))
        return matched_terminated and unmatched_terminated

    def _emit_sync_try_except_split(
        self,
        node: ast.Try,
        scope: TryScope,
        unbound_snapshot_try: set[str],
        prior_terminated: bool,
    ) -> None:
        # The protected body opens no handler level: the handler pushes it on
        # entry (HandlerLevel.LAZY), so a `try` that raises nothing makes no
        # runtime call.
        scope.level = HandlerLevel.LAZY
        try_exc_label = self.next_label()
        try_normal_label = self.next_label()
        try_pending_cleanup_label = self.next_label()
        try_else_cleanup_label = self.next_label()
        try_done_label = self.next_label()
        scope.handler_label = try_exc_label
        scope.done_label = try_pending_cleanup_label
        self.try_end_labels.append(try_exc_label)
        self._emit_try_start(try_exc_label, level=scope.level)
        body_terminated = self._visit_block(node.body)
        self.block_terminated = False
        if not body_terminated:
            self.emit(
                MoltOp(
                    kind="TRY_END",
                    args=[try_exc_label],
                    result=MoltValue("none"),
                )
            )
            self.emit(
                MoltOp(kind="JUMP", args=[try_normal_label], result=MoltValue("none"))
            )
        self.emit(
            MoltOp(
                kind="LABEL",
                args=[try_exc_label],
                result=MoltValue("none"),
            )
        )
        self.emit(
            MoltOp(
                kind="TRY_END",
                args=[try_exc_label],
                result=MoltValue("none"),
            )
        )
        # The handler opens the level the protected body never paid for,
        # right after its region end (a raise this function catches itself
        # pushes it before its own region end: local_raise_transfer).
        self.emit(MoltOp(kind="EXCEPTION_PUSH", args=[], result=MoltValue("none")))
        scope.level = HandlerLevel.PUSHED
        self.try_end_labels.pop()
        prior_suppress = self.try_suppress_depth
        self.try_suppress_depth = len(self.try_end_labels)
        self.try_handler_scopes.append(scope)

        exc_val = MoltValue(self.next_var(), type_hint="exception")
        self.emit(MoltOp(kind="EXCEPTION_LAST_PENDING", args=[], result=exc_val))

        handlers_terminated = self._emit_handler_dispatch(node.handlers, exc_val, scope)
        self.emit(
            MoltOp(
                kind="JUMP",
                args=[try_pending_cleanup_label],
                result=MoltValue("none"),
            )
        )

        normal_terminated = body_terminated
        if not body_terminated:
            self.emit(
                MoltOp(
                    kind="LABEL",
                    args=[try_normal_label],
                    result=MoltValue("none"),
                )
            )
            if node.orelse:
                # The normal path never opened the level and its region is
                # closed: a nonlocal exit from the else body undoes nothing of
                # this try, and the path skips the pending pop.
                scope.level = HandlerLevel.CLOSED
                normal_terminated = self._emit_guarded_body(node.orelse)
                scope.level = HandlerLevel.PUSHED
                self.emit(
                    MoltOp(
                        kind="JUMP",
                        args=[try_else_cleanup_label],
                        result=MoltValue("none"),
                    )
                )
            else:
                self.emit(
                    MoltOp(kind="JUMP", args=[try_done_label], result=MoltValue("none"))
                )
        self.try_handler_scopes.pop()
        self.try_suppress_depth = prior_suppress
        self.emit(
            MoltOp(
                kind="LABEL",
                args=[try_pending_cleanup_label],
                result=MoltValue("none"),
            )
        )
        self.emit(MoltOp(kind="EXCEPTION_POP", args=[], result=MoltValue("none")))
        if node.orelse and not body_terminated:
            self.emit(
                MoltOp(
                    kind="LABEL",
                    args=[try_else_cleanup_label],
                    result=MoltValue("none"),
                )
            )
        terminated = normal_terminated and handlers_terminated
        if terminated:
            # Every executable entry to this cleanup already has a pending
            # exception. Keep the exceptional exit explicit in the CFG.
            self._emit_raise_exit()
        else:
            self._emit_raise_if_pending()
            self.emit(
                MoltOp(
                    kind="LABEL",
                    args=[try_done_label],
                    result=MoltValue("none"),
                )
            )
        self.try_scopes.pop()
        self.unbound_check_names = unbound_snapshot_try
        self.control_flow_depth -= 1
        self.block_terminated = prior_terminated or terminated
