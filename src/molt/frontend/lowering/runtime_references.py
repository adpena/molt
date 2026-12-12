"""RuntimeReferenceMixin: runtime, intrinsic, and builtin reference lowering.

Move-only extraction from frontend/__init__.py. This lowering authority owns
constant/default materialization, runtime function handle construction,
intrinsic lookup/handle calls, builtin type refs, and local intrinsic wrapper
detection shared by import, call, class, expression, and pattern visitors.
"""

from __future__ import annotations

from molt.builtin_callables import BUILTIN_FUNC_SPECS
from molt.frontend.module_publication import MODULE_CONSTANT_SYMBOL
from molt.compiler_analysis.python_imports import is_compiler_intrinsics_module

from molt.opcode_literal_payloads import integer_literal_bytes

import ast
from typing import Sequence

from molt.frontend._mixin_base import GeneratorMixinBase
from molt.frontend._types import (
    _INLINE_INT_MAX,
    _INLINE_INT_MIN,
    BUILTIN_EXCEPTION_NAMES,
    BUILTIN_TYPE_TAGS,
    MoltOp,
    MoltValue,
    _intrinsic_signature,
    TypeHint,
)
from molt.frontend.diagnostics import FrontendDiagnostic as Diagnostic
from molt.frontend.diagnostics import FrontendRejection


INTRINSIC_RESOLVER_PARAMETERS = ("name", "namespace")


def bind_intrinsic_resolver_arguments(
    node: ast.Call, parameters: tuple[str, ...]
) -> tuple[ast.expr, ast.expr | None] | None:
    """Bind the resolver's required selector and optional namespace."""
    if len(node.args) > len(parameters) or any(
        isinstance(arg, ast.Starred) for arg in node.args
    ):
        return None
    bound = dict(zip(parameters, node.args))
    for keyword in node.keywords:
        key = keyword.arg
        if key is None or key not in parameters or key in bound:
            return None
        bound[key] = keyword.value
    name = bound.get(parameters[0])
    if name is None:
        return None
    return name, bound.get(parameters[1]) if len(parameters) == 2 else None


def _callable_intrinsic_signature(runtime_name: str) -> tuple[str, int]:
    # The WASM ABI generator imports frontend types while regenerating this
    # fact; importing it on first use avoids a generated-source bootstrap cycle.
    from molt._wasm_abi_generated import WASM_NON_RUNTIME_CALLABLE_INTRINSICS

    signature = _intrinsic_signature(runtime_name)
    if signature is None:
        raise KeyError(runtime_name)
    canonical_name, _arity = signature
    if canonical_name in WASM_NON_RUNTIME_CALLABLE_INTRINSICS:
        raise FrontendRejection(
            Diagnostic.OPERAND_VALUE,
            f"Intrinsic {canonical_name!r} is a raw non-callable ABI",
        )
    return signature


class RuntimeReferenceMixin(GeneratorMixinBase):
    def _builtin_exception_is_available(self, name: str) -> bool:
        """Target-gated builtin exception namespace authority.

        The schema intentionally describes the supported-version/platform
        superset. Name resolution must expose only the configured CPython
        surface so a cross-compile never inherits the compiler host's builtins.
        """
        if name not in BUILTIN_EXCEPTION_NAMES:
            return False
        if name == "PythonFinalizationError":
            return self.target_python >= (3, 13)
        if name == "WindowsError":
            return self.target_sys_platform == "win32"
        return True

    def _source_tuple(self, node: ast.AST | None) -> MoltValue | None:
        if node is None or (index := self._source_tuple_slots.get(node)) is None:
            return None
        module = MoltValue(self.next_var(), type_hint="int")
        self.emit(
            MoltOp(
                kind="MODULE_SLOT",
                args=[self.module_name, self.next_var()],
                result=module,
            )
        )
        return self._emit_runtime_call(
            MODULE_CONSTANT_SYMBOL,
            [module, self._emit_const_value(index)],
            type_hint="tuple",
        )

    def _emit_const_value(self, value: object) -> MoltValue:
        if value is None:
            res = MoltValue(self.next_var(), type_hint="None")
            self.emit(MoltOp(kind="CONST_NONE", args=[], result=res))
            return res
        if value is Ellipsis:
            res = MoltValue(self.next_var(), type_hint="ellipsis")
            self.emit(MoltOp(kind="CONST_ELLIPSIS", args=[], result=res))
            return res
        if value is NotImplemented:
            res = MoltValue(self.next_var(), type_hint="Any")
            self.emit(MoltOp(kind="CONST_NOT_IMPLEMENTED", args=[], result=res))
            return res
        if isinstance(value, bool):
            res = MoltValue(self.next_var(), type_hint="bool")
            self.emit(MoltOp(kind="CONST_BOOL", args=[value], result=res))
            return res
        if isinstance(value, int):
            if _INLINE_INT_MIN <= value <= _INLINE_INT_MAX:
                res = MoltValue(self.next_var(), type_hint="int")
                self.emit(MoltOp(kind="CONST", args=[value], result=res))
            else:
                res = MoltValue(self.next_var(), type_hint="bigint")
                self.emit(
                    MoltOp(
                        kind="CONST_BIGINT",
                        args=[integer_literal_bytes(value)],
                        result=res,
                    )
                )
            return res
        if isinstance(value, float):
            res = MoltValue(self.next_var(), type_hint="float")
            self.emit(MoltOp(kind="CONST_FLOAT", args=[value], result=res))
            return res
        if isinstance(value, complex):
            real = MoltValue(self.next_var(), type_hint="float")
            self.emit(MoltOp(kind="CONST_FLOAT", args=[value.real], result=real))
            imag = MoltValue(self.next_var(), type_hint="float")
            self.emit(MoltOp(kind="CONST_FLOAT", args=[value.imag], result=imag))
            has_imag = MoltValue(self.next_var(), type_hint="bool")
            self.emit(MoltOp(kind="CONST_BOOL", args=[True], result=has_imag))
            res = MoltValue(self.next_var(), type_hint="complex")
            self.emit(
                MoltOp(kind="COMPLEX_FROM_OBJ", args=[real, imag, has_imag], result=res)
            )
            return res
        if isinstance(value, str):
            res = MoltValue(self.next_var(), type_hint="str")
            self.emit(MoltOp(kind="CONST_STR", args=[value], result=res))
            return res
        if isinstance(value, bytes):
            res = MoltValue(self.next_var(), type_hint="bytes")
            self.emit(MoltOp(kind="CONST_BYTES", args=[value], result=res))
            return res
        raise FrontendRejection(
            Diagnostic.OPERAND_VALUE,
            f"Unsupported default literal: {value!r}",
        )

    def _emit_intrinsic_function(self, runtime_name: str) -> MoltValue:
        canonical_name, arity = _callable_intrinsic_signature(runtime_name)
        # The manifest-backed runtime constructor owns callable defaults.
        # Public attribute mutation is neither initialization nor permitted on
        # builtin_function_or_method objects.
        return self._emit_runtime_function(
            canonical_name, arity, declaration_name=runtime_name
        )

    def _emit_intrinsic_call(
        self,
        runtime_name: str,
        args: Sequence[MoltValue],
        *,
        type_hint: TypeHint = "Any",
        result: MoltValue | None = None,
    ) -> MoltValue:
        """Call a compiler-owned intrinsic with its complete positional ABI."""
        canonical_name, arity = _callable_intrinsic_signature(runtime_name)
        if len(args) != arity:
            raise FrontendRejection(
                Diagnostic.OPERAND_VALUE,
                f"Intrinsic {canonical_name!r} requires {arity} ABI arguments, "
                f"got {len(args)}",
            )
        return self._emit_runtime_call(
            canonical_name, args, type_hint=type_hint, result=result
        )

    def _emit_runtime_function(
        self, runtime_name: str, arity: int, *, declaration_name: str | None = None
    ) -> MoltValue:
        lookup_name = runtime_name if declaration_name is None else declaration_name
        name_val = MoltValue(self.next_var(), type_hint="str")
        self.emit(MoltOp(kind="CONST_STR", args=[lookup_name], result=name_val))
        func_val = MoltValue(self.next_var(), type_hint="function")
        self.emit(
            MoltOp(
                kind="BUILTIN_FUNC",
                args=[runtime_name, arity, name_val],
                result=func_val,
                metadata={"builtin_name": lookup_name},
            )
        )
        return func_val

    def _emit_runtime_call(
        self,
        runtime_name: str,
        args: Sequence[MoltValue],
        *,
        type_hint: TypeHint = "Any",
        result: MoltValue | None = None,
    ) -> MoltValue:
        res = (
            result
            if result is not None
            else MoltValue(self.next_var(), type_hint=type_hint)
        )
        self.emit(MoltOp(kind="CALL", args=[runtime_name, *args], result=res))
        return res

    def _is_safe_intrinsic_namespace_expr(self, expr: ast.expr) -> bool:
        if isinstance(expr, ast.Constant) and expr.value is None:
            return True
        if isinstance(expr, ast.Name) and self.python_binding_index is not None:
            fact = self.python_binding_index.expression_fact(expr)
            return (
                fact is not None
                and fact.name_lookup in {"global", "lexical"}
                and fact.binding_is_bound
                and not fact.binding_invalidated
            )
        return (
            isinstance(expr, ast.Call)
            and not expr.args
            and not expr.keywords
            and self._proven_builtin_name(expr.func) == "globals"
        )

    def _maybe_record_local_intrinsic_wrapper(self, node: ast.FunctionDef) -> None:
        if (
            node.decorator_list
            or node.args.posonlyargs
            or len(node.args.args) not in {1, 2}
            or node.args.vararg is not None
            or node.args.kwonlyargs
            or node.args.kw_defaults
            or node.args.kwarg is not None
        ):
            return
        if len(node.args.args) == 1:
            if node.args.defaults:
                return
        else:
            if len(node.args.defaults) != 1:
                return
            default = node.args.defaults[0]
            if not (isinstance(default, ast.Constant) and default.value is None):
                return
        import_alias = None
        body = list(node.body)
        if body and isinstance(body[0], ast.ImportFrom):
            import_stmt = body[0]
            del body[0]
            if not is_compiler_intrinsics_module(import_stmt.module):
                return
            if len(import_stmt.names) != 1:
                return
            alias = import_stmt.names[0]
            if alias.name != "require_intrinsic":
                return
            import_alias = alias.asname or alias.name

        if len(body) == 1 and isinstance(body[0], ast.Return):
            ret = body[0].value
        elif (
            len(body) == 3
            and isinstance(body[0], ast.Assign)
            and len(body[0].targets) == 1
            and isinstance(body[0].targets[0], ast.Name)
            and isinstance(body[1], ast.If)
            and not body[1].orelse
            and len(body[1].body) == 1
            and isinstance(body[1].body[0], ast.Raise)
            and isinstance(body[2], ast.Return)
            and isinstance(body[2].value, ast.Name)
            and body[2].value.id == body[0].targets[0].id
        ):
            # Strict stdlib modules commonly retain a callable guard around
            # ``require_intrinsic``.  It is still a transparent intrinsic
            # wrapper when the assigned value is checked only by
            # ``if not callable(value): raise`` and then returned unchanged.
            value_name = body[0].targets[0].id
            test = body[1].test
            if not (
                isinstance(test, ast.UnaryOp)
                and isinstance(test.op, ast.Not)
                and isinstance(test.operand, ast.Call)
                and isinstance(test.operand.func, ast.Name)
                and test.operand.func.id == "callable"
                and len(test.operand.args) == 1
                and isinstance(test.operand.args[0], ast.Name)
                and test.operand.args[0].id == value_name
                and not test.operand.keywords
            ):
                return
            ret = body[0].value
        else:
            return
        if (
            ret is None
            or not isinstance(ret, ast.Call)
            or not isinstance(ret.func, ast.Name)
        ):
            return
        if import_alias is not None:
            if ret.func.id != import_alias:
                return
        else:
            if ret.func.id not in {"require_intrinsic", "_require_intrinsic"}:
                return
            imported_from = self.imported_names.get(ret.func.id)
            if not is_compiler_intrinsics_module(imported_from):
                return
        parameters = tuple(argument.arg for argument in node.args.args)
        operands = bind_intrinsic_resolver_arguments(ret, INTRINSIC_RESOLVER_PARAMETERS)
        if operands is None:
            return
        name, namespace = operands
        if not isinstance(name, ast.Name) or name.id != parameters[0]:
            return
        if namespace is not None and not (
            self._is_safe_intrinsic_namespace_expr(namespace)
            or (
                len(parameters) == 2
                and isinstance(namespace, ast.Name)
                and namespace.id == parameters[1]
            )
        ):
            return
        self.local_intrinsic_wrappers[node.name] = parameters

    def _name_resolves_to_builtin(self, name: str) -> bool:
        """True if `name` names a builtin type/function/exception.

        Used to keep `del`/`except`-target read routing CPython-faithful for
        names that shadow a builtin: once the module binding is removed, a bare
        read must fall back to the builtin (which the regular `visit_Name`
        resolution materialises statically), not raise NameError.
        """
        return (
            name in BUILTIN_TYPE_TAGS
            or name in BUILTIN_FUNC_SPECS
            or self._builtin_exception_is_available(name)
        )

    def _emit_builtin_type_value(self, type_name: str) -> MoltValue:
        tag_val = MoltValue(self.next_var(), type_hint="int")
        self.emit(
            MoltOp(kind="CONST", args=[BUILTIN_TYPE_TAGS[type_name]], result=tag_val)
        )
        res = MoltValue(self.next_var(), type_hint="type")
        self.emit(MoltOp(kind="BUILTIN_TYPE", args=[tag_val], result=res))
        return res
