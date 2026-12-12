"""StatementScopeVisitorMixin: module, global/nonlocal, import, and type-alias statements.

Move-only extraction from frontend/__init__.py. Keeps module assembly and import
binding statements together while assignment and control-flow statements live in
separate under-ceiling mixins.
"""

from __future__ import annotations

from molt.compiler_analysis.python_imports import is_compiler_intrinsics_module
from molt.compiler_analysis.python_identity_catalog_generated import (
    COMPILER_INTRINSIC_CALLABLES,
)

import ast
from molt.python_canonical_ast import canonical_python_module
from molt.python_private_names import (
    python_import_binding,
    python_source_field,
)

from molt.frontend._mixin_base import GeneratorMixinBase
from molt.compiler_analysis import native_support_slice as _native_support_slice
from molt.compiler_analysis.python_binding_facts import PythonClassPreparation
from molt.compiler_analysis.python_binding_flow import (
    PythonBindingPolicy,
    analyze_python_bindings,
)
from molt.compiler_analysis.python_syntax import require_python_syntax_target
from molt.compiler_analysis.python_lexical_scope import python_scope_syntax_error
from molt.compiler_analysis.python_source_keys import (
    python_ast_digest,
    python_node_source_key,
)
from molt.compiler_analysis.python_namespace_graph import (
    python_namespace_binding_policy,
)
from molt.compiler_analysis.static_truth import (
    static_if_live_branch,
    static_expression_result,
)
from molt.frontend._types import (
    MoltOp,
    MoltValue,
)
from molt.frontend.diagnostics import FrontendDiagnostic as Diagnostic
from molt.frontend.diagnostics import FrontendRejection, raise_compatibility_error


class StatementScopeVisitorMixin(GeneratorMixinBase):
    def _module_live_statements_for_target(
        self, statements: list[ast.stmt]
    ) -> list[ast.stmt]:
        live: list[ast.stmt] = []
        for stmt in statements:
            if isinstance(stmt, ast.If):
                branch = static_if_live_branch(
                    stmt,
                    **self._static_truth_kwargs(),
                )
                if branch is not None:
                    if static_expression_result(
                        stmt.test, **self._static_truth_kwargs()
                    ).evaluation_required:
                        # Discovery must retain the condition's observable work,
                        # not reintroduce loads from the proven-dead branch.
                        live.append(ast.copy_location(ast.Expr(value=stmt.test), stmt))
                    live.extend(self._module_live_statements_for_target(list(branch)))
                    continue
            live.append(stmt)
        return live

    @staticmethod
    def _side_effect_free_module_function_def(node: ast.FunctionDef) -> bool:
        if node.decorator_list:
            return False
        if node.returns is not None or node.type_comment is not None:
            return False
        args = node.args
        annotated_args = (
            list(args.posonlyargs)
            + list(args.args)
            + list(args.kwonlyargs)
            + ([args.vararg] if args.vararg is not None else [])
            + ([args.kwarg] if args.kwarg is not None else [])
        )
        if any(
            arg.annotation is not None or arg.type_comment is not None
            for arg in annotated_args
        ):
            return False
        if args.defaults or any(default is not None for default in args.kw_defaults):
            return False
        return True

    def _module_elidable_deleted_functions(self, node: ast.Module) -> frozenset[str]:
        # A leading underscore is not an accessibility boundary in Python.
        # Only a proven unobserved lifetime ending in deletion can be elided.
        counts, _, dynamic_bind = self._collect_module_assignments(node)
        if dynamic_bind:
            return frozenset()
        return frozenset(
            name
            for name in self._module_elidable_deleted_functions_in_block(
                list(node.body)
            )
            if counts.get(name) == 2  # One definition and its one deletion only.
        )

    def _module_elidable_deleted_functions_in_block(
        self, statements: list[ast.stmt]
    ) -> frozenset[str]:
        live = self._module_live_statements_for_target(statements)
        elidable = set(self._module_elidable_deleted_functions_in_live_block(live))
        for stmt in live:
            if not isinstance(stmt, ast.If):
                continue
            elidable.update(
                self._module_elidable_deleted_functions_in_block(list(stmt.body))
            )
            elidable.update(
                self._module_elidable_deleted_functions_in_block(list(stmt.orelse))
            )
        return frozenset(elidable)

    def _module_elidable_deleted_functions_in_live_block(
        self, live: list[ast.stmt]
    ) -> frozenset[str]:
        candidates = {
            stmt.name
            for stmt in live
            if isinstance(stmt, ast.FunctionDef)
            and self._side_effect_free_module_function_def(stmt)
        }
        if not candidates:
            return frozenset()
        live_def_index: dict[str, int] = {}
        live_delete_index: dict[str, int] = {}
        globals_escape_indices: set[int] = set()
        for index, stmt in enumerate(live):
            if isinstance(stmt, ast.FunctionDef) and stmt.name in candidates:
                live_def_index.setdefault(stmt.name, index)
            if self._module_globals_dict_escapes(
                ast.Module(body=[stmt], type_ignores=[])
            ):
                globals_escape_indices.add(index)
            if not isinstance(stmt, ast.Delete):
                continue
            for target in stmt.targets:
                if isinstance(target, ast.Name) and target.id in candidates:
                    live_delete_index.setdefault(target.id, index)

        class LoadCollector(ast.NodeVisitor):
            def __init__(self) -> None:
                self.loads: set[str] = set()

            def visit_Name(self, node: ast.Name) -> None:
                if isinstance(node.ctx, ast.Load):
                    self.loads.add(node.id)

        collector = LoadCollector()
        for stmt in live:
            collector.visit(stmt)
        return frozenset(
            name
            for name in candidates
            if name in live_def_index
            and name in live_delete_index
            and live_def_index[name] < live_delete_index[name]
            and name not in collector.loads
            and not any(
                index < live_delete_index[name] for index in globals_escape_indices
            )
        )

    def _prune_native_support_module_functions(self, node: ast.Module) -> ast.Module:
        pruned, _reachable, missing = _native_support_slice.prune_native_support_module(
            node, self.module_body_selection
        )
        if missing:
            raise FrontendRejection(
                Diagnostic.IMPORT_RESOLUTION,
                "native support callable export missing provider function",
                (
                    "declare provider_module only for upstream support source modules "
                    "that define the exported callable"
                ),
                f"{self.module_name} does not define: {', '.join(missing)}",
            )
        return pruned

    def prepare_source(self, source: str, *, filename: str = "<unknown>") -> ast.Module:
        """Bind an in-memory unit to the same source producer as a build."""
        tree = ast.parse(source, filename=filename)
        self._inline_source = (tree, source, self.source_path or filename)
        return tree

    def _reserve_source_identifiers(self, root: ast.AST) -> None:
        # Generated SSA values and source bindings share a serialized string
        # field, so reserve every source-level identifier before emitting the
        # first value. This keeps their origins disjoint for legal names such as
        # ``v0`` and ``v123``.
        identifiers: set[str] = set()
        self._source_callable_nodes.clear()
        self._source_tuple_slots.clear()
        receipts = self.source_callable_bodies
        inline, self._inline_source = self._inline_source, None
        for item in ast.walk(root):
            if isinstance(item, ast.Name):
                identifiers.add(item.id)
            elif isinstance(item, ast.arg):
                identifiers.add(item.arg)
            elif isinstance(item, ast.ClassDef):
                identifiers.add(item.name)
            elif isinstance(
                item,
                (
                    ast.FunctionDef,
                    ast.AsyncFunctionDef,
                    ast.Lambda,
                    ast.Tuple,
                    ast.ImportFrom,
                ),
            ):
                if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    identifiers.add(item.name)
                if inline is not None:
                    from molt.cli.source_body_publication import inline_callable_bodies

                    _, text, filename = inline
                    inline = None
                    receipts = self.source_callable_bodies = inline_callable_bodies(
                        text,
                        self.module_name,
                        filename,
                        self.target_python,
                        "main"
                        if self.module_execution_kind == "module"
                        else self.module_execution_kind,
                        self.namespace_premise,
                    )
                if receipts is not None:
                    key = python_node_source_key(item)
                    if (slot := receipts.tuples.get(key)) is not None:
                        self._source_tuple_slots[item] = slot
                    receipt = receipts.get(key)
                    if receipt is not None:
                        self._source_callable_nodes[item] = receipt
            elif isinstance(item, ast.alias):
                identifiers.add(python_import_binding(item))
            elif isinstance(item, ast.ExceptHandler) and item.name is not None:
                identifiers.add(item.name)
            elif (
                isinstance(item, (ast.MatchAs, ast.MatchStar)) and item.name is not None
            ):
                identifiers.add(item.name)
            elif isinstance(item, ast.MatchMapping) and item.rest is not None:
                identifiers.add(item.rest)
        self.reserved_python_identifiers.update(identifiers)

    def visit_Module(self, node: ast.Module) -> None:
        # Compiler diagnostics cover source before reachability pruning and
        # execute during compilation, including for uncalled function bodies.
        self._emit_finally_transfer_warnings(node)
        canonical_python_module(node)
        from molt.frontend.lowering.gpu_kernel_descriptor import body_origin_evidence

        self._gpu_body_origin_candidates = body_origin_evidence(
            self.module_name, node, self.target_python
        )
        future_annotations = self._module_has_future_annotations(node)
        syntax_error = python_scope_syntax_error(
            node,
            target_python=self.target_python,
            future_annotations=future_annotations,
        )
        if syntax_error is not None:
            raise_compatibility_error(
                self.compat,
                syntax_error.node,
                FrontendRejection(
                    Diagnostic.SYNTAX_FORM,
                    syntax_error.message,
                    syntax_error.alternative,
                ),
            )
        if self._inline_source is not None and self._inline_source[0] is not node:
            raise ValueError("inline body request belongs to a different source tree")
        selected = self._prune_native_support_module_functions(node)
        if selected is not node and self._gpu_body_origin_candidates:
            from molt.frontend.lowering.gpu_kernel_descriptor import (
                rebind_pruned_body_origins,
            )

            self._gpu_body_origin_candidates = rebind_pruned_body_origins(
                selected, self._gpu_body_origin_candidates
            )
        node = selected
        self._reserve_source_identifiers(node)
        prev_python_binding_index = self.python_binding_index
        prev_module_import_flow = self.module_import_flow
        self.python_binding_index = analyze_python_bindings(
            node,
            source_digest=python_ast_digest(node),
            policy=python_namespace_binding_policy(
                PythonBindingPolicy(
                    target_python=self.target_python,
                    class_preparation=PythonClassPreparation.MOLT_NATIVE,
                    molt_runtime_linked=True,
                    target_sys_platform=self.target_sys_platform,
                    module_name=self.module_name,
                    module_spec_name=self.module_spec_name,
                    module_is_package=self.module_is_package,
                    module_execution_kind=self.module_execution_kind,
                    declaration_only=self.module_body_selection.declaration_only,
                    own_namespace_writes=self.namespace_own_writes,
                ),
                self.binding_namespace_view or self.namespace_premise,
            ),
        )
        self.module_import_flow = self.python_binding_index.module_import_flow
        defer = self._module_can_defer_attrs(node)
        if self.module_chunking:
            defer = False
        prev_defer = self.defer_module_attrs
        prev_dirty = self.deferred_module_attrs
        prev_mutated = self.mutated_classes
        prev_declared = self.source_module_functions
        prev_declared_classes = self.module_declared_classes
        prev_stable_classes = self.stable_module_classes
        prev_reserved = self.reserved_func_symbols
        prev_defined = self.module_defined_funcs
        prev_future = self.future_annotations
        prev_annotations = self.module_annotations
        prev_annotation_items = self.module_annotation_items
        prev_annotation_ids = self.module_annotation_ids
        prev_annotation_exec_map = self.module_annotation_exec_map
        prev_annotation_exec_name = self.module_annotation_exec_name
        prev_annotation_exec_counter = self.module_annotation_exec_counter
        prev_annotation_emitted = self.module_annotation_emitted
        prev_global_mutations = self.module_global_mutations
        prev_globals_dict_escaped = self.module_globals_dict_escaped
        prev_module_chunk_globals = self.module_chunk_globals
        prev_elided_deleted_funcs = self.module_elided_deleted_funcs
        prev_pending_classes = self.class_definition_pending
        prev_class_index = self._class_index
        prev_class_exports = self._class_exports
        self.module_elided_deleted_funcs = set(
            self._module_elidable_deleted_functions(node)
        )
        self._populate_sema_state(node)
        self.stable_module_classes = self._collect_stable_module_classes(node)
        self.reserved_func_symbols = {}
        self._reserve_source_callables(node)
        self.module_defined_funcs = set()
        self.future_annotations = future_annotations
        # Class identity is decided for the whole module before any statement
        # lowers, so a repeated qualname gives every statement its own ClassId.
        self._class_index = self._build_class_definition_index(node)
        self._class_exports = self._build_class_exports()
        self.mutated_classes = self._collect_module_class_mutations(node)
        self.class_definition_pending = set(self._class_index.top_level)
        self.module_annotations = None
        self.module_annotation_items = []
        self.module_annotation_ids = {}
        self.module_annotation_exec_map = None
        self.module_annotation_exec_name = None
        self.module_annotation_exec_counter = 0
        self.module_annotation_emitted = False
        self.module_global_mutations = set()
        self.module_globals_dict_escaped = self._module_globals_dict_escapes(node)
        self.module_chunk_globals = set()
        # Establish the module frame and import metadata before materializing
        # generated annotation callables or executing any source statement.
        self._emit_module_frame_enter(node)
        if not self.future_annotations and not self.eager_annotations:
            items, id_map = self._collect_module_annotation_items(node)
            if items:
                self.module_annotation_items = items
                self.module_annotation_ids = id_map
                self.module_annotation_exec_counter = len(items)
                self._ensure_module_annotation_exec_map()
                annotate_val = self._emit_annotate_function_obj(
                    items=list(self.module_annotation_items),
                    exec_map_name=self.module_annotation_exec_name,
                    stringize=False,
                )
                self.globals["__annotate__"] = annotate_val
                self.locals["__annotate__"] = annotate_val
                self._emit_module_attr_set("__annotate__", annotate_val)
                self.module_annotation_emitted = True
        module_doc = ast.get_docstring(node, clean=False)
        module_doc_val = MoltValue(
            self.next_var(), type_hint="str" if module_doc is not None else "None"
        )
        if module_doc is None:
            self.emit(MoltOp(kind="CONST_NONE", args=[], result=module_doc_val))
        else:
            self.emit(
                MoltOp(kind="CONST_STR", args=[module_doc], result=module_doc_val)
            )
        self.globals["__doc__"] = module_doc_val
        self.locals["__doc__"] = module_doc_val
        self._emit_module_attr_set("__doc__", module_doc_val)
        if defer:
            self.defer_module_attrs = True
            self.deferred_module_attrs = set()
        # Keep bool-deprecation selection after native support pruning.
        # PEP765 is a source compiler diagnostic, never a guest operation.
        self._prescan_compile_warnings(node)
        self._emit_deferred_warnings()
        self.del_targets = self._collect_deleted_names(node.body)
        if self.module_chunking and self.module_chunk_max_ops > 0:
            wrapper_ops = self.current_ops
            wrapper_exception_label = self.function_exception_label
            wrapper_module_obj = self.module_obj
            module_param = self._module_chunk_param_value()

            def emit_wrapper(op: MoltOp) -> None:
                prev_ops = self.current_ops
                prev_label = self.function_exception_label
                prev_module_obj = self.module_obj
                self.current_ops = wrapper_ops
                self.function_exception_label = wrapper_exception_label
                self.module_obj = wrapper_module_obj
                # The chunk already recorded the exception in this module's
                # Python frame. Its caller only propagates that same error.
                with self._suppress_check_exception():
                    self.emit(op)
                self.current_ops = prev_ops
                self.function_exception_label = prev_label
                self.module_obj = prev_module_obj

            def start_chunk() -> str:
                symbol = self._new_module_chunk_symbol()
                chunk_ops = self.funcs_map[symbol]["ops"]

                self.funcs_map["molt_main"]["ops"] = chunk_ops
                self.current_ops = chunk_ops
                self.function_exception_label = self.next_label()
                self.module_obj = module_param
                self._reset_module_chunk_state()
                return symbol

            def flush_chunk(symbol: str) -> None:
                self._emit_function_exception_handler(
                    inherited_execution_context=True,
                )

                self.funcs_map["molt_main"]["ops"] = wrapper_ops
                call_out = MoltValue(self.next_var(), type_hint="Any")
                emit_wrapper(
                    MoltOp(
                        kind="CALL",
                        args=[symbol, wrapper_module_obj],
                        result=call_out,
                    )
                )

            current_chunk: str | None = None
            for stmt in node.body:
                if current_chunk is None:
                    current_chunk = start_chunk()
                elif (
                    self.module_chunk_max_ops > 0
                    and self.current_ops
                    and len(self.current_ops) + self._module_chunk_stmt_cost(stmt)
                    >= self.module_chunk_max_ops
                ):
                    flush_chunk(current_chunk)
                    current_chunk = start_chunk()
                self.visit(stmt)
                if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    self.module_defined_funcs.add(stmt.name)
                if isinstance(stmt, ast.ClassDef):
                    self.class_definition_pending.discard(
                        self._class_id_for_definition(stmt)
                    )
                if (
                    current_chunk is not None
                    and self.module_chunk_max_ops > 0
                    and len(self.current_ops) >= self.module_chunk_max_ops
                ):
                    flush_chunk(current_chunk)
                    current_chunk = None

            if current_chunk is not None:
                flush_chunk(current_chunk)

            self.funcs_map["molt_main"]["ops"] = wrapper_ops
            self.current_ops = wrapper_ops
            self.function_exception_label = wrapper_exception_label
            self.module_obj = wrapper_module_obj
        else:
            for stmt in node.body:
                self.visit(stmt)
                if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    self.module_defined_funcs.add(stmt.name)
                if isinstance(stmt, ast.ClassDef):
                    self.class_definition_pending.discard(
                        self._class_id_for_definition(stmt)
                    )
        if defer:
            self._flush_deferred_module_attrs()
        if (
            not self.future_annotations
            and not self.eager_annotations
            and self.module_annotation_items
            and not self.module_annotation_emitted
        ):
            annotate_val = self._emit_annotate_function_obj(
                items=list(self.module_annotation_items),
                exec_map_name=self.module_annotation_exec_name,
                stringize=False,
            )
            self.globals["__annotate__"] = annotate_val
            self.locals["__annotate__"] = annotate_val
            self._emit_module_attr_set("__annotate__", annotate_val)
        if self.current_func_name == "molt_main":
            self._emit_raise_if_pending()
            complete_val = MoltValue(self.next_var(), type_hint="bool")
            self.emit(MoltOp(kind="CONST_BOOL", args=[True], result=complete_val))
            self._emit_module_attr_set("__molt_module_complete__", complete_val)
            self.globals["__molt_module_complete__"] = complete_val
            self.locals["__molt_module_complete__"] = complete_val
            self._emit_module_frame_exit()
            self._emit_function_exception_handler()
        self.defer_module_attrs = prev_defer
        self.deferred_module_attrs = prev_dirty
        self.mutated_classes = prev_mutated
        self.source_module_functions = prev_declared
        self.module_declared_classes = prev_declared_classes
        self.stable_module_classes = prev_stable_classes
        self.reserved_func_symbols = prev_reserved
        self.module_defined_funcs = prev_defined
        self.class_definition_pending = prev_pending_classes
        self._class_index = prev_class_index
        self._class_exports = prev_class_exports
        self.future_annotations = prev_future
        self.module_annotations = prev_annotations
        self.module_annotation_items = prev_annotation_items
        self.module_annotation_ids = prev_annotation_ids
        self.module_annotation_exec_map = prev_annotation_exec_map
        self.module_annotation_exec_name = prev_annotation_exec_name
        self.module_annotation_exec_counter = prev_annotation_exec_counter
        self.module_annotation_emitted = prev_annotation_emitted
        self.module_global_mutations = prev_global_mutations
        self.module_globals_dict_escaped = prev_globals_dict_escaped
        self.module_chunk_globals = prev_module_chunk_globals
        self.module_elided_deleted_funcs = prev_elided_deleted_funcs
        self.python_binding_index = prev_python_binding_index
        self.module_import_flow = prev_module_import_flow
        return None

    def visit_Global(self, node: ast.Global) -> None:
        if self.current_func_name == "molt_main":
            return None
        self.global_decls.update(node.names)
        return None

    def visit_Nonlocal(self, node: ast.Nonlocal) -> None:
        if self.current_func_name == "molt_main":
            raise FrontendRejection(
                Diagnostic.SYNTAX_FORM, "nonlocal declarations at module scope"
            )
        for name in node.names:
            if name in self.global_decls:
                raise FrontendRejection(
                    Diagnostic.SYNTAX_FORM,
                    "nonlocal conflicts with global declaration",
                )
        self.nonlocal_decls.update(node.names)
        return None

    def visit_TypeAlias(self, node: ast.TypeAlias) -> None:
        if not isinstance(node.name, ast.Name):
            raise FrontendRejection(
                Diagnostic.TYPE_FORM, "Unsupported type alias target"
            )
        class_scope = self._class_ns_stack[-1] if self._class_ns_stack else None
        if class_scope is None:
            alias_val = self._emit_type_alias_value(node)
        else:
            alias_val = self._emit_type_alias_value(
                node,
                module_override=class_scope.module_name,
            )
        self.locals[node.name.id] = alias_val
        if class_scope is not None:
            self._class_ns_store(class_scope, node.name.id, alias_val)
            return None
        if self.current_func_name == "molt_main":
            self.globals[node.name.id] = alias_val
            self._emit_module_attr_set(node.name.id, alias_val)
        else:
            self._store_local_value(node.name.id, alias_val)
        return None

    def visit_Import(self, node: ast.Import) -> None:
        require_python_syntax_target(node, self.target_python)
        for alias in node.names:
            module_name = alias.name
            bind_name = python_import_binding(alias)
            if not self._imports_are_compiler_roots():
                if alias.asname:
                    bound_val = self._emit_import_alias_binding(module_name)
                else:
                    bound_val = self._emit_import_name(module_name)
            else:
                # Ensure runs a dotted row's parents first and binds each
                # child on its parent.
                module_val = self._emit_compiler_root(module_name)
                if alias.asname:
                    bound_val = module_val
                else:
                    top_name = module_name.split(".")[0]
                    bound_val = self._emit_compiler_root(top_name)
            self._publish_import_binding(bind_name, bound_val)
            self._record_import_binding_origin(bind_name, module_name)
        return None

    def visit_ImportFrom(self, node: ast.ImportFrom) -> None:
        require_python_syntax_target(node, self.target_python)
        if any(alias.name == "*" for alias in node.names) and (
            self.current_func_name != "molt_main" or self._class_ns_stack
        ):
            raise FrontendRejection(
                Diagnostic.IMPORT_RESOLUTION,
                "import * only allowed at module level",
                None,
                "from ... import *",
            )
        module_name = node.module
        transaction_name = node.module or ""
        transaction_level = node.level
        # A relative import in a function body resolves against the function's
        # globals when it runs, as CPython's IMPORT_NAME does, so it keeps the
        # runtime anchor. `binding_module` is the module the bound names come
        # from: the module that every possible anchor names, or None. It is
        # never the unanchored spelling `node.module`, which names another
        # (top-level) module.
        runtime_relative = node.level > 0 and self.current_func_name != "molt_main"
        binding_module = node.module
        if node.level:
            resolved, error_kind = self._static_relative_import_target(node)
            binding_module = resolved
            if not runtime_relative:
                if resolved is not None:
                    module_name = resolved
                    transaction_name = resolved
                    transaction_level = 0
                elif error_kind is not None:
                    self._emit_relative_import_error(error_kind)
                    return None
                else:
                    runtime_relative = True
            if runtime_relative:
                module_name = node.module or ""
        else:
            transaction_level = 0
        if module_name is None:
            raise FrontendRejection(
                Diagnostic.IMPORT_RESOLUTION,
                "relative import missing module name",
                None,
                "from . import ...",
            )
        if module_name in {"typing", "typing_extensions"}:
            # Typing names with runtime significance (TypeVar, Generic,
            # Protocol, Any, cast, etc.) must be loaded from the actual
            # typing module.  Fall through to the normal import path.
            pass
        if not runtime_relative and is_compiler_intrinsics_module(module_name):
            # _intrinsics is a synthetic runtime module whose
            # require_intrinsic/load_intrinsic calls are validated at compile
            # time and then resolved through the runtime intrinsic registry by
            # _try_lower_intrinsic_lookup_call. We skip the module load (it
            # would emit a static ImportError in AOT mode) but still record the
            # imported name so chunked stdlib modules keep the import origin
            # visible after module-state resets.
            for alias in node.names:
                if alias.name == "*":
                    continue
                bind_name = alias.asname or alias.name
                # Binding analysis obtains the same callable identity from this
                # catalog. The runtime's callable constructor owns its defaults.
                member = COMPILER_INTRINSIC_CALLABLES.get(alias.name)
                if member is None:
                    bound_val = MoltValue(self.next_var(), type_hint="None")
                    self.emit(MoltOp(kind="CONST_NONE", args=[], result=bound_val))
                else:
                    _, runtime_name = member
                    bound_val = self._emit_intrinsic_function(runtime_name)
                self._publish_import_binding(bind_name, bound_val)
                self._record_import_binding_origin(
                    bind_name, module_name, attr_name=alias.name
                )
            return None
        fromlist_names = tuple(
            python_source_field(alias, "name") for alias in node.names
        )
        if runtime_relative or not self._imports_are_compiler_roots():
            module_val = self._emit_import_name(
                transaction_name,
                fromlist_names=fromlist_names,
                from_site=node,
                level=transaction_level,
            )
        else:
            module_val = self._emit_bootstrap_from_import(
                module_name, fromlist_names, node
            )
        for alias in node.names:
            if alias.name == "*":
                if self.module_obj is None:
                    raise FrontendRejection(
                        Diagnostic.IMPORT_RESOLUTION,
                        "import * requires module scope",
                        None,
                        "module object missing",
                    )
                res = MoltValue(self.next_var(), type_hint="None")
                self.emit(
                    MoltOp(
                        kind="MODULE_IMPORT_STAR",
                        args=[module_val, self.module_obj],
                        result=res,
                    )
                )
                return None
            attr_name = alias.name
            bind_name = alias.asname or attr_name
            attr_val = self._emit_module_import_from_value(
                module_val, attr_name, module_name=binding_module
            )
            if binding_module is None:
                # Only the executing frame's package anchor names the module,
                # so the binding carries no import origin: a call through it
                # is an ordinary call on the imported value.
                self._clear_import_binding_origin(bind_name)
                self._publish_import_binding(bind_name, attr_val)
                if self._binding_targets_module_namespace(bind_name):
                    self._record_imported_app_callable(
                        bind_name,
                        module_name="." * node.level + (node.module or ""),
                        attr_name=attr_name,
                        value=attr_val,
                        relative=True,
                    )
                continue
            module_name = binding_module
            imported_child_module = f"{module_name}.{attr_name}"
            imported_child_is_module = (
                imported_child_module in self.known_modules
                or imported_child_module in self.stdlib_allowlist
            )
            known_func_hint = self._known_module_function_type_hint(
                module_name, attr_name
            )
            if known_func_hint is not None:
                attr_val.type_hint = known_func_hint
            # Only update the import-origin binding when the source module is
            # resolvable (in known_modules, stdlib_allowlist, or at least
            # importable at runtime).  This prevents a try/except ImportError
            # fallback branch from overwriting a valid binding with an
            # unresolvable module (e.g. ``from _dummy_thread import get_ident``
            # clobbering the ``_thread`` binding established in the try body).
            _mod_resolvable = (
                not self.known_modules
                or module_name in self.known_modules
                or module_name in self.stdlib_allowlist
                or self._should_attempt_runtime_module_import(module_name)
                or bind_name not in self.imported_names
            )
            if _mod_resolvable:
                if imported_child_is_module:
                    self._record_import_binding_origin(bind_name, imported_child_module)
                elif self._is_native_python_export(
                    module_name, attr_name
                ) and not self._imported_module_attr_is_stable(module_name, attr_name):
                    self._clear_import_binding_origin(bind_name)
                else:
                    self._record_import_binding_origin(
                        bind_name, module_name, attr_name=attr_name
                    )
            self._publish_import_binding(bind_name, attr_val)
            if self._binding_targets_module_namespace(bind_name):
                self._record_imported_app_callable(
                    bind_name,
                    module_name=module_name,
                    attr_name=attr_name,
                    value=attr_val,
                    relative=bool(node.level),
                )
        return None
