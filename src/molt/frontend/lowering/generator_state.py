"""GeneratorStateMixin: generator construction and reset-state authority.

Owns the assembled generator's constructor plus shared reset primitives for
per-function and module-chunk transient state. The constructor body is a
move-only extraction from frontend/__init__.py; reset helpers centralize the
state lists that were previously duplicated across constructor, start_function,
and module chunk reset paths.
"""

from __future__ import annotations

from molt._python_release_generated import CPYTHON_C_MODULES

from molt.compiler_analysis.native_support_slice import ModuleBodySelection
from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.compiler_analysis.python_namespace_writes import PythonOwnNamespaceWrites
from molt.compiler_analysis.python_source_keys import PythonSourceKey

import ast
from collections import Counter
from typing import TYPE_CHECKING, Any, Literal

from molt.frontend._mixin_base import GeneratorMixinBase
from collections.abc import Mapping

from molt.frontend.class_model import ClassModel, ClassView
from molt.frontend._types import (
    _ClassNsScope,
    AsyncFrameSlot,
    ClassId,
    MethodValues,
    CallableId,
    GeneratedCallableId,
    CodeSlotDeclaration,
    CompatibilityReporter,
    ComprehensionBinding,
    ExactClassFact,
    FuncInfo,
    LoopScope,
    MoltOp,
    MoltValue,
    TypeHint,
    TypeParameterBinding,
    SourceCallableDecision,
)
from molt.frontend.lowering.class_resolution import ClassDefinitionIndex
from molt.logical_source_paths import is_stdlib_logical_path
from molt.frontend.sema import SemaResult
from molt.frontend.module_publication import CallableDeclaration
from molt.compiler_analysis.python_signature import PythonSignature
from molt.compiler_analysis.python_function_kind import FunctionKind
from molt.native_callable_exports import (
    NativeCallableExportError,
    normalize_native_callable_export,
)

if TYPE_CHECKING:
    from molt.source_callable_bodies import SourceCallableBodies, SourceCallableBody
    from molt.compiler_analysis.python_imports import (
        ModuleExecutionKind,
        ModuleSourceRole,
    )
    from molt.type_facts import TypeFacts


FUNCTION_LOCAL_BINDING_STATE_ATTRS = (
    "locals",
    "frame_code_slots",
    "frame_home_slots",
    "compiler_bindings",
    "parameter_bindings",
    "type_parameter_bindings",
    "boxed_locals",
    "closure_locals",
    "comp_shadow_locals",
    "comprehension_bindings",
    "current_python_first_arg",
    "python_frame_context_active",
    "python_class_frame_owner",
    "_class_ns_stack",
    "_class_body_depth",
    "boxed_local_hints",
    "free_vars",
    "free_var_hints",
    "global_decls",
    "nonlocal_decls",
    "scope_assigned",
    "del_targets",
    "unbound_check_names",
    "exact_locals",
    "exact_class_token",
    "_builtin_guard_arm",
)

FUNCTION_IMPORT_RESOLUTION_STATE_ATTRS = (
    "imported_names",
    "imported_attr_names",
    "imported_modules",
    "imported_module_provenance",
    "_module_provenance_flow_stack",
    "local_imported_names",
    "local_imported_modules",
    "imported_module_attr_mutations",
)

FUNCTION_ASYNC_SCOPE_STATE_ATTRS = (
    "async_locals",
    "async_frame_slots",
    "async_internal_bindings",
    "async_locals_base",
    "async_closure_offset",
    "async_public_hints",
    "async_internal_hints",
)

FUNCTION_TYPE_HINT_SCOPE_STATE_ATTRS = (
    "explicit_type_hints",
    "container_elem_hints",
    "dict_key_hints",
    "dict_value_hints",
    "bytearray_len_hints",
)

FUNCTION_CACHE_STATE_ATTRS = (
    "const_ints",
    "_op_by_result",
    "in_generator",
    "current_line",
    "_expr_col",
    "_expr_line",
    "_statement_site",
)

FUNCTION_CONTROL_FLOW_STATE_ATTRS = (
    "control_flow_depth",
    "try_end_labels",
    "try_scopes",
    "try_suppress_depth",
    "try_handler_scopes",
    "function_exception_label",
    "exception_stack_depth_baseline",
    "exception_stack_prev_baseline",
    "return_unwind_depth",
    "active_exceptions",
    "loop_scopes",
    "loop_layout_guards",
    "loop_guard_assumptions",
    "block_terminated",
)

FUNCTION_CONTEXT_STATE_ATTRS = (
    "current_method_first_param",
    "defer_module_attrs",
    "deferred_module_attrs",
    "class_definition_pending",
)

FUNCTION_STATE_SNAPSHOT_ATTRS = (
    FUNCTION_CONTEXT_STATE_ATTRS
    + FUNCTION_LOCAL_BINDING_STATE_ATTRS
    + FUNCTION_ASYNC_SCOPE_STATE_ATTRS
    + FUNCTION_TYPE_HINT_SCOPE_STATE_ATTRS
    + FUNCTION_CONTROL_FLOW_STATE_ATTRS
    + FUNCTION_IMPORT_RESOLUTION_STATE_ATTRS
    + FUNCTION_CACHE_STATE_ATTRS
)


class GeneratorStateMixin(GeneratorMixinBase):
    comprehension_bindings: dict[str, ComprehensionBinding]
    current_python_first_arg: str | MoltValue | None
    _next_exact_class_token: int
    exact_class_token: int
    exact_locals: dict[str, ExactClassFact]
    loop_layout_guards: list[dict[str, tuple[ClassId, MoltValue, int]]]
    loop_guard_assumptions: list[dict[str, tuple[ClassId, bool, int]]]

    def _capture_state_attrs(self, attrs: tuple[str, ...]) -> dict[str, Any]:
        missing = [name for name in attrs if not hasattr(self, name)]
        if missing:
            raise AssertionError(
                f"state capture requested uninitialized attrs: {missing}"
            )
        return {name: getattr(self, name) for name in attrs}

    def _restore_state_attrs(
        self, attrs: tuple[str, ...], state: dict[str, Any]
    ) -> None:
        expected = set(attrs)
        actual = set(state)
        if actual != expected:
            missing = sorted(expected - actual)
            extra = sorted(actual - expected)
            raise AssertionError(
                f"state restore payload drift: missing={missing} extra={extra}"
            )
        for name in attrs:
            setattr(self, name, state[name])

    def _capture_function_scope_state(self) -> dict[str, Any]:
        return self._capture_state_attrs(FUNCTION_STATE_SNAPSHOT_ATTRS)

    def _restore_function_scope_state(self, state: dict[str, Any]) -> None:
        self._restore_state_attrs(FUNCTION_STATE_SNAPSHOT_ATTRS, state)

    def _reset_local_binding_state(
        self,
        *,
        reset_del_targets: bool,
    ) -> None:
        self.locals = {}
        # A synchronous frame's code slots and each binding's home among them
        # (`start_function`); None in module code and stateful activations.
        self.frame_code_slots: CodeSlotDeclaration | None = None
        self.frame_home_slots: dict[str, int] | None = None
        self.compiler_bindings: dict[str, MoltValue] = {}
        self.parameter_bindings: dict[str, str] = {}
        self.type_parameter_bindings: dict[str, TypeParameterBinding] = {}
        self.boxed_locals = {}
        self.closure_locals = set()
        self.comp_shadow_locals = set()
        # Builtin binding guard arm being lowered (HF-79); never crosses a scope.
        self._builtin_guard_arm = None
        self.comprehension_bindings: dict[str, ComprehensionBinding] = {}
        self.current_python_first_arg: str | MoltValue | None = None
        self.python_frame_context_active = False
        self.python_class_frame_owner: ClassId | None = None
        # A real function/code-object boundary does not inherit class LOAD_NAME
        # storage. Annotation evaluators capture their required owners through
        # explicit closure inputs rather than retaining outer-function SSA.
        self._class_ns_stack: list[_ClassNsScope] = []
        self._class_body_depth: int = 0
        self.boxed_local_hints: dict[str, TypeHint] = {}
        self.free_vars = {}
        self.free_var_hints: dict[str, TypeHint] = {}
        self.global_decls = set()
        self.nonlocal_decls = set()
        self.scope_assigned = set()
        if reset_del_targets:
            self.del_targets = set()
        self.unbound_check_names = set()
        self.exact_class_token = self._advance_exact_class_token()
        self.exact_locals = {}

    def _reset_import_resolution_state(
        self,
        *,
        reset_module_attr_mutations: bool,
    ) -> None:
        self.imported_names = dict(self.global_imported_names)
        self.imported_attr_names = dict(self.global_imported_attr_names)
        self.imported_modules = dict(self.global_imported_modules)
        self.imported_module_provenance = dict(self.global_imported_module_provenance)
        self._module_provenance_flow_stack = []
        self.local_imported_names = set()
        self.local_imported_modules = set()
        if reset_module_attr_mutations:
            self.imported_module_attr_mutations = set(
                self.global_imported_module_attr_mutations
            )

    def _reset_async_scope_state(self) -> None:
        self.async_locals: dict[str, AsyncFrameSlot] = {}
        self.async_frame_slots: list[AsyncFrameSlot] = []
        self.async_internal_bindings: dict[str, AsyncFrameSlot] = {}
        self.async_locals_base = 0
        self.async_closure_offset = None
        self.async_public_hints: dict[str, TypeHint] = {}
        self.async_internal_hints: dict[str, TypeHint] = {}

    def _reset_type_hint_scope_state(self, *, reset_bytearray_len: bool) -> None:
        self.explicit_type_hints: dict[str, TypeHint] = {}
        self.container_elem_hints: dict[str, TypeHint] = {}
        self.dict_key_hints: dict[str, TypeHint] = {}
        self.dict_value_hints: dict[str, TypeHint] = {}
        if reset_bytearray_len:
            self.bytearray_len_hints = {}

    def _reset_function_cache_state(self) -> None:
        self.const_ints = {}
        # Producing-op index (result SSA name -> MoltOp), maintained by emit().
        # Value names are globally unique (next_var), so no per-function reset is
        # needed beyond clearing the current function/chunk view.
        self._op_by_result = {}
        self.in_generator = False
        self.current_line = None
        self._expr_col = None
        self._expr_line = None
        self._statement_site = None

    def _reset_control_flow_state(
        self,
        *,
        reset_function_exception_label: bool,
    ) -> None:
        self.control_flow_depth = 0
        self.try_end_labels = []
        self.try_scopes = []
        self.try_suppress_depth = None
        self.try_handler_scopes = []
        if reset_function_exception_label:
            self.function_exception_label = self.next_label()
        self.exception_stack_depth_baseline = None
        self.exception_stack_prev_baseline = None
        self.return_unwind_depth = 0
        self.block_terminated = False
        self.loop_scopes: list[LoopScope] = []
        self.loop_layout_guards = []
        self.loop_guard_assumptions = []
        self.active_exceptions = []

    def __init__(
        self,
        type_hint_policy: Literal["ignore", "trust", "check"] = "ignore",
        *,
        source_path: str | None = None,
        type_facts: "TypeFacts | None" = None,
        type_facts_module: str | None = None,
        module_name: str | None = None,
        module_spec_name: str | None = None,
        module_execution_kind: ModuleExecutionKind | None = None,
        module_source_role: ModuleSourceRole = "user",
        namespace_premise: PythonNamespacePremise | None = None,
        binding_namespace_view: PythonNamespacePremise | None = None,
        namespace_own_writes: PythonOwnNamespaceWrites | None = None,
        enable_phi: bool = True,
        known_modules: set[str] | None = None,
        direct_call_modules: set[str] | None = None,
        known_classes: Mapping[ClassId, ClassModel] | None = None,
        stdlib_allowlist: set[str] | None = None,
        known_func_defaults: dict[str, dict[str, dict[str, Any]]] | None = None,
        known_func_kinds: dict[str, dict[str, str]] | None = None,
        native_callable_exports: dict[str, dict[str, Any]] | None = None,
        native_python_exports: set[str] | None = None,
        module_body_selection: ModuleBodySelection | None = None,
        source_callable_bodies: SourceCallableBodies | None = None,
        target_python: tuple[int, int] | None = None,
        target_sys_platform: str | None = None,
        module_chunking: bool = False,
        module_chunk_max_ops: int = 0,
    ) -> None:
        from molt.host_python import require_frontend_python
        from molt.target_python import (
            TargetPythonVersion,
            _DEFAULT_TARGET_PYTHON_VERSION,
            require_supported_target_python,
        )

        require_frontend_python()
        if target_python is None:
            target_python = _DEFAULT_TARGET_PYTHON_VERSION.feature_version
        require_supported_target_python(TargetPythonVersion(*target_python, micro=0))
        self.funcs_map: dict[str, FuncInfo] = {
            "molt_main": {
                "params": [],
                "param_types": [],
                "return_abi": "void",
                "return_hint": None,
                "ops": [],
            }
        }
        self.current_func_name: str = "molt_main"
        self.current_ops: list[MoltOp] = self.funcs_map["molt_main"]["ops"]
        self.func_code_ids: dict[str, int] = {}
        self.code_slots_emitted = False
        self.var_count: int = 0
        self.reserved_python_identifiers: set[str] = set()
        self.source_callable_bodies: SourceCallableBodies | None = (
            source_callable_bodies
        )
        self.source_callable_decisions: Counter[SourceCallableDecision] = Counter()
        self._source_callable_nodes: dict[ast.AST, SourceCallableBody] = {}
        self._source_callable_temporary_names: set[str] = set()
        self.state_count: int = 0
        # Other modules' sealed class models; this module's classes join as
        # drafts while their statements lower and as models once sealed.
        self.known_classes: dict[ClassId, ClassModel] = dict(known_classes or {})
        self.classes: dict[ClassId, ClassView] = dict(self.known_classes)
        # Lowering-only values of this module's classes (never published).
        self.class_method_values: dict[ClassId, dict[str, MethodValues]] = {}
        self.class_value_names: dict[ClassId, str] = {}
        # Each compiled method symbol's defining class: the `C` of a
        # zero-argument `super()` in its body (design 78, 5.10 step 4).
        self.method_classes: dict[str, ClassId] = {}
        # Class statements whose body holds a `nonlocal __class__`: a function
        # there may rebind or empty the shared `__class__` cell.
        self.class_cell_rebound: set[ClassId] = set()
        # Class statements this module lowered, in lowering order.
        self.local_class_ids: list[ClassId] = []
        # The current module's class statements; set by visit_Module.
        self._class_index: ClassDefinitionIndex | None = None
        # Lowering-time derived class facts; a sealed ClassModel stays frozen.
        self._exception_subclass_memo: dict[ClassId, bool] = {}
        # Token allocation belongs to the generator, not to a restorable
        # function scope. Restoring an outer scope must never recycle a token
        # that was already used while lowering a nested function.
        self._next_exact_class_token = 0
        self._reset_local_binding_state(reset_del_targets=True)
        self._expr_line: tuple[int, int] | None = None
        self._statement_site: tuple[int, int, int | None, int | None] | None = None
        self._expr_col: tuple[int, int] | None = (
            None  # expression-level col_offset for traceback carets
        )
        self.globals: dict[str, MoltValue] = {}
        # Final entry-module callable binding state.  Publication/import/delete
        # lowering updates this table in execution order; serialization carries
        # it on the entry module initializer for linker contract projection.
        self.app_callable_bindings: dict[str, dict[str, Any]] = {}
        # Class calls that keep the runtime class protocol, keyed by the
        # emitting function: one line per site naming the refused fact.
        # Serialization carries them as assembly metadata; integration
        # publishes them with the closed-world binding diagnostics.
        self.constructor_fallbacks: dict[str, list[str]] = {}
        # Initializer symbol -> every construction site of its class, when
        # only resolved constructions enter it; and the construction sites
        # lowered to a direct entry (allocation plus inline or direct
        # initializer). Serialization keeps an initializer's
        # ``entries_resolved`` only when each of its sites is direct.
        self.initializer_sites: dict[str, tuple[PythonSourceKey, ...]] = {}
        self.direct_constructions: set[PythonSourceKey] = set()
        self.module_chunk_globals: set[str] = set()
        self.func_symbol_names: dict[str, str] = {}
        self.func_default_specs: dict[str, dict[str, Any]] = {}
        # Each def's parameter shape, keyed by its code symbol (HF-670).
        self.python_signatures: dict[str, PythonSignature] = {}
        self.callable_declarations: dict[str, CallableDeclaration] = {}
        self.declaration_only_symbols: set[str] = set()
        self.source_callable_symbols: dict[CallableId, str] = {}
        self.module_declared_funcs: dict[str, FunctionKind] = {}
        self.module_declared_classes: set[str] = set()
        self.stable_module_classes: set[str] = set()
        self.module_defined_funcs: set[str] = set()
        self.module_elided_deleted_funcs: set[str] = set()
        # Whether any scope of the module binds ``globals`` (HF-844).
        # Module-level class statements whose body has not finished lowering.
        self.class_definition_pending: set[ClassId] = set()
        self.module_global_mutations: set[str] = set()
        self.module_globals_dict_escaped = False
        # Track the last-known type hint for module-scope attributes.
        # Populated by _emit_module_attr_set_on and read by _emit_module_attr_get.
        # Module-scope loop variables keep their scalar hints this way.
        self._module_attr_type_hints: dict[str, TypeHint] = {}
        self.mutated_classes: set[ClassId] = set()
        self.instance_attr_mutations: dict[ClassId, set[str]] = {}
        # Other modules' classes by the module binding that exports them.
        self._class_exports: dict[tuple[str, str], ClassId] = {}
        self.global_imported_names: dict[str, str] = {}
        # Maps bind_name -> original attr_name for `from X import Y as Z`
        # (bind_name="Z", attr_name="Y").  Used to resolve cross-module call
        # targets to the original function name rather than the alias.
        self.global_imported_attr_names: dict[str, str] = {}
        self.global_imported_modules: dict[str, str] = {}
        self.global_imported_module_provenance: dict[str, frozenset[str]] = {}
        self.global_imported_module_attr_mutations: set[tuple[str, str]] = set()
        self._reset_import_resolution_state(reset_module_attr_mutations=True)
        self._gpu_body_origin_candidates: dict[int, dict[str, Any]] = {}
        self.local_intrinsic_wrappers: dict[str, tuple[str, ...]] = {}
        # Track aliases for ``import typing as <alias>`` so that
        # ``@<alias>.overload`` is recognised as a typing overload stub.
        self._reset_async_scope_state()
        self.target_python: tuple[int, int] = target_python
        # Python 3.14 owns deferred evaluation through __annotate__; 3.12/3.13
        # retain eager evaluation unless future annotations applies.
        self.eager_annotations = target_python < (3, 14)
        self.type_hint_policy = type_hint_policy
        self.in_annotation = False
        self._reset_type_hint_scope_state(reset_bytearray_len=True)
        self.global_elem_hints: dict[str, TypeHint] = {}
        if module_source_role not in {"user", "stdlib"}:
            raise ValueError(f"invalid source provider role: {module_source_role!r}")
        self.module_source_role: ModuleSourceRole = module_source_role
        # SourceOwner.C_GLUE (HF-1035): a stdlib module standing in for one
        # CPython implements in C runs as C-level code. Its functions carry
        # `execution_kind = native`.
        self.c_glue_module: bool = (
            module_source_role == "stdlib"
            and module_name is not None
            and module_name
            in CPYTHON_C_MODULES[f"{target_python[0]}.{target_python[1]}"]
        )
        self.namespace_premise: PythonNamespacePremise | None = namespace_premise
        self.binding_namespace_view = binding_namespace_view
        # The module's own namespace writes for its selection (HF-938 Q1).
        self.namespace_own_writes: PythonOwnNamespaceWrites | None = (
            namespace_own_writes
        )
        # A bundled stdlib module is identified by its logical source path,
        # which only the CLI's toolchain-root mapping assigns (HF-372).
        self.stdlib_hint_trust = source_path is not None and is_stdlib_logical_path(
            source_path
        )
        self._source_is_stdlib_module = self.stdlib_hint_trust
        self.target_sys_platform = target_sys_platform
        self.global_dict_key_hints: dict[str, TypeHint] = {}
        self.global_dict_value_hints: dict[str, TypeHint] = {}
        self.type_facts: TypeFacts | None = type_facts
        self._init_module_lifecycle_state(
            source_path=source_path,
            module_name=module_name,
            module_spec_name=module_spec_name,
            module_execution_kind=module_execution_kind,
            module_chunking=module_chunking,
            module_chunk_max_ops=module_chunk_max_ops,
            known_modules=known_modules,
            direct_call_modules=direct_call_modules,
            stdlib_allowlist=stdlib_allowlist,
            target_python=target_python,
        )
        self.type_facts_module: str = type_facts_module or self.module_name
        self.enable_phi = enable_phi
        self.known_func_defaults: dict[str, dict[str, dict[str, Any]]] = (
            known_func_defaults or {}
        )
        self.known_func_kinds: dict[str, dict[str, str]] = known_func_kinds or {}
        self.native_callable_exports: dict[str, dict[str, Any]] = {}
        for qualified_name, spec in (native_callable_exports or {}).items():
            if not isinstance(qualified_name, str) or not isinstance(spec, dict):
                raise ValueError(
                    "native_callable_exports must map qualified names to objects"
                )
            try:
                normalized = normalize_native_callable_export(
                    spec, qualified_name=qualified_name
                )
            except NativeCallableExportError as exc:
                raise ValueError(
                    f"native callable export {qualified_name!r} is invalid: {exc}"
                ) from exc
            self.native_callable_exports[qualified_name] = normalized.digest_payload()
        self.native_python_exports: set[str] = {
            qualified_name
            for qualified_name in (native_python_exports or set())
            if isinstance(qualified_name, str) and qualified_name
        }
        if module_body_selection is None:
            support_roots: set[str] = set()
            for qualified_name, spec in self.native_callable_exports.items():
                if spec.get("provider_module") != self.module_name:
                    continue
                name = spec.get("name")
                if not isinstance(name, str) or not name:
                    name = qualified_name.rsplit(".", 1)[-1]
                if name:
                    support_roots.add(name)
            module_body_selection = ModuleBodySelection.from_requested_roots(
                support_roots
            )
        if not isinstance(module_body_selection, ModuleBodySelection):
            raise ValueError("frontend requires a module body selection")
        self.module_body_selection: ModuleBodySelection = module_body_selection
        self.module_func_defaults: dict[str, dict[str, Any]] = {}
        self.module_annotations: MoltValue | None = None
        self.module_annotation_items: list[tuple[str, ast.expr, int]] = []
        self.module_annotation_ids: dict[int, int] = {}
        self.module_annotation_exec_map: MoltValue | None = None
        self.module_annotation_exec_name: str | None = None
        self.module_annotation_exec_counter = 0
        self.module_annotation_emitted = False
        self.module_annotations_conditional = False
        self.class_annotation_items: list[tuple[str, ast.expr, int]] = []
        self.class_annotation_exec_map: MoltValue | None = None
        self.class_annotation_exec_counter = 0
        self.annotation_name_counter = 0
        self.future_annotations = False
        self.defer_module_attrs = False
        self.deferred_module_attrs: set[str] = set()
        self.compat = CompatibilityReporter(source_path=source_path)
        self._emitted_syntax_warnings: set[tuple[str, int, str]] = set()
        self._deferred_runtime_warnings: list[str] = []
        self._reset_control_flow_state(reset_function_exception_label=True)
        self.func_aliases: dict[str, str] = {}
        self.reserved_func_symbols: dict[CallableId | GeneratedCallableId, str] = {}
        self._reset_function_cache_state()
        self.lambda_counter = 0
        self.genexpr_counter = 0
        self.qualname_stack: list[tuple[str, bool]] = []
        self.current_method_first_param: str | None = None
        # Module-level constant dicts: name → {str_key: constant_value}
        # Populated during visit_Module to support compile-time **kwargs resolution
        # (e.g. @dataclass(**SLOTS) where SLOTS = {"slots": True}).
        self.module_const_dicts: dict[str, dict[str, Any]] = {}
        # The immutable SemaResult for the module currently being lowered (doc 44
        # §F2b). Computed once, pre-walk, by _populate_sema_state in visit_Module;
        # None until then (and for direct non-module lowering entry points).
        self._sema: SemaResult | None = None
        self._register_code_symbol("molt_main")
        self._emit_initial_module_object()
        self._apply_type_facts(None)
