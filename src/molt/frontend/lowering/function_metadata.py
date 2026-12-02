"""FunctionMetadataMixin: callable defaults, metadata, and known-function facts.

Move-only extraction from frontend/__init__.py. This lowering authority owns
callable parameter/default shape, function metadata emission, builtin function
metadata construction, and known-module function kind/type-hint lookups shared by
call, function, class, and module visitors.
"""

from __future__ import annotations

from molt.frontend.lowering.op_kinds_generated import (
    FrontendKinds,
    FrontendOpKind,
)


from molt import compiled_symbols
from molt.builtin_callables import BUILTIN_FUNC_SPECS
from molt.compiler_analysis.python_imports import normalize_stdlib_module_name
from molt.compiler_analysis.python_call_arguments import call_form

import ast
import json
from dataclasses import dataclass
from struct import Struct
from typing import TYPE_CHECKING, Any, Callable, Protocol, Sequence, TypeVar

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
from molt.frontend.sema import stateful_function_frame_plan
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


if TYPE_CHECKING:
    from molt.frontend._protocol import _GeneratorProtocol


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


_DECLARATION_HEADER = Struct("<IIIIBB")
_DECLARATION_LENGTH = Struct("<I")


def _compiled_declaration(metadata: MaterializedFunctionMetadata) -> bytes:
    """Encode the immutable declaration read by the compiled code constructor."""
    vararg = metadata.vararg is not None
    varkw = metadata.varkw is not None
    kind = {
        FunctionKind.SYNC: 0,
        FunctionKind.GENERATOR: 1,
        FunctionKind.ASYNC: 2,
        FunctionKind.ASYNC_GENERATOR: 3,
    }[metadata.execution_kind]
    packet = bytearray(
        _DECLARATION_HEADER.pack(
            metadata.trace_lineno,
            len(metadata.posonly_params),
            len(metadata.posonly_params) + len(metadata.pos_or_kw_params),
            len(metadata.kwonly_params),
            kind,
            int(vararg) | (int(varkw) << 1),
        )
    )

    def put_string(value: str | None) -> None:
        if value is None:
            packet.extend(b"\xff\xff\xff\xff")
            return
        data = value.encode("utf-8", errors="surrogatepass")
        packet.extend(_DECLARATION_LENGTH.pack(len(data)))
        packet.extend(data)

    for text in (
        metadata.name,
        metadata.qualname,
        metadata.trace_filename,
        metadata.docstring,
    ):
        put_string(text)
    for names in (
        metadata.varnames,
        metadata.code_names,
        metadata.freevars,
        metadata.cellvars,
    ):
        packet.extend(_DECLARATION_LENGTH.pack(len(names)))
        for text in names:
            put_string(text)
    return bytes(packet)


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

    execution_kind = {
        FunctionKind.SYNC: 0,
        FunctionKind.GENERATOR: 1,
        FunctionKind.ASYNC: 2,
        FunctionKind.ASYNC_GENERATOR: 3,
    }[metadata.execution_kind]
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


class _FrontendFunctionMetadataEmitter(FunctionMetadataEmitter[MoltValue]):
    def __init__(self, owner: _GeneratorProtocol) -> None:
        self._owner = owner

    def _result(
        self, kind: FrontendOpKind, *, type_hint: str, args: list[Any]
    ) -> MoltValue:
        value = MoltValue(self._owner.next_var(), type_hint=type_hint)
        self._owner.emit(MoltOp(kind=kind, args=args, result=value))
        return value

    def const_str(self, value: str) -> MoltValue:
        return self._result("CONST_STR", type_hint="str", args=[value])

    def const_int(self, value: int) -> MoltValue:
        return self._result("CONST", type_hint="int", args=[value])

    def const_none(self) -> MoltValue:
        return self._result("CONST_NONE", type_hint="None", args=[])

    def tuple_new(self, values: list[MoltValue]) -> MoltValue:
        return self._result("TUPLE_NEW", type_hint="tuple", args=list(values))

    def code_new(self, values: list[MoltValue]) -> MoltValue:
        return self._result("CODE_NEW", type_hint="code", args=list(values))

    def init_compiled(
        self,
        function: MoltValue,
        metadata: MaterializedFunctionMetadata,
        defaults: FunctionDefaults,
        code_symbol: str,
    ) -> None:
        module = self.const_str(metadata.module)
        declaration = self._result(
            "CONST_BYTES", type_hint="bytes", args=[_compiled_declaration(metadata)]
        )
        linetable = self.const_none()
        code = MoltValue(self._owner.next_var(), type_hint="code")
        self._owner.emit(
            MoltOp(
                kind="FUNCTION_INIT_COMPILED",
                args=[
                    function,
                    module,
                    defaults.positional,
                    defaults.keyword,
                    declaration,
                    linetable,
                ],
                result=code,
                metadata={
                    "code_symbol": code_symbol,
                    "code_first_line": metadata.trace_lineno,
                },
            )
        )
        self.code_slot_set(code_symbol, code)

    def code_slot_set(self, code_symbol: str, code: MoltValue) -> None:
        self._owner._register_code_symbol(code_symbol)
        self._owner.emit(
            MoltOp(
                kind="CODE_SLOT_SET",
                args=[code, self._owner._emit_globals_dict()],
                result=MoltValue("none"),
                metadata={"code_symbol": code_symbol},
            )
        )

    def init_metadata(
        self,
        function: MoltValue,
        metadata: MoltValue,
        code: MoltValue,
        bind_kind: MoltValue,
    ) -> None:
        self._owner._emit_runtime_call(
            "molt_function_init_metadata_packed",
            [function, metadata, code, bind_kind],
            type_hint="None",
        )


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
    ) -> FunctionDefaults:
        if default_exprs:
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
        code_symbol: str | None,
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
        bind_kind: int | None = None,
        varnames: list[str] | None = None,
        code_names: list[str] | None = None,
        freevars: Sequence[str] = (),
        cellvars: Sequence[str] = (),
    ) -> CodeSlotDeclaration | None:
        """Emit the function object's metadata and, for compiled code, its
        code object. Returns that code object's slot declaration (None
        without one): the layout of its synchronous frames' homes."""
        parameters = self._varnames_from_params(
            posonly_params=posonly_params,
            pos_or_kw_params=pos_or_kw_params,
            kwonly_params=kwonly_params,
            vararg=vararg,
            varkw=varkw,
        )
        varnames_list = parameters if varnames is None else varnames
        metadata = MaterializedFunctionMetadata(
            name=name,
            qualname=qualname,
            module=module_override or self.module_name,
            posonly_params=tuple(posonly_params),
            pos_or_kw_params=tuple(pos_or_kw_params),
            kwonly_params=tuple(kwonly_params),
            vararg=vararg,
            varkw=varkw,
            docstring=docstring,
            execution_kind=execution_kind,
            bind_kind=bind_kind,
            code_symbol=code_symbol,
            trace_filename=trace_filename or self.source_path or "<unknown>",
            trace_lineno=int(trace_lineno or 0),
            varnames=tuple(varnames_list),
            code_names=tuple(code_names or ()),
            freevars=tuple(freevars),
            cellvars=tuple(cellvars),
        )
        emitter = _FrontendFunctionMetadataEmitter(self)
        if code_symbol is None:
            emit_materialized_function_metadata(
                emitter,
                function=func_val,
                materialize_defaults=lambda function: (
                    function,
                    defaults.positional,
                    defaults.keyword,
                ),
                metadata=metadata,
            )
            return None
        if varnames_list[: len(parameters)] != parameters or bind_kind is not None:
            raise ValueError(
                f"invalid compiled function declaration for {code_symbol!r}"
            )
        emitter.init_compiled(func_val, metadata, defaults, code_symbol)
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
        payload = {
            "schema_version": 4,
            "kind": "molt_gpu_kernel",
            "symbol": func_symbol,
            "name": func_name,
            "params": list(func_info["params"]),
            **project_kernel_ops(
                list(func_info["params"]),
                self.map_ops_to_json(func_info["ops"], function_name=func_name),
            ),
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

    def _lookup_func_defaults(
        self, module_name: str | None, func_id: str
    ) -> dict[str, Any] | None:
        if module_name is None:
            module_name = self.module_name
        normalized = normalize_stdlib_module_name(module_name)
        if normalized is not None:
            module_name = normalized
        module_defaults = self.known_func_defaults.get(module_name)
        if module_defaults is None and module_name == self.module_name:
            module_defaults = self.module_func_defaults
        if module_defaults is None:
            return None
        return module_defaults.get(func_id)

    @staticmethod
    def _normalize_func_kind(kind: object) -> FunctionKind | None:
        return normalize_function_kind(kind)

    def _lookup_func_kind(
        self, module_name: str | None, func_id: str
    ) -> FunctionKind | None:
        if module_name is None:
            module_name = self.module_name
        normalized = normalize_stdlib_module_name(module_name)
        if normalized is not None:
            module_name = normalized
        module_kinds = self.known_func_kinds.get(module_name)
        if module_kinds is None and module_name == self.module_name:
            module_kinds = self.module_declared_funcs
        if module_kinds is None:
            return None
        return self._normalize_func_kind(module_kinds.get(func_id))

    def _known_function_symbol_target(self, func_symbol: str) -> tuple[str, str] | None:
        """The (module, function) a linkable module-function symbol names.

        `_module_function_symbol` records each symbol it spells; a symbol is
        never parsed back into its module.
        """
        return self.module_function_symbol_targets.get(func_symbol)

    def _known_function_kind(
        self, module_name: str, func_id: str
    ) -> FunctionKind | None:
        """The declared execution kind of a linkable module function: its
        module's kind table, else its recorded default specification. None
        when neither declares one; no kind is ever inferred."""
        info = self._lookup_func_defaults(module_name, func_id)
        info_kind = self._normalize_func_kind(info.get("kind")) if info else None
        return self._lookup_func_kind(module_name, func_id) or info_kind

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
            if self._sema is None:
                raise AssertionError(
                    "module sema must be populated before lowering calls"
                )
            # Source syntax owns this fact, even when suspension reloads the
            # builder from a scratch cell. A value's producer cannot recover it.
            if call_form(node, module_imports=self._sema.import_names) == "expanded":
                custody[0] = "borrowed"
        if producer.metadata is None:
            producer.metadata = {}
        producer.metadata["argument_custody"] = custody

    def _module_function_symbol(self, module_name: str, func_id: str) -> str | None:
        """The code symbol the defining module reserved for its function
        ``func_id``, or None when the name has no unambiguous symbol
        (``source_function_symbols``); the caller keeps the generic call."""
        info = self._lookup_func_defaults(module_name, func_id)
        base = info.get("symbol_base") if info is not None else None
        if not isinstance(base, str):
            return None
        symbol = compiled_symbols.module_function_symbol(module_name, base)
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
        info = self._lookup_func_defaults(module_name, func_id)
        if info is not None and info.get("has_decorators"):
            return None
        # A static callable identity requires the target's declared kind.
        kind = self._known_function_kind(module_name, func_id)
        if kind is None:
            return None
        func_symbol = self._module_function_symbol(module_name, func_id)
        if func_symbol is None:
            return None
        if kind == FunctionKind.SYNC:
            return f"Func:{func_symbol}"
        total_params = info.get("params") if info is not None else None
        param_count = total_params if isinstance(total_params, int) else 0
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
