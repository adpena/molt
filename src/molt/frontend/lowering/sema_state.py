"""SemaStateMixin: pre-walk semantic fact population.

Move-only extraction from frontend/__init__.py. This lowering authority owns the
single pre-walk bridge from immutable ``SemaResult`` facts into the generator's
walk-time module state.
"""

from __future__ import annotations

import ast

from molt.frontend._mixin_base import GeneratorMixinBase
from molt.frontend.sema import (
    SemaResult,
    analyze_module,
)


class SemaStateMixin(GeneratorMixinBase):
    def _populate_sema_state(self, node: ast.Module) -> SemaResult:
        sema = analyze_module(node, self.module_functions.get(self.module_name))
        self._module_import_names = sema.import_names
        self._block_exec_class_nodes = sema.class_facts.block_exec_class_nodes
        self.module_const_dicts = sema.const_dicts
        self.module_declared_classes = sema.function_meta.declared_classes
        self.source_module_functions = sema.function_meta.functions
        return sema
