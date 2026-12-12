"""ImportLoweringMixin: import resolution, module load, and transaction lowering.

Move-only extraction from frontend/__init__.py. This lowering authority owns
relative import resolution, module override tracking, source/importlib import
transactions, stub import policy, module-load fallback behavior, from-import
binding, and import guards shared by statement, expression, attribute, and call
visitors.
"""

from __future__ import annotations

import ast
from typing import Sequence

from molt.compiler_analysis.python_imports import (
    DYNAMIC_RELATIVE_ANCHOR_ERRORS,
    ModuleImportContext,
    normalize_stdlib_module_name,
    resolve_relative_import,
)
from molt.frontend._types import ImportForm, MoltOp, MoltValue
from molt.frontend.lowering.op_kinds_generated import (
    SIMPLEIR_RUNTIME_PROTECTED_GATEWAY_CALLABLES,
    SIMPLEIR_RUNTIME_PROTECTED_ACQUISITION_REQUIREMENTS,
    SIMPLEIR_RUNTIME_QUALIFIED_CALLABLE_SYMBOL,
    SIMPLEIR_RUNTIME_SYMBOL_REQUIREMENTS,
)
from molt.frontend._mixin_base import GeneratorMixinBase
from molt._intrinsic_symbols import RUNTIME_ROOTS


def _with_packages(names: Sequence[str]) -> frozenset[str]:
    return frozenset(
        ".".join(name.split(".")[:depth])
        for name in names
        for depth in range(1, name.count(".") + 2)
    )


# Module bodies whose imports lower to compiler roots (M9): `builtins` and the
# runtime roots with the packages that hold them.
_COMPILER_ROOT_BODIES: frozenset[str] = _with_packages(("builtins", *RUNTIME_ROOTS))

_NON_MODULE_PROVENANCE = "<non-module>"

# Anchor errors that only the executing frame can settle: the runtime import
# protocol raises or resolves them with CPython's own messages and warnings.
_RUNTIME_RELATIVE_IMPORT_ERRORS = frozenset(
    {
        *DYNAMIC_RELATIVE_ANCHOR_ERRORS,
        "invalid_package",
        "invalid_spec",
        "missing_name",
        "invalid_name",
    }
)


class ImportLoweringMixin(GeneratorMixinBase):
    def _module_import_contexts(self, node: ast.AST) -> tuple[ModuleImportContext, ...]:
        base = ModuleImportContext(
            module_name=self.module_name,
            is_package=self.module_is_package,
            state=self.module_import_state,
            spec_name=self.module_spec_name,
            target_python=self.target_python,
            execution_kind=self.module_execution_kind,
        )
        if self.module_import_flow is None:
            return (base,)
        return tuple(
            base.with_state(state) for state in self.module_import_flow.states_for(node)
        )

    def _static_relative_import_target(
        self, node: ast.ImportFrom
    ) -> tuple[str | None, str | None]:
        """Resolve a relative import against every possible package anchor.

        Returns ``(module, None)`` when every anchor names the same module
        without a runtime-only step, ``(None, error)`` when every anchor fails
        with one relative-import error that lowering may raise directly, and
        ``(None, None)`` when only the anchor at run time decides.
        """
        resolutions = tuple(
            resolve_relative_import(node.module, node.level, context)
            for context in self._module_import_contexts(node)
        )
        resolved_modules = {
            resolution.module
            for resolution in resolutions
            if resolution.module is not None and not resolution.requires_runtime
        }
        error_kinds = {resolution.error for resolution in resolutions}
        if (
            any(resolution.requires_runtime for resolution in resolutions)
            or len(resolved_modules) != 1
            or not error_kinds.isdisjoint(_RUNTIME_RELATIVE_IMPORT_ERRORS)
        ):
            return None, None
        if error_kinds == {None}:
            return next(iter(resolved_modules)), None
        if len(error_kinds) == 1:
            return None, next(iter(error_kinds))
        return None, None

    def _emit_relative_import_error(self, kind: str | None) -> None:
        if kind == "beyond_top":
            message = "attempted relative import beyond top-level package"
        else:
            message = "attempted relative import with no known parent package"
        exc_val = self._emit_exception_new("ImportError", message)
        self._emit_raise(exc_val, origin=True)

    def _is_known_project_module(self, module_name: str | None) -> bool:
        """Return True only when *module_name* was discovered in the graph.

        Project/external module authority is exact: a discovered package does
        not authorize arbitrary children. Child modules must be present in the
        module graph with their own exact path/case proof.
        """
        if not module_name or not self.known_modules:
            return False
        return module_name in self.known_modules

    def _is_linkable_module_function_symbol(
        self, module_name: str | None, func_id: str
    ) -> bool:
        """Return whether a direct ``module__function`` symbol can be emitted.

        A compiled module and a source-declared function are both required.
        Import visibility, public API spellings and runtime-published callables
        do not establish a Python code symbol. The live callable remains the
        binding/dispatch authority even when its code address is known.
        """
        if not module_name:
            return False
        normalized = normalize_stdlib_module_name(module_name) or module_name
        if self._is_native_python_export(normalized, func_id):
            return False
        return (
            normalized == self.module_name or normalized in self.direct_call_modules
        ) and self._module_function_declaration(normalized, func_id) is not None

    def _imported_module_binding_target(self, binding_name: str) -> str | None:
        if self._local_name_shadows_import_binding(binding_name):
            return None
        module_name = self.imported_modules.get(binding_name)
        if (
            module_name is None
            and binding_name not in self.free_vars
            and binding_name not in self.nonlocal_decls
        ):
            module_name = self.global_imported_modules.get(binding_name)
        return module_name

    def _set_imported_module_binding(
        self,
        binding_name: str,
        module_name: str | None,
        provenance: frozenset[str] | None = None,
    ) -> None:
        """Set one lexical module binding through the shared provenance authority."""
        self.imported_modules.pop(binding_name, None)
        self.local_imported_modules.discard(binding_name)
        if module_name is not None:
            self.imported_modules[binding_name] = module_name
            if not self._binding_targets_module_namespace(binding_name):
                self.local_imported_modules.add(binding_name)
        self.imported_module_provenance[binding_name] = (
            provenance
            if provenance is not None
            else frozenset(
                (module_name,) if module_name is not None else (_NON_MODULE_PROVENANCE,)
            )
        )
        self._record_module_provenance_flow_state()

    def _clear_imported_module_binding(self, binding_name: str) -> None:
        self._set_imported_module_binding(binding_name, None)

    def _clear_import_binding_origin(self, name: str) -> None:
        """Rebinding clears the current frame, never a deferred outer frame."""
        self.imported_names.pop(name, None)
        self.imported_attr_names.pop(name, None)
        self.local_imported_names.discard(name)
        self._clear_imported_module_binding(name)
        if self.current_func_name == "molt_main":
            self.global_imported_names.pop(name, None)
            self.global_imported_attr_names.pop(name, None)
            self.global_imported_modules.pop(name, None)
            self.global_imported_module_provenance.pop(name, None)

    def _record_import_binding_origin(
        self, name: str, module_name: str, *, attr_name: str | None = None
    ) -> None:
        """Keep lexical and module import projections aligned with storage ownership."""
        self.imported_names.pop(name, None)
        self.imported_attr_names.pop(name, None)
        self.local_imported_names.discard(name)
        module_owned = self._binding_targets_module_namespace(name)
        if attr_name is None:
            self._set_imported_module_binding(name, module_name)
        else:
            self.imported_names[name] = module_name
            self.imported_attr_names[name] = attr_name
            self._clear_imported_module_binding(name)
            if not module_owned:
                self.local_imported_names.add(name)
        if not module_owned or self.current_func_name != "molt_main":
            return
        self.global_imported_modules.pop(name, None)
        self.global_imported_module_provenance.pop(name, None)
        self.global_imported_names.pop(name, None)
        self.global_imported_attr_names.pop(name, None)
        if attr_name is None:
            self.global_imported_modules[name] = module_name
            self.global_imported_module_provenance[name] = frozenset((module_name,))
        else:
            self.global_imported_names[name] = module_name
            self.global_imported_attr_names[name] = attr_name

    def _imported_module_alias_target(self, value: ast.AST | None) -> str | None:
        """Resolve exact module identity for an ordinary alias assignment.

        Import provenance is a binding fact, not syntax limited to ``import``.
        Chained aliases therefore enter the same lexical maps as direct import
        bindings; later rebinding removes them through the ordinary assignment
        authority.
        """
        provenance = self._imported_module_alias_provenance(value)
        modules = provenance - {_NON_MODULE_PROVENANCE}
        if len(modules) == 1 and _NON_MODULE_PROVENANCE not in provenance:
            return next(iter(modules))
        return None

    def _imported_module_alias_provenance(
        self, value: ast.AST | None
    ) -> frozenset[str]:
        """Return every module identity an expression may yield unchanged.

        Python conditionals, boolean expressions, and assignment expressions
        return one of their operand values. Treating every non-``Name`` syntax
        as non-module loses exactly the may-provenance needed for target
        admission (for example ``sys if flag else other``). This authority is
        deliberately about value-preserving expression families; arithmetic,
        calls, containers, and attribute access create a different value and
        therefore contribute only the non-module state.
        """

        if isinstance(value, ast.Name):
            provenance = self.imported_module_provenance.get(value.id)
            if provenance is not None:
                return provenance
            target = self._imported_module_binding_target(value.id)
            return (
                frozenset((target,))
                if target is not None
                else frozenset((_NON_MODULE_PROVENANCE,))
            )
        if isinstance(value, ast.IfExp):
            return frozenset().union(
                self._imported_module_alias_provenance(value.body),
                self._imported_module_alias_provenance(value.orelse),
            )
        if isinstance(value, ast.BoolOp):
            return frozenset().union(
                *(
                    self._imported_module_alias_provenance(operand)
                    for operand in value.values
                )
            )
        if isinstance(value, ast.NamedExpr):
            return self._imported_module_alias_provenance(value.value)
        return frozenset((_NON_MODULE_PROVENANCE,))

    @staticmethod
    def _join_imported_module_provenance(
        *states: dict[str, frozenset[str]],
    ) -> dict[str, frozenset[str]]:
        names = set().union(*(state.keys() for state in states))
        return {
            name: frozenset().union(
                *(
                    state.get(name, frozenset((_NON_MODULE_PROVENANCE,)))
                    for state in states
                )
            )
            for name in names
        }

    def _runtime_qualified_callable_provenance_for_binding(
        self, binding_name: str | None, attr_name: str
    ) -> tuple[str | None, int]:
        if binding_name is None:
            return None, 0
        modules = self.imported_module_provenance.get(binding_name)
        if modules is None:
            exact = self._imported_module_binding_target(binding_name)
            modules = frozenset((exact,)) if exact is not None else frozenset()
        protected_modules = {
            module
            for module in modules
            if module != _NON_MODULE_PROVENANCE
            and self._runtime_qualified_callable_requirement(module, attr_name)
            != (None, 0)
        }
        symbols = {
            symbol
            for module in protected_modules
            if (symbol := self._runtime_qualified_callable_symbol(module, attr_name))
            is not None
        }
        if not protected_modules:
            return None, 0
        if (
            len(symbols) == 1
            and len(protected_modules) == len(modules)
            and _NON_MODULE_PROVENANCE not in modules
            and all(
                self._runtime_qualified_callable_requirement(module, attr_name)[1] == 0
                for module in modules
            )
        ):
            return next(iter(symbols)), 0
        requirements = 0
        for module in protected_modules:
            requirements |= self._runtime_qualified_callable_requirement_bits(
                module, attr_name
            )
        return None, requirements

    def _begin_module_provenance_flow(
        self, *, record_exception_prefixes: bool
    ) -> list[dict[str, frozenset[str]]]:
        paths = [dict(self.imported_module_provenance)]
        self._module_provenance_flow_stack.append((paths, record_exception_prefixes))
        return paths

    def _record_module_provenance_flow_state(self) -> None:
        state = dict(self.imported_module_provenance)
        for paths, record_exception_prefixes in self._module_provenance_flow_stack:
            if record_exception_prefixes:
                paths.append(state)

    def _finish_module_provenance_flow(
        self,
        paths: list[dict[str, frozenset[str]]],
        *,
        normal_paths: Sequence[dict[str, frozenset[str]]] = (),
    ) -> None:
        active_paths, _ = self._module_provenance_flow_stack.pop()
        if active_paths is not paths:
            raise AssertionError("module provenance flow scopes must be LIFO")
        candidates = list(normal_paths)
        if not candidates:
            candidates.extend(paths)
            candidates.append(dict(self.imported_module_provenance))
        self.imported_module_provenance = self._join_imported_module_provenance(
            *candidates
        )

    def _runtime_qualified_callable_symbol(
        self, module_name: str | None, attr_name: str
    ) -> str | None:
        normalized = normalize_stdlib_module_name(module_name) or module_name
        if normalized is None:
            return None
        return SIMPLEIR_RUNTIME_QUALIFIED_CALLABLE_SYMBOL.get(
            f"{normalized}.{attr_name}"
        )

    def _runtime_qualified_callable_requirement(
        self, module_name: str | None, attr_name: str
    ) -> tuple[str | None, int]:
        normalized = normalize_stdlib_module_name(module_name) or module_name
        if normalized is None:
            return None, 0
        qualified = f"{normalized}.{attr_name}"
        symbol = SIMPLEIR_RUNTIME_QUALIFIED_CALLABLE_SYMBOL.get(qualified)
        if symbol is not None:
            return symbol, 0
        if qualified in SIMPLEIR_RUNTIME_PROTECTED_GATEWAY_CALLABLES:
            return None, SIMPLEIR_RUNTIME_PROTECTED_ACQUISITION_REQUIREMENTS
        return None, 0

    def _runtime_qualified_callable_metadata(
        self, module_name: str | None, attr_name: str
    ) -> dict[str, object] | None:
        symbol, requirement_bits = self._runtime_qualified_callable_requirement(
            module_name, attr_name
        )
        if symbol is not None:
            return {"runtime_symbol": symbol}
        if requirement_bits:
            return {"runtime_requirement_bits": requirement_bits}
        return None

    def _runtime_qualified_callable_requirement_bits(
        self, module_name: str | None, attr_name: str
    ) -> int:
        """Project possible callable provenance without claiming exact identity."""
        symbol, bits = self._runtime_qualified_callable_requirement(
            module_name, attr_name
        )
        if symbol is not None:
            bits |= SIMPLEIR_RUNTIME_SYMBOL_REQUIREMENTS[symbol]
        return bits

    def _should_attempt_runtime_module_import(self, module_name: str) -> bool:
        if module_name in self.known_modules:
            return True
        if module_name in self.stdlib_allowlist:
            return True
        normalized_name = normalize_stdlib_module_name(module_name)
        if normalized_name and (
            normalized_name in self.stdlib_allowlist
            or normalized_name in self.known_modules
        ):
            return True
        if "." not in module_name:
            return False
        top_level = module_name.split(".", 1)[0]
        if top_level in self.stdlib_allowlist:
            return True
        normalized_top = normalize_stdlib_module_name(top_level)
        return bool(normalized_top and normalized_top in self.stdlib_allowlist)

    def _emit_import_fromlist(
        self, names: Sequence[str], site: ast.ImportFrom | None
    ) -> MoltValue:
        if (shared := self._source_tuple(site)) is not None:
            return shared
        items: list[MoltValue] = []
        for name in names:
            item = MoltValue(self.next_var(), type_hint="str")
            self.emit(MoltOp(kind="CONST_STR", args=[name], result=item))
            items.append(item)
        value = MoltValue(self.next_var(), type_hint="tuple")
        self.emit(MoltOp(kind="TUPLE_NEW", args=items, result=value))
        return value

    def _emit_bootstrap_from_import(
        self, module_name: str, fromlist_names: Sequence[str], from_site: ast.ImportFrom
    ) -> MoltValue:
        module = self._emit_compiler_root(module_name)
        name = MoltValue(self.next_var(), type_hint="str")
        self.emit(MoltOp(kind="CONST_STR", args=[module_name], result=name))
        fromlist = self._emit_import_fromlist(fromlist_names, from_site)
        # Preparation is one stage for the entire fromlist. Every IMPORT_FROM
        # binding follows it, including when an earlier child loads a later one.
        self._emit_intrinsic_call(
            "molt_importlib_prepare_fromlist",
            [name, module, fromlist],
            type_hint="None",
        )
        return module

    def _emit_import_name(
        self,
        module_name: str,
        *,
        fromlist_names: Sequence[str] = (),
        from_site: ast.ImportFrom | None = None,
        level: int = 0,
        form: ImportForm = "dunder",
    ) -> MoltValue:
        """Emit one typed import (``IMPORT_NAME``, bedrock §13 D2, IC3).

        ``dunder`` is ``__import__(name, globals, None, fromlist, level)``;
        ``module`` is ``importlib.import_module(name)`` (the leaf); ``root`` is
        a compiler root (M9): the row's module by ``molt_module_ensure``,
        never the public finders. The operands are exactly the protocol
        call's, so backend_ir lowers a site that keeps the protocol by
        renaming the op, and a site whose rows are all Fixed to
        ``module_import_closed``; the per-module frontend cache cannot know
        whole-program Fixed status, so it never chooses.
        """
        name_val = MoltValue(self.next_var(), type_hint="str")
        self.emit(MoltOp(kind="CONST_STR", args=[module_name], result=name_val))
        args: list[MoltValue]
        if form == "dunder":
            if level > 0:
                globals_val = self._emit_globals_dict()
            else:
                globals_val = MoltValue(self.next_var(), type_hint="None")
                self.emit(MoltOp(kind="CONST_NONE", args=[], result=globals_val))
            locals_val = MoltValue(self.next_var(), type_hint="None")
            self.emit(MoltOp(kind="CONST_NONE", args=[], result=locals_val))
            # IMPORT_NAME passes None to a replacement __import__ when the
            # statement has no fromlist. A nonempty fromlist is a tuple.
            fromlist_val = (
                self._emit_import_fromlist(fromlist_names, from_site)
                if fromlist_names
                else self._emit_const_value(None)
            )
            level_val = MoltValue(self.next_var(), type_hint="int")
            self.emit(MoltOp(kind="CONST", args=[level], result=level_val))
            args = [name_val, globals_val, locals_val, fromlist_val, level_val]
        else:
            package_val = MoltValue(self.next_var(), type_hint="None")
            self.emit(MoltOp(kind="CONST_NONE", args=[], result=package_val))
            args = [name_val, package_val]
        result = MoltValue(self.next_var(), type_hint="module")
        self.emit(
            MoltOp(
                kind="IMPORT_NAME",
                args=args,
                result=result,
                metadata={
                    "module": module_name,
                    "fromlist": tuple(fromlist_names),
                    "level": level,
                    "import_form": form,
                },
            )
        )
        return result

    def _emit_compiler_root(self, module_name: str) -> MoltValue:
        """The module a compiler-made reference names (M9): ``root`` form."""
        return self._emit_import_name(module_name, form="root")

    def _emit_import_alias_binding(self, module_name: str) -> MoltValue:
        bound_val = self._emit_import_name(module_name)
        for attr_name in module_name.split(".")[1:]:
            bound_val = self._emit_module_import_from_value(bound_val, attr_name)
        return bound_val

    def _emit_module_import_from_value(
        self,
        module_val: MoltValue,
        attr_name: str,
        *,
        module_name: str | None = None,
    ) -> MoltValue:
        attr_val = MoltValue(self.next_var(), type_hint="Any")
        attr_name_val = MoltValue(self.next_var(), type_hint="str")
        self.emit(MoltOp(kind="CONST_STR", args=[attr_name], result=attr_name_val))
        # `from MODULE import name` has CPython IMPORT_FROM semantics: a
        # missing attribute raises ImportError ("cannot import name ...") after
        # a sys.modules submodule fallback, NOT the AttributeError that a plain
        # `MODULE.name` (MODULE_GET_ATTR) read raises.
        metadata = self._runtime_qualified_callable_metadata(module_name, attr_name)
        self.emit(
            MoltOp(
                kind="MODULE_IMPORT_FROM",
                args=[module_val, attr_name_val],
                result=attr_val,
                metadata=metadata,
            )
        )
        return attr_val

    def _imports_are_compiler_roots(self) -> bool:
        """Whether this body's import statements are compiler roots: the
        body of a runtime root, or of a package that holds one, runs when the
        runtime ensures the root without the finders (bedrock §13 D6), and
        `_warnings` runs while the finders report an empty `sys.meta_path`;
        `builtins` runs before any finder exists. Python functions defined
        there still perform public imports."""
        bootstrap_body = self._is_module_entry() or (
            self.current_func_name in self.module_chunk_symbols
        )
        return (
            bootstrap_body
            and self.module_source_role == "stdlib"
            and self.module_name in _COMPILER_ROOT_BODIES
        )
