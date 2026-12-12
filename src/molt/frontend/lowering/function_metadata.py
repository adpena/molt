"""FunctionMetadataMixin: callable defaults, metadata, and known-function facts.

Move-only extraction from frontend/__init__.py. This lowering authority owns
callable parameter/default shape, function metadata emission, builtin function
metadata construction, and known-module function kind/type-hint lookups shared by
call, function, class, and module visitors.
"""

from __future__ import annotations

from molt.compiler_analysis.python_call_arguments import call_form
from molt.frontend.lowering.op_kinds_generated import (
    FrontendKinds,
    FrontendOpKind,
)


from molt import compiled_symbols
from molt.builtin_callables import BUILTIN_FUNC_SPECS
from molt.compiler_analysis.python_imports import normalize_stdlib_module_name

from molt._compiled_declaration_generated import (
    encode as encode_compiled_declaration,
    execution_kind_word,
)

import ast
import json
from dataclasses import dataclass
from typing import Any, Callable, Protocol, Sequence, TypeVar

from molt.frontend._mixin_base import GeneratorMixinBase
from molt.frontend.lowering.gpu_kernel_descriptor import project_kernel_ops
from molt.frontend._types import (
    GEN_CONTROL_SIZE,
    CodeSlotDeclaration,
    FunctionDefaults,
    FunctionDefinitionValues,
    MoltOp,
    MoltValue,
    _builtin_func_abi_arity,
)
from molt.frontend.sema import StatefulFunctionFramePlan, stateful_function_frame_plan
from molt.python_private_names import python_definition_name
from molt.frontend.diagnostics import (
    FrontendDiagnostic as Diagnostic,
    FrontendRejection,
)
from molt.frontend.module_publication import CallableDeclaration
from molt.compiler_analysis.python_signature import PythonSignature
from molt.compiler_analysis.python_function_kind import (
    FunctionKind,
    normalize_function_kind,
)

from molt.frontend.sema.result import SourceFunctionDeclaration

_MARK_SOURCE_CALL_KINDS_1: frozenset[FrontendOpKind] = frozenset(
    {"CALL_INDIRECT", "CALL_BIND"}
)
_MARK_SOURCE_CALL_KINDS_2: frozenset[FrontendOpKind] = frozenset(
    {
        "CALL_METHOD",
        "CALL_FUNC",
        "CALL_GUARDED",
        "CALL_KEYWORDS",
        "CALL_LOADED_METHOD",
        "CALL_INDIRECT",
        "CALL_BIND",
    }
)


def emit_stateful_function_object(
    frontend: GeneratorMixinBase,
    node: ast.FunctionDef | ast.AsyncFunctionDef,
    frame: StatefulFunctionFramePlan,
    *,
    qualname: str,
    defaults: FunctionDefaults,
    closure: MoltValue | None,
    free_vars: list[str],
    cell_vars: tuple[str, ...],
    size: int,
    complete: bool,
) -> tuple[MoltValue, MoltOp]:
    """Publish one compatibility function object for a suspended code slot."""
    posonly, pos_or_kw, kwonly, vararg, varkw = frontend._split_function_args(node.args)
    posonly_names = [argument.arg for argument in posonly]
    pos_or_kw_names = [argument.arg for argument in pos_or_kw]
    kwonly_names = [argument.arg for argument in kwonly]
    function = MoltValue(frontend.next_var(), type_hint=frame.function_type_hint(size))
    constructor = MoltOp(
        kind="FUNC_NEW_CLOSURE"
        if frame.has_closure and closure is not None
        else "FUNC_NEW",
        args=[frame.poll_symbol, frame.param_count, closure]
        if frame.has_closure and closure is not None
        else [frame.poll_symbol, frame.param_count],
        result=function,
        metadata=frame.callable_task_metadata(size, node.args) if complete else None,
    )
    frontend.emit(constructor)
    names = frontend._collect_callable_name_layout(
        posonly_params=posonly_names,
        pos_or_kw_params=pos_or_kw_names,
        kwonly_params=kwonly_names,
        vararg=vararg,
        varkw=varkw,
        body=node.body,
        free_vars=free_vars,
        cell_vars=cell_vars,
    )
    frontend._emit_function_metadata(
        function,
        code_symbol=frame.poll_symbol,
        name=python_definition_name(node),
        qualname=qualname,
        trace_lineno=node.lineno,
        posonly_params=posonly_names,
        pos_or_kw_params=pos_or_kw_names,
        kwonly_params=kwonly_names,
        vararg=vararg,
        varkw=varkw,
        defaults=defaults,
        docstring=ast.get_docstring(node, clean=False),
        execution_kind=frame.kind,
        varnames=list(names.varnames),
        code_names=list(names.names),
        freevars=free_vars,
        cellvars=cell_vars,
    )
    return function, constructor


_MetadataValue = TypeVar("_MetadataValue")


@dataclass(frozen=True)
class MaterializedFunctionMetadata:
    """Runtime-visible callable facts after Python defaults are evaluated."""

    name: str
    qualname: str
    module: str
    posonly_params: tuple[str, ...]
    pos_or_kw_params: tuple[str, ...]
    kwonly_params: tuple[str, ...]
    vararg: str | None
    varkw: str | None
    docstring: str | None
    execution_kind: FunctionKind
    bind_kind: int | None
    code_symbol: str | None
    trace_filename: str
    trace_lineno: int
    varnames: tuple[str, ...]
    code_names: tuple[str, ...]
    freevars: tuple[str, ...]
    cellvars: tuple[str, ...]


class FunctionMetadataEmitter(Protocol[_MetadataValue]):
    """Target-independent primitives for canonical function metadata emission."""

    def const_str(self, value: str) -> _MetadataValue: ...

    def const_int(self, value: int) -> _MetadataValue: ...

    def const_none(self) -> _MetadataValue: ...

    def tuple_new(self, values: list[_MetadataValue]) -> _MetadataValue: ...

    def code_new(
        self,
        values: list[_MetadataValue],
    ) -> _MetadataValue: ...

    def code_slot_set(
        self,
        code_symbol: str,
        code: _MetadataValue,
    ) -> None: ...

    def init_metadata(
        self,
        function: _MetadataValue,
        metadata: _MetadataValue,
        code: _MetadataValue,
        bind_kind: _MetadataValue,
    ) -> None: ...


def ordered_function_metadata_values(
    *,
    name: _MetadataValue,
    qualname: _MetadataValue,
    module: _MetadataValue,
    arg_names: _MetadataValue,
    posonly_count: _MetadataValue,
    kwonly_names: _MetadataValue,
    vararg: _MetadataValue,
    varkw: _MetadataValue,
    defaults: _MetadataValue,
    kwdefaults: _MetadataValue,
    doc: _MetadataValue,
    execution_kind: _MetadataValue,
    freevars: _MetadataValue,
    cellvars: _MetadataValue,
) -> tuple[_MetadataValue, ...]:
    """Return runtime function metadata in its single canonical field order."""

    return (
        name,
        qualname,
        module,
        arg_names,
        posonly_count,
        kwonly_names,
        vararg,
        varkw,
        defaults,
        kwdefaults,
        doc,
        execution_kind,
        freevars,
        cellvars,
    )


def emit_materialized_function_metadata(
    emitter: FunctionMetadataEmitter[_MetadataValue],
    *,
    function: _MetadataValue,
    materialize_defaults: Callable[
        [_MetadataValue],
        tuple[_MetadataValue, _MetadataValue, _MetadataValue],
    ],
    metadata: MaterializedFunctionMetadata,
) -> None:
    """Emit the single runtime function-metadata and code-slot wire shape."""

    name_value = emitter.const_str(metadata.name)
    qualname_value = emitter.const_str(metadata.qualname)
    module_value = emitter.const_str(metadata.module)
    arg_names = emitter.tuple_new(
        [
            emitter.const_str(param)
            for param in metadata.posonly_params + metadata.pos_or_kw_params
        ]
    )
    posonly_count = emitter.const_int(len(metadata.posonly_params))
    kwonly_names = emitter.tuple_new(
        [emitter.const_str(param) for param in metadata.kwonly_params]
    )
    vararg = (
        emitter.const_none()
        if metadata.vararg is None
        else emitter.const_str(metadata.vararg)
    )
    varkw = (
        emitter.const_none()
        if metadata.varkw is None
        else emitter.const_str(metadata.varkw)
    )
    function, defaults, kwdefaults = materialize_defaults(function)
    bind_kind = (
        emitter.const_none()
        if metadata.bind_kind is None
        else emitter.const_int(metadata.bind_kind)
    )
    doc = (
        emitter.const_none()
        if metadata.docstring is None
        else emitter.const_str(metadata.docstring)
    )
    freevars = emitter.tuple_new(
        [emitter.const_str(name) for name in metadata.freevars]
    )
    cellvars = emitter.tuple_new(
        [emitter.const_str(name) for name in metadata.cellvars]
    )

    code = emitter.const_none()
    if metadata.code_symbol is not None:
        filename = emitter.const_str(metadata.trace_filename)
        trace_lineno = emitter.const_int(metadata.trace_lineno)
        linetable = emitter.const_none()
        varnames = emitter.tuple_new(
            [emitter.const_str(name) for name in metadata.varnames]
        )
        code_names = emitter.tuple_new(
            [emitter.const_str(name) for name in metadata.code_names]
        )
        code = emitter.code_new(
            [
                filename,
                name_value,
                trace_lineno,
                linetable,
                varnames,
                code_names,
                emitter.const_int(
                    len(metadata.posonly_params) + len(metadata.pos_or_kw_params)
                ),
                emitter.const_int(len(metadata.posonly_params)),
                emitter.const_int(len(metadata.kwonly_params)),
            ]
        )

    execution_kind = execution_kind_word(metadata.execution_kind)
    metadata_tuple = emitter.tuple_new(
        list(
            ordered_function_metadata_values(
                name=name_value,
                qualname=qualname_value,
                module=module_value,
                arg_names=arg_names,
                posonly_count=posonly_count,
                kwonly_names=kwonly_names,
                vararg=vararg,
                varkw=varkw,
                defaults=defaults,
                kwdefaults=kwdefaults,
                doc=doc,
                execution_kind=emitter.const_int(execution_kind),
                freevars=freevars,
                cellvars=cellvars,
            )
        )
    )
    emitter.init_metadata(function, metadata_tuple, code, bind_kind)
    if metadata.code_symbol is not None:
        # Slot publication freezes the runtime frame plan. Signature, lexical
        # slots and execution flags must be complete before it is derived.
        emitter.code_slot_set(metadata.code_symbol, code)


class FunctionMetadataMixin(GeneratorMixinBase):
    @staticmethod
    def _default_spec_for_expr(expr: ast.expr) -> dict[str, Any]:
        if isinstance(expr, ast.Constant):
            return {"const": True, "value": expr.value}
        return {"const": False}

    @classmethod
    def _default_specs_from_args(cls, args: ast.arguments) -> list[dict[str, Any]]:
        default_specs = [cls._default_spec_for_expr(expr) for expr in args.defaults]
        if not args.kwonlyargs or not args.kw_defaults:
            return default_specs
        kwonly_names = [arg.arg for arg in args.kwonlyargs]
        kwonly_pairs = list(zip(kwonly_names, args.kw_defaults))
        suffix: list[tuple[str, ast.expr]] = []
        for name, expr in reversed(kwonly_pairs):
            if expr is None:
                break
            suffix.append((name, expr))
        for name, expr in reversed(suffix):
            spec = cls._default_spec_for_expr(expr)
            spec["kwonly"] = True
            spec["name"] = name
            default_specs.append(spec)
        return default_specs

    def _record_func_default_specs(self, func_symbol: str, args: ast.arguments) -> None:
        # The def's one parameter-shape fact (HF-670): its FunctionIR row
        # publishes it for TIR binding, and the default specs below project it.
        signature = PythonSignature.from_arguments(args)
        self.python_signatures[func_symbol] = signature
        if signature.var_positional or signature.var_keyword:
            # Mark as having vararg/kwarg so the direct-call path knows to
            # fall back to CALL_BIND for proper varargs packing.
            self.func_default_specs[func_symbol] = {"has_vararg": True}
            return
        default_specs = self._default_specs_from_args(args)
        self.func_default_specs[func_symbol] = {
            "params": signature.parameter_count(),
            "defaults": default_specs,
            "posonly": signature.positional_only,
            "kwonly": len(signature.keyword_only),
            "kind": "sync",
            "has_decorators": False,
        }

    def _prepare_function_definition(
        self, node: ast.FunctionDef | ast.AsyncFunctionDef
    ) -> FunctionDefinitionValues:
        decorators: list[MoltValue] = []
        for expression in node.decorator_list:
            value = self.visit(expression)
            if value is None:
                raise FrontendRejection(Diagnostic.SYNTAX_FORM, "Unsupported decorator")
            decorators.append(value)
        defaults = self._emit_function_default_values(
            node.args.defaults,
            node.args.kw_defaults,
            [argument.arg for argument in node.args.kwonlyargs],
            owner=node,
        )
        values, bindings = self._emit_type_params_values(node)
        return FunctionDefinitionValues(
            tuple(decorators), defaults, tuple(values), bindings
        )

    def _apply_function_decorators(
        self, function: MoltValue, definition: FunctionDefinitionValues
    ) -> MoltValue:
        for decorator in reversed(definition.decorators):
            function = self._emit_call_bound_or_func(decorator, [function])
        return function

    def _emit_function_default_values(
        self,
        default_exprs: list[ast.expr],
        kw_default_exprs: list[ast.expr | None],
        kwonly_params: list[str],
        *,
        owner: ast.FunctionDef | ast.AsyncFunctionDef | ast.Lambda | None = None,
    ) -> FunctionDefaults:
        if (shared := self._source_tuple(owner)) is not None:
            defaults_val = shared
        elif default_exprs:
            default_vals: list[MoltValue] = []
            for expr in default_exprs:
                val = self.visit(expr)
                if val is None:
                    val = MoltValue(self.next_var(), type_hint="None")
                    self.emit(MoltOp(kind="CONST_NONE", args=[], result=val))
                default_vals.append(val)
            defaults_tuple = MoltValue(self.next_var(), type_hint="tuple")
            self.emit(
                MoltOp(kind="TUPLE_NEW", args=default_vals, result=defaults_tuple)
            )
            defaults_val = defaults_tuple
        else:
            defaults_none = MoltValue(self.next_var(), type_hint="None")
            self.emit(MoltOp(kind="CONST_NONE", args=[], result=defaults_none))
            defaults_val = defaults_none

        default_names: list[str] = []
        if kw_default_exprs and kwonly_params:
            kw_pairs: list[MoltValue] = []
            for name, expr in zip(kwonly_params, kw_default_exprs):
                if expr is None:
                    continue
                default_names.append(name)
                key_val = MoltValue(self.next_var(), type_hint="str")
                self.emit(MoltOp(kind="CONST_STR", args=[name], result=key_val))
                val = self.visit(expr)
                if val is None:
                    val = MoltValue(self.next_var(), type_hint="None")
                    self.emit(MoltOp(kind="CONST_NONE", args=[], result=val))
                kw_pairs.extend([key_val, val])
            if kw_pairs:
                kw_defaults = MoltValue(self.next_var(), type_hint="dict")
                self.emit(MoltOp(kind="DICT_NEW", args=kw_pairs, result=kw_defaults))
                kwdefaults_val = kw_defaults
            else:
                kw_defaults_none = MoltValue(self.next_var(), type_hint="None")
                self.emit(MoltOp(kind="CONST_NONE", args=[], result=kw_defaults_none))
                kwdefaults_val = kw_defaults_none
        else:
            kw_defaults_none = MoltValue(self.next_var(), type_hint="None")
            self.emit(MoltOp(kind="CONST_NONE", args=[], result=kw_defaults_none))
            kwdefaults_val = kw_defaults_none
        return FunctionDefaults(
            defaults_val, kwdefaults_val, len(default_exprs), tuple(default_names)
        )

    def _emit_function_metadata(
        self,
        func_val: MoltValue,
        *,
        code_symbol: str,
        name: str,
        qualname: str,
        trace_filename: str | None = None,
        trace_lineno: int | None = None,
        posonly_params: list[str],
        pos_or_kw_params: list[str],
        kwonly_params: list[str],
        vararg: str | None,
        varkw: str | None,
        defaults: FunctionDefaults,
        docstring: str | None,
        module_override: str | None = None,
        execution_kind: FunctionKind = FunctionKind.SYNC,
        varnames: list[str] | None = None,
        code_names: list[str] | None = None,
        freevars: Sequence[str] = (),
        cellvars: Sequence[str] = (),
    ) -> CodeSlotDeclaration:
        """Attach the compiled declaration and return its frame-home layout."""
        parameters = self._varnames_from_params(
            posonly_params=posonly_params,
            pos_or_kw_params=pos_or_kw_params,
            kwonly_params=kwonly_params,
            vararg=vararg,
            varkw=varkw,
        )
        varnames_list = parameters if varnames is None else varnames
        if varnames_list[: len(parameters)] != parameters:
            raise ValueError(
                f"invalid compiled function declaration for {code_symbol!r}"
            )
        first_line = int(trace_lineno or 0)
        module = self._emit_const_value(module_override or self.module_name)
        declaration = self._emit_const_value(
            encode_compiled_declaration(
                first_line=first_line,
                posonly=len(posonly_params),
                positional=len(posonly_params) + len(pos_or_kw_params),
                keyword_only=len(kwonly_params),
                execution=execution_kind,
                vararg=vararg is not None,
                varkw=varkw is not None,
                future_annotations=self.future_annotations,
                module_scope=False,
                method=False,
                has_docstring=self.target_python >= (3, 14) and docstring is not None,
                name=name,
                qualname=qualname,
                filename=trace_filename or self.source_path or "<unknown>",
                doc=docstring,
                varnames=tuple(varnames_list),
                code_names=tuple(code_names or ()),
                freevars=tuple(freevars),
                cellvars=tuple(cellvars),
            )
        )
        linetable = self._emit_const_value(None)
        code = MoltValue(self.next_var(), type_hint="code")
        self.emit(
            MoltOp(
                kind="FUNCTION_INIT_COMPILED",
                args=[
                    func_val,
                    module,
                    defaults.positional,
                    defaults.keyword,
                    declaration,
                    linetable,
                ],
                result=code,
                metadata={"code_symbol": code_symbol, "code_first_line": first_line},
            )
        )
        self._register_code_symbol(code_symbol)
        self.emit(
            MoltOp(
                kind="CODE_SLOT_SET",
                args=[code, self._emit_globals_dict()],
                result=MoltValue("none"),
                metadata={"code_symbol": code_symbol},
            )
        )
        self.callable_declarations[code_symbol] = CallableDeclaration(
            execution_kind=execution_kind.value,
            positional_only=list(posonly_params),
            positional_or_keyword=list(pos_or_kw_params),
            keyword_only=list(kwonly_params),
            vararg=vararg,
            varkw=varkw,
            positional_default_count=defaults.positional_count,
            keyword_defaults=list(defaults.keyword_names),
            freevars=list(freevars),
            cellvars=list(cellvars),
        )
        return CodeSlotDeclaration(
            parameters=tuple(parameters),
            varnames=tuple(varnames_list),
            cellvars=tuple(cellvars),
            freevars=tuple(freevars),
        )

    def _build_gpu_kernel_descriptor_json(
        self, *, func_symbol: str, func_name: str
    ) -> str:
        func_info = self.funcs_map[func_symbol]
        params = list(func_info["params"])
        body = func_info.get("source_callable_body")
        if body is not None and body.nested is not None:
            projection = {"unsupported": "kernel declares nested code"}
        else:
            # Project the same CPU body the descriptor is attached to, before
            # the frame publisher adds source-position markers.
            ops = (
                body.materialize_ops(func_symbol)
                if body is not None
                else self.map_ops_to_json(func_info["ops"], function_name=func_symbol)
            )
            projection = project_kernel_ops(params, ops)
        payload = {
            "schema_version": 4,
            "kind": "molt_gpu_kernel",
            "symbol": func_symbol,
            "name": func_name,
            "params": params,
            **projection,
        }
        return json.dumps(payload, sort_keys=True, separators=(",", ":"))

    @staticmethod
    def _split_function_args(
        args: ast.arguments,
    ) -> tuple[list[ast.arg], list[ast.arg], list[ast.arg], str | None, str | None]:
        posonly = args.posonlyargs
        pos_or_kw = args.args
        kwonly = args.kwonlyargs
        vararg = args.vararg.arg if args.vararg else None
        varkw = args.kwarg.arg if args.kwarg else None
        return posonly, pos_or_kw, kwonly, vararg, varkw

    def _module_function_declaration(
        self, module_name: str | None, func_id: str
    ) -> SourceFunctionDeclaration | None:
        name = module_name or self.module_name
        name = normalize_stdlib_module_name(name) or name
        if name == self.module_name:
            return self.source_module_functions.get(func_id)
        return self.module_functions.get(name, {}).get(func_id)

    def _known_function_symbol_target(self, func_symbol: str) -> tuple[str, str] | None:
        """The (module, function) a linkable module-function symbol names.

        `_module_function_symbol` records each symbol it spells; a symbol is
        never parsed back into its module.
        """
        return self.module_function_symbol_targets.get(func_symbol)

    def _known_function_kind(
        self, module_name: str, func_id: str
    ) -> FunctionKind | None:
        declaration = self._module_function_declaration(module_name, func_id)
        return (
            normalize_function_kind(declaration.kind)
            if declaration is not None
            else None
        )

    def _entry_adopts_symbol(self, symbol: str) -> bool:
        """Whether a statically named call target's direct entry adopts.

        A function of this module answers by the predicate that gave it homes
        (`_function_binds_homes`). A linkable function of another module
        adopts when its declared kind is synchronous, by the same rule in its
        own module. Any other target, including one whose kind is undeclared,
        borrows. Backends check each direct call's custody against the
        callee's own declaration and fail closed on a disagreement.
        """
        if symbol in self.funcs_map:
            return self._function_binds_homes(symbol)
        target = self._known_function_symbol_target(symbol)
        return (
            target is not None
            and self._known_function_kind(*target) is FunctionKind.SYNC
        )

    def _is_runtime_executable(self, callee: object) -> bool:
        """Whether ``callee`` is an explicit runtime executable: a builtin
        reference that no public builtin name owns. Its source call borrows
        its operands (``_mark_source_call``), so it never takes a keyword
        form that adopts them (HF-670)."""
        callee_producer = (
            self._op_by_result.get(callee.name)
            if isinstance(callee, MoltValue)
            else None
        )
        return (
            callee_producer is not None
            and callee_producer.kind == FrontendKinds.BUILTIN_FUNC
            and (callee_producer.metadata or {}).get("builtin_name")
            not in BUILTIN_FUNC_SPECS
        )

    def _mark_source_call(self, value: object, node: ast.Call) -> None:
        """Record the instruction that evaluates a source call expression.

        CPython's CALL moves its value-stack operands into the call however
        the callee is found, and ends them once a borrowing callee returns;
        CALL_FUNCTION_EX keeps its callable through the invocation. The dynamic
        call that produced the expression's value is that instruction, and its
        ``argument_custody`` records every operand it adopts. A call the
        compiler synthesizes stays unmarked and borrows, and so does a call of
        an explicit runtime executable. A public builtin-name lookup may return
        a replacement Python callable and keeps ordinary source-call custody.
        """
        if not isinstance(value, MoltValue):
            return
        producer = self._op_by_result.get(value.name)
        if producer is None or producer.kind not in _MARK_SOURCE_CALL_KINDS_2:
            return
        if self._is_runtime_executable(producer.args[0]):
            return
        # A loaded method call takes the pair's two words, then its arguments.
        operand_count = len(producer.args) + (
            producer.kind == FrontendKinds.CALL_LOADED_METHOD
        )
        custody = ["transferred"] * operand_count
        if producer.kind in _MARK_SOURCE_CALL_KINDS_1:
            # Source syntax owns this fact, even when suspension reloads the
            # builder from a scratch cell. A value's producer cannot recover it.
            if (
                call_form(node, module_imports=self._module_import_bindings())
                == "expanded"
            ):
                custody[0] = "borrowed"
        if producer.metadata is None:
            producer.metadata = {}
        producer.metadata["argument_custody"] = custody

    def _module_function_symbol(self, module_name: str, func_id: str) -> str | None:
        """The code symbol the defining module reserved for its function
        ``func_id``, or None when the name has no unambiguous symbol
        (``source_function_symbols``); the caller keeps the generic call."""
        declaration = self._module_function_declaration(module_name, func_id)
        if declaration is None or not declaration.unambiguous_symbol:
            return None
        symbol = compiled_symbols.module_function_symbol(module_name, func_id)
        self.module_function_symbol_targets[symbol] = (module_name, func_id)
        return symbol

    def _known_module_function_type_hint(
        self, module_name: str | None, func_id: str
    ) -> str | None:
        if module_name is None:
            module_name = self.module_name
        normalized = normalize_stdlib_module_name(module_name)
        if normalized is not None:
            module_name = normalized
        if not self._is_linkable_module_function_symbol(module_name, func_id):
            return None
        declaration = self._module_function_declaration(module_name, func_id)
        if declaration is None or declaration.decorated:
            return None
        kind = normalize_function_kind(declaration.kind)
        if kind is None:
            return None
        func_symbol = self._module_function_symbol(module_name, func_id)
        if func_symbol is None:
            return None
        if kind == FunctionKind.SYNC:
            return f"Func:{func_symbol}"
        param_count = 0 if declaration.variadic else declaration.parameter_count
        frame_plan = stateful_function_frame_plan(
            kind=kind,
            poll_symbol=f"{func_symbol}_poll",
            param_count=param_count,
            has_closure=False,
            gen_control_size=GEN_CONTROL_SIZE,
        )
        closure_size = self._task_closure_size(
            frame_plan.payload_slots,
            include_gen_control=frame_plan.include_gen_control,
        )
        return frame_plan.function_type_hint(closure_size)

    def _emit_builtin_function(
        self, func_id: str, *, runtime_requirement_bits: int = 0
    ) -> MoltValue:
        spec = BUILTIN_FUNC_SPECS[func_id]
        arity = _builtin_func_abi_arity(spec)
        name_val = MoltValue(self.next_var(), type_hint="str")
        self.emit(MoltOp(kind="CONST_STR", args=[func_id], result=name_val))
        # This operation acquires a mutable public binding. It may have been
        # replaced with any Python object; publication already owns metadata.
        func_val = MoltValue(self.next_var(), type_hint="Any")
        self.emit(
            MoltOp(
                kind="BUILTIN_FUNC",
                args=[spec.runtime, arity, name_val],
                result=func_val,
                metadata={
                    "builtin_name": func_id,
                    **(
                        {"runtime_requirement_bits": runtime_requirement_bits}
                        if runtime_requirement_bits
                        else {}
                    ),
                },
            )
        )
        return func_val
