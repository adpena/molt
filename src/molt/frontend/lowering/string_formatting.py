"""StringFormattingMixin: string conversion, f-string, and template lowering.

This lowering authority owns constant string extraction, object-to-string
conversion helpers, f-string format-spec rendering, and CPython 3.14 TemplateStr
interpolation lowering shared by expression and call visitors. str.format uses
ordinary call lowering and the canonical runtime field parser.
"""

from __future__ import annotations

import ast

from molt.frontend._types import (
    MoltOp,
    MoltValue,
)
from molt.frontend.diagnostics import FrontendDiagnostic as Diagnostic
from molt.frontend.diagnostics import FrontendRejection
from molt.frontend._mixin_base import GeneratorMixinBase


class StringFormattingMixin(GeneratorMixinBase):
    @staticmethod
    def _try_extract_const_str(node: ast.expr) -> str | None:
        """Recursively extract a constant string from an AST node.

        Handles plain string constants and chained Add operations
        over string constants (e.g. ``"a" + "b" + "c"``).
        """
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            return node.value
        if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
            left = StringFormattingMixin._try_extract_const_str(node.left)
            if left is None:
                return None
            right = StringFormattingMixin._try_extract_const_str(node.right)
            if right is None:
                return None
            return left + right
        return None

    def _emit_str_from_obj(self, value: MoltValue) -> MoltValue:
        # PyObject_Str preserves a str subclass returned by a Python hook.
        # The constructor caller may project a separately proved exact result.
        res = MoltValue(self.next_var(), type_hint="Any")
        self.emit(MoltOp(kind="STR_FROM_OBJ", args=[value], result=res))
        return res

    def _emit_repr_from_obj(self, value: MoltValue) -> MoltValue:
        res = MoltValue(self.next_var(), type_hint="Any")
        self.emit(MoltOp(kind="REPR_FROM_OBJ", args=[value], result=res))
        return res

    def _emit_ascii_from_obj(self, value: MoltValue) -> MoltValue:
        res = MoltValue(self.next_var(), type_hint="Any")
        self.emit(MoltOp(kind="ASCII_FROM_OBJ", args=[value], result=res))
        return res

    def _emit_string_join(self, parts: list[MoltValue]) -> MoltValue:
        if not parts:
            res = MoltValue(self.next_var(), type_hint="str")
            self.emit(MoltOp(kind="CONST_STR", args=[""], result=res))
            return res
        if len(parts) == 1:
            return parts[0]
        sep = MoltValue(self.next_var(), type_hint="str")
        self.emit(MoltOp(kind="CONST_STR", args=[""], result=sep))
        items = MoltValue(self.next_var(), type_hint="tuple")
        self.emit(MoltOp(kind="TUPLE_NEW", args=parts, result=items))
        res = MoltValue(self.next_var(), type_hint="str")
        self.emit(MoltOp(kind="STRING_JOIN", args=[sep, items], result=res))
        return res

    def _emit_string_format_value(self, value: MoltValue, spec: MoltValue) -> MoltValue:
        # __format__, including object.__format__'s str(value), admits subclasses.
        res = MoltValue(self.next_var(), type_hint="Any")
        self.emit(MoltOp(kind="STRING_FORMAT", args=[value, spec], result=res))
        return res

    def _emit_string_format(self, value: MoltValue, spec: str) -> MoltValue:
        spec_val = MoltValue(self.next_var(), type_hint="str")
        self.emit(MoltOp(kind="CONST_STR", args=[spec], result=spec_val))
        return self._emit_string_format_value(value, spec_val)

    def _emit_format_spec_value(self, node: ast.expr) -> MoltValue:
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            spec_val = MoltValue(self.next_var(), type_hint="str")
            self.emit(MoltOp(kind="CONST_STR", args=[node.value], result=spec_val))
            return spec_val
        if isinstance(node, ast.JoinedStr):
            parts: list[MoltValue] = []
            for item in node.values:
                if isinstance(item, ast.Constant) and isinstance(item.value, str):
                    lit = MoltValue(self.next_var(), type_hint="str")
                    self.emit(MoltOp(kind="CONST_STR", args=[item.value], result=lit))
                    parts.append(lit)
                    continue
                if isinstance(item, ast.FormattedValue):
                    value = self.visit(item.value)
                    if value is None:
                        raise FrontendRejection(
                            Diagnostic.SYNTAX_FORM,
                            "Unsupported f-string format spec value",
                        )
                    if item.conversion != -1:
                        if item.conversion == ord("r"):
                            value = self._emit_repr_from_obj(value)
                        elif item.conversion == ord("s"):
                            value = self._emit_str_from_obj(value)
                        elif item.conversion == ord("a"):
                            value = self._emit_ascii_from_obj(value)
                        else:
                            raise FrontendRejection(
                                Diagnostic.OPERAND_VALUE,
                                "Formatted value conversion not supported",
                            )
                    if item.format_spec is None:
                        parts.append(self._emit_string_format(value, ""))
                    else:
                        spec_val = self._emit_format_spec_value(item.format_spec)
                        parts.append(self._emit_string_format_value(value, spec_val))
                    continue
                raise FrontendRejection(
                    Diagnostic.SYNTAX_FORM,
                    "Unsupported f-string format spec segment",
                )
            return self._emit_string_join(parts)
        spec_val = self.visit(node)
        if spec_val is None:
            raise FrontendRejection(
                Diagnostic.SYNTAX_FORM, "Unsupported f-string format spec"
            )
        return self._emit_str_from_obj(spec_val)
