"""Reducer call lowering helpers for ``CallVisitorMixin``.

This is a semantic F2 extraction from the call visitor, not a second dispatch
surface: full-consumption reducers (``sum``) and short-circuit reducers
(``any``/``all``) own their comprehension-fusion invariants here. Builtin
``sum()`` is its own operation, not an explicit ``+=`` loop: CPython compensates
its float additions, so a running total stands in for it only where every item
is an exact int.
"""

from __future__ import annotations

import ast
from collections.abc import Callable
from typing import cast

from molt.frontend._types import (
    MoltOp,
    MoltValue,
)
from molt.frontend.diagnostics import FrontendDiagnostic as Diagnostic
from molt.frontend.diagnostics import FrontendRejection
from molt.frontend._mixin_base import GeneratorMixinBase


class CallReductionMixin(GeneratorMixinBase):
    _EXACT_INT_BINOPS = (
        ast.Add,
        ast.Sub,
        ast.Mult,
        ast.FloorDiv,
        ast.Mod,
        ast.LShift,
        ast.RShift,
        ast.BitOr,
        ast.BitXor,
        ast.BitAnd,
    )

    def _sum_element_is_exact_int(
        self, expr: ast.expr, int_names: frozenset[str]
    ) -> bool:
        """``expr`` yields an exact int or bool, or raises, by its form alone:
        int literals, ``int_names`` (a counted range's items), the exact
        builtin ``len``, identity and membership tests, ``not``, and int-closed
        arithmetic, comparison and selection of such operands. Adding such
        values runs no Python code, and every mode of builtin ``sum()`` adds
        them exactly, so a running int total is ``sum()``'s result."""
        if isinstance(expr, ast.Constant):
            return type(expr.value) in {int, bool}
        if isinstance(expr, ast.Name):
            return expr.id in int_names
        if isinstance(expr, ast.BinOp):
            return (
                isinstance(expr.op, self._EXACT_INT_BINOPS)
                and self._sum_element_is_exact_int(expr.left, int_names)
                and self._sum_element_is_exact_int(expr.right, int_names)
            )
        if isinstance(expr, ast.UnaryOp):
            return isinstance(expr.op, ast.Not) or (
                isinstance(expr.op, (ast.UAdd, ast.USub, ast.Invert))
                and self._sum_element_is_exact_int(expr.operand, int_names)
            )
        if isinstance(expr, ast.Compare):
            return all(
                isinstance(op, (ast.Is, ast.IsNot, ast.In, ast.NotIn))
                for op in expr.ops
            ) or all(
                self._sum_element_is_exact_int(operand, int_names)
                for operand in (expr.left, *expr.comparators)
            )
        if isinstance(expr, ast.BoolOp):
            return all(
                self._sum_element_is_exact_int(value, int_names)
                for value in expr.values
            )
        if isinstance(expr, ast.IfExp):
            return self._sum_element_is_exact_int(
                expr.body, int_names
            ) and self._sum_element_is_exact_int(expr.orelse, int_names)
        if isinstance(expr, ast.Call):
            return self._specializable_builtin_name(expr) == "len"
        return False

    def _try_emit_inline_sum_genexpr(self, node: ast.Call) -> MoltValue | None:
        """``sum(c)`` over a generator expression or a list comprehension
        whose items are exact ints by their form: a running int total in a
        consumer loop over the real generator or the built list
        (``_emit_reducer_loop``). The comprehension keeps its own semantics:
        a generator keeps its frame, a list is built first, as CPython does."""
        if len(node.args) != 1 or node.keywords:
            return None
        comprehension = node.args[0]
        if isinstance(comprehension, ast.GeneratorExp):
            if not self._reducer_steps_generator(comprehension):
                return None
        elif not isinstance(comprehension, ast.ListComp):
            return None
        first = comprehension.generators[0]
        # A range's items are exact ints, so a target bound to one is.
        range_target = (
            len(comprehension.generators) == 1
            and not first.ifs
            and isinstance(first.target, ast.Name)
            and isinstance(first.iter, ast.Call)
            and self._specializable_builtin_name(first.iter) == "range"
        )
        int_names = (
            frozenset({cast(ast.Name, first.target).id})
            if range_target
            else frozenset()
        )
        if not self._sum_element_is_exact_int(comprehension.elt, int_names):
            return None
        acc_slot = f"__molt_sum_acc_{self.next_var()}"
        seed = MoltValue(self.next_var(), type_hint="int")
        self.emit(MoltOp(kind="CONST", args=[0], result=seed))
        self.emit(
            MoltOp(
                kind="STORE_VAR",
                args=[seed],
                result=MoltValue("none"),
                metadata={"var": acc_slot},
            )
        )
        self._emit_reducer_loop(
            comprehension, lambda item: self._emit_sum_genexpr_add(acc_slot, item)
        )
        result = MoltValue(self.next_var(), type_hint="int")
        self.emit(
            MoltOp(kind="LOAD_VAR", args=[], result=result, metadata={"var": acc_slot})
        )
        return result

    def _emit_sum_genexpr_add(self, acc_slot: str, value: MoltValue) -> None:
        """``total = total + value`` on the inline running int total."""
        acc_val = MoltValue(self.next_var(), type_hint="int")
        self.emit(
            MoltOp(
                kind="LOAD_VAR",
                args=[],
                result=acc_val,
                metadata={"var": acc_slot},
            )
        )
        acc_next = MoltValue(self.next_var(), type_hint="int")
        self.emit(MoltOp(kind="ADD", args=[acc_val, value], result=acc_next))
        self.emit(
            MoltOp(
                kind="STORE_VAR",
                args=[acc_next],
                result=MoltValue("none"),
                metadata={"var": acc_slot},
            )
        )

    def _emit_any_all_call(
        self, func_id: str, node: ast.Call, needs_bind: bool
    ) -> MoltValue:
        inlined = self._try_emit_inline_any_all_genexpr(func_id, node)
        if inlined is not None:
            return inlined

        callee = self._emit_builtin_function(func_id)
        if needs_bind:
            return self._emit_runtime_bound_call(node, callee, result_hint="bool")
        res = MoltValue(self.next_var(), type_hint="bool")
        args = self._emit_call_args(node.args)
        self.emit(MoltOp(kind="CALL_FUNC", args=[callee] + args, result=res))
        return res

    def _try_emit_inline_any_all_genexpr(
        self, func_id: str, node: ast.Call
    ) -> MoltValue | None:
        """``any(g)``/``all(g)`` over a generator expression ``g``: a consumer
        loop over the real generator. The generator keeps its frame; TIR
        generator fusion splices it into this loop with its frame states
        (``spliced_frames.md``), so an exception leaving it carries the
        ``<genexpr>`` entry and the frame's bindings, as CPython's does."""
        if (
            len(node.args) != 1
            or node.keywords
            or not isinstance(node.args[0], ast.GeneratorExp)
            or not self._reducer_steps_generator(node.args[0])
        ):
            return None
        is_any = func_id == "any"
        res_slot = f"__molt_{func_id}_result_{self.next_var()}"
        seed = MoltValue(self.next_var(), type_hint="bool")
        self.emit(MoltOp(kind="CONST_BOOL", args=[not is_any], result=seed))
        self.emit(
            MoltOp(
                kind="STORE_VAR",
                args=[seed],
                result=MoltValue("none"),
                metadata={"var": res_slot},
            )
        )

        def step(item: MoltValue) -> None:
            # any() stops at the first true item, all() at the first false
            # one; the truth test is the builtin's own PyObject_IsTrue.
            neg = self._emit_not(item)
            stop = self._emit_not(neg) if is_any else neg
            self.emit(MoltOp(kind="IF", args=[stop], result=MoltValue("none")))
            terminal = MoltValue(self.next_var(), type_hint="bool")
            self.emit(MoltOp(kind="CONST_BOOL", args=[is_any], result=terminal))
            self.emit(
                MoltOp(
                    kind="STORE_VAR",
                    args=[terminal],
                    result=MoltValue("none"),
                    metadata={"var": res_slot},
                )
            )
            self.emit(MoltOp(kind="LOOP_BREAK", args=[], result=MoltValue("none")))
            self.emit(MoltOp(kind="END_IF", args=[], result=MoltValue("none")))

        self._emit_reducer_loop(node.args[0], step)
        result = MoltValue(self.next_var(), type_hint="bool")
        self.emit(
            MoltOp(kind="LOAD_VAR", args=[], result=result, metadata={"var": res_slot})
        )
        return result

    def _emit_reducer_loop(
        self,
        argument: ast.GeneratorExp | ast.ListComp,
        step: Callable[[MoltValue], None],
    ) -> None:
        """Evaluate a reducer's argument and step its items in a loop.

        ``step(item)`` emits the reducer's body for one item; it may break.
        The loop exit pops the iterator, as the builtin drops it when it
        returns (HF-492): a generator's frame clears there."""
        iterable = self.visit(argument)
        if iterable is None:
            raise FrontendRejection(
                Diagnostic.OPERAND_VALUE, "Unsupported reducer argument"
            )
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
        step(item)
        self.emit(MoltOp(kind="LOOP_CONTINUE", args=[], result=MoltValue("none")))
        self.emit(MoltOp(kind="LOOP_END", args=[], result=MoltValue("none")))
        self._emit_drop_owned_value(iter_obj)

    def _emit_sum_call(
        self, func_id: str, node: ast.Call, needs_bind: bool
    ) -> MoltValue:
        if any(isinstance(arg, ast.Starred) for arg in node.args) or any(
            kw.arg is None for kw in node.keywords
        ):
            callee = self._emit_builtin_function(func_id)
            res = MoltValue(self.next_var(), type_hint="Any")
            if needs_bind:
                callargs = self._emit_call_args_builder(node)
                self.emit(MoltOp(kind="CALL_BIND", args=[callee, callargs], result=res))
            else:
                args = self._emit_call_args(node.args)
                self.emit(MoltOp(kind="CALL_FUNC", args=[callee] + args, result=res))
            return res
        if not node.args:
            return self._emit_type_error_value(
                "sum expected at least 1 argument, got 0"
            )
        if len(node.args) > 2:
            return self._emit_type_error_value(
                f"sum expected at most 2 arguments, got {len(node.args)}"
            )
        if len(node.args) == 1 and not node.keywords:
            inline_sum = self._try_emit_inline_sum_genexpr(node)
            if inline_sum is not None:
                return inline_sum

        start_expr = None
        has_start = False
        if len(node.args) == 2:
            start_expr = node.args[1]
            has_start = True
        for keyword in node.keywords:
            if keyword.arg != "start":
                msg = f"sum() got an unexpected keyword argument '{keyword.arg}'"
                return self._emit_type_error_value(msg)
            if has_start:
                return self._emit_type_error_value(
                    "sum() got multiple values for argument 'start'"
                )
            start_expr = keyword.value
            has_start = True

        iterable = self.visit(node.args[0])
        if iterable is None:
            raise FrontendRejection(
                Diagnostic.OPERAND_VALUE, "Unsupported sum iterable"
            )
        if start_expr is None:
            start_val = MoltValue(self.next_var(), type_hint="int")
            self.emit(MoltOp(kind="CONST", args=[0], result=start_val))
        else:
            start_val = self.visit(start_expr)
            if start_val is None:
                raise FrontendRejection(
                    Diagnostic.OPERAND_VALUE, "Unsupported sum start value"
                )
        callee = self._emit_builtin_function(func_id)
        res = MoltValue(self.next_var(), type_hint="Any")
        self.emit(
            MoltOp(kind="CALL_FUNC", args=[callee, iterable, start_val], result=res)
        )
        return res
