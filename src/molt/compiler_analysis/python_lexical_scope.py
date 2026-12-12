"""Lexical definition regions shared by binding and frontend projections.

Defaults belong to the enclosing scope even for generic functions. Definition
bodies and annotations have separate lexical custody. Consumers choose lexical
declarations, immediate name operations, or transitive closure dependencies;
the target Python policy is supplied explicitly, never inferred from the host.
"""

from __future__ import annotations

import ast
from molt.python_private_names import python_import_binding
from collections.abc import Callable, Iterable, Sequence
from dataclasses import dataclass
from threading import RLock
from typing import TYPE_CHECKING, Literal, TypeAlias

from molt.compiler_analysis.python_source_keys import (
    PythonSourceKey,
    python_node_source_key,
    python_pattern_capture_names,
)
from molt.compiler_analysis.python_syntax import (
    PYTHON_SYNTAX_NODE_TYPES,
    require_python_syntax_target,
)
from molt.compiler_analysis.python_identity_catalog_generated import (
    ContextExecutionPhase,
)
from molt.compiler_analysis.static_truth import (
    ExpressionResultLookup,
    static_if_live_branch,
    static_test_truthiness,
    statically_executed_boolop_values,
)

if TYPE_CHECKING:
    from molt.compiler_analysis.python_parameter_classes import ParameterLiteralPlan


LexicalDefinitionNode: TypeAlias = (
    ast.FunctionDef
    | ast.AsyncFunctionDef
    | ast.Lambda
    | ast.ClassDef
    | ast.TypeAlias
    | ast.ListComp
    | ast.SetComp
    | ast.DictComp
    | ast.GeneratorExp
)


@dataclass(frozen=True, slots=True)
class DefinitionLexicalRegions:
    enclosing: tuple[ast.expr, ...]
    annotations: tuple[ast.expr, ...]
    body: tuple[ast.AST, ...]
    kind: Literal["function", "class", "annotation", "comprehension"]
    parameters: tuple[str, ...]
    type_parameters: frozenset[str]


def function_parameter_names(arguments: ast.arguments) -> tuple[str, ...]:
    return tuple(argument.arg for argument in function_parameter_nodes(arguments))


def function_parameter_nodes(arguments: ast.arguments) -> tuple[ast.arg, ...]:
    return (
        *arguments.posonlyargs,
        *arguments.args,
        *arguments.kwonlyargs,
        *((arguments.vararg,) if arguments.vararg is not None else ()),
        *((arguments.kwarg,) if arguments.kwarg is not None else ()),
    )


def function_annotation_expressions(
    node: ast.FunctionDef | ast.AsyncFunctionDef,
) -> tuple[ast.expr, ...]:
    return (
        *(
            argument.annotation
            for argument in (
                *node.args.posonlyargs,
                *node.args.args,
                *((node.args.vararg,) if node.args.vararg is not None else ()),
                *node.args.kwonlyargs,
                *((node.args.kwarg,) if node.args.kwarg is not None else ()),
            )
            if argument.annotation is not None
        ),
        *((node.returns,) if node.returns is not None else ()),
    )


def type_parameter_expressions(parameters: Sequence[ast.AST]) -> tuple[ast.expr, ...]:
    return tuple(
        expression
        for parameter in parameters
        for attribute in ("bound", "default_value")
        if isinstance((expression := getattr(parameter, attribute, None)), ast.expr)
    )


def definition_lexical_regions(
    node: LexicalDefinitionNode,
    *,
    eager_annotations: bool,
    future_annotations: bool = False,
) -> DefinitionLexicalRegions:
    """Partition one definition without descending into any child definition."""
    if isinstance(node, (ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)):
        expressions: list[ast.expr] = []
        for index, generator in enumerate(node.generators):
            if index:
                expressions.append(generator.iter)
            expressions.append(generator.target)
            expressions.extend(generator.ifs)
        if isinstance(node, ast.DictComp):
            expressions.extend((node.key, node.value))
        else:
            expressions.append(node.elt)
        parameters = tuple(
            sorted(
                {
                    child.id
                    for generator in node.generators
                    for child in ast.walk(generator.target)
                    if isinstance(child, ast.Name) and isinstance(child.ctx, ast.Store)
                }
            )
        )
        return DefinitionLexicalRegions(
            (node.generators[0].iter,),
            (),
            tuple(expressions),
            "comprehension",
            parameters,
            frozenset(),
        )
    type_params = tuple(getattr(node, "type_params", ()))
    parameter_names = frozenset(parameter.name for parameter in type_params)
    annotations = list(type_parameter_expressions(type_params))
    enclosing: list[ast.expr] = []
    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
        enclosing.extend(node.decorator_list)
    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)):
        enclosing.extend(node.args.defaults)
        enclosing.extend(value for value in node.args.kw_defaults if value is not None)
        if not isinstance(node, ast.Lambda) and not future_annotations:
            destination = (
                enclosing if eager_annotations and not type_params else annotations
            )
            destination.extend(function_annotation_expressions(node))
        body = (node.body,) if isinstance(node, ast.Lambda) else tuple(node.body)
        kind: Literal["function", "class", "annotation", "comprehension"] = "function"
        parameters = function_parameter_names(node.args)
    elif isinstance(node, ast.ClassDef):
        destination = annotations if type_params else enclosing
        destination.extend(node.bases)
        destination.extend(keyword.value for keyword in node.keywords)
        body = tuple(node.body)
        kind, parameters = "class", ()
    else:
        assert isinstance(node, ast.TypeAlias)
        annotations.append(node.value)
        body = ()
        kind, parameters = "annotation", ()
    return DefinitionLexicalRegions(
        tuple(enclosing), tuple(annotations), body, kind, parameters, parameter_names
    )


def module_annotation_execution(
    tree: ast.Module, *, target_python: tuple[int, int]
) -> tuple[bool, bool]:
    """Return the existing future-stringization and eager-execution policies."""
    future = any(
        isinstance(node, ast.ImportFrom)
        and node.module == "__future__"
        and any(alias.name == "annotations" for alias in node.names)
        for node in tree.body
    )
    return future, target_python < (3, 14) and not future


def definition_evaluation_regions(
    node: LexicalDefinitionNode, *, eager_annotations: bool, future_annotations: bool
) -> tuple[tuple[ast.AST, ...], tuple[ast.AST, ...]]:
    """Project lexical regions into immediate and deferred evaluation roots.

    The second result contains executable deferred roots, not stringized
    annotations. Both consumers retain the same generic-definition rules.
    """
    regions = definition_lexical_regions(
        node, eager_annotations=eager_annotations, future_annotations=future_annotations
    )
    immediate: tuple[ast.AST, ...] = regions.enclosing
    if isinstance(node, ast.ClassDef):
        # Bases execute in the type-parameter scope; bounds/defaults stay lazy.
        if regions.type_parameters:
            immediate += (*node.bases, *(k.value for k in node.keywords))
        immediate += regions.body
    elif (
        isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
        and regions.type_parameters
        and eager_annotations
    ):
        immediate += function_annotation_expressions(node)
    elif isinstance(node, (ast.ListComp, ast.SetComp, ast.DictComp)):
        immediate += regions.body
    immediate_set = set(immediate)
    deferred = tuple(
        child
        for child in (*regions.annotations, *regions.body)
        if child not in immediate_set
    )
    return immediate, deferred


@dataclass(frozen=True, slots=True)
class PythonExecutionRegion:
    node: ast.AST
    owner: PythonSourceKey | None
    phase: Literal["evaluate", ContextExecutionPhase]


_ExecutionTraversalStep: TypeAlias = tuple[
    ast.AST,
    PythonSourceKey | None,
    Literal["module", "class", "function"],
    Literal["evaluate", ContextExecutionPhase],
]


def python_execution_regions(
    tree: ast.Module,
    *,
    target_python: tuple[int, int],
    fact_result: ExpressionResultLookup | None = None,
    include_deferred: bool = False,
    source_owner: PythonSourceKey | None = None,
    body: Sequence[ast.AST] | None = None,
) -> tuple[PythonExecutionRegion, ...]:
    """One execution-phase traversal shared by source imports and eager facts.

    Definitions retain separate source owners for deferred execution. Context
    protocols are explicit phases in evaluation order, including target unpack
    before assignment-target evaluation and exits in reverse entry order.
    """
    future, eager_annotations = module_annotation_execution(
        tree, target_python=target_python
    )
    roots = tuple(tree.body) if body is None else tuple(body)
    scope: Literal["module", "class", "function"] = (
        "module" if source_owner is None else "function"
    )
    pending: list[_ExecutionTraversalStep] = [
        (node, source_owner, scope, "evaluate") for node in reversed(roots)
    ]
    scheduled: list[_ExecutionTraversalStep]
    nodes = []
    while pending:
        node, owner, scope, phase = pending.pop()
        nodes.append(PythonExecutionRegion(node, owner, phase))
        if phase != "evaluate":
            continue
        if isinstance(
            node,
            (
                ast.FunctionDef,
                ast.AsyncFunctionDef,
                ast.Lambda,
                ast.ClassDef,
                ast.TypeAlias,
                ast.ListComp,
                ast.SetComp,
                ast.DictComp,
                ast.GeneratorExp,
            ),
        ):
            immediate, deferred = definition_evaluation_regions(
                node, eager_annotations=eager_annotations, future_annotations=future
            )
            lexical = definition_lexical_regions(
                node, eager_annotations=eager_annotations, future_annotations=future
            )
            body_nodes = set(lexical.body)
            scheduled = [
                (
                    child,
                    owner,
                    "class"
                    if isinstance(node, ast.ClassDef) and child in body_nodes
                    else scope,
                    "evaluate",
                )
                for child in immediate
            ]
            if include_deferred:
                scheduled.extend(
                    (
                        child,
                        python_node_source_key(node)
                        if child in body_nodes or isinstance(node, ast.TypeAlias)
                        else python_node_source_key(child),
                        "function",
                        "evaluate",
                    )
                    for child in deferred
                )
            pending.extend(reversed(scheduled))
            continue
        elif isinstance(node, ast.If):
            live = static_if_live_branch(node, fact_result=fact_result)
            children = (
                node.test,
                *(live if live is not None else (*node.body, *node.orelse)),
            )
        elif isinstance(node, ast.IfExp):
            truth = static_test_truthiness(node.test, fact_result=fact_result)
            children = (
                node.test,
                *(
                    (node.body,)
                    if truth is True
                    else (node.orelse,)
                    if truth is False
                    else (node.body, node.orelse)
                ),
            )
        elif isinstance(node, ast.While):
            truth = static_test_truthiness(node.test, fact_result=fact_result)
            children = (node.test, *(() if truth is False else node.body), *node.orelse)
        elif isinstance(node, ast.BoolOp):
            children = statically_executed_boolop_values(node, fact_result=fact_result)
        elif isinstance(node, ast.AnnAssign):
            children = (
                (node.target,) if node.value is None else (node.value, node.target)
            )
            if scope in {"module", "class"} and not future:
                if eager_annotations:
                    children += (node.annotation,)
                elif include_deferred:
                    pending.append(
                        (
                            node.annotation,
                            python_node_source_key(node.annotation),
                            "function",
                            "evaluate",
                        )
                    )
        elif isinstance(node, (ast.Assign, ast.NamedExpr)):
            children = (
                node.value,
                *(node.targets if isinstance(node, ast.Assign) else (node.target,)),
            )
        elif isinstance(node, (ast.With, ast.AsyncWith)):
            enter_phase: ContextExecutionPhase
            exit_phase: ContextExecutionPhase
            unpack_phase: ContextExecutionPhase
            if isinstance(node, ast.AsyncWith):
                enter_phase, exit_phase, unpack_phase = (
                    "async_context_enter",
                    "async_context_exit",
                    "async_context_unpack",
                )
            else:
                enter_phase, exit_phase, unpack_phase = (
                    "context_enter",
                    "context_exit",
                    "context_unpack",
                )
            scheduled = []
            for item in node.items:
                scheduled.append((item.context_expr, owner, scope, "evaluate"))
                scheduled.append((item.context_expr, owner, scope, enter_phase))
                if item.optional_vars is not None:
                    if isinstance(item.optional_vars, (ast.Tuple, ast.List)):
                        scheduled.append(
                            (item.context_expr, owner, scope, unpack_phase)
                        )
                    scheduled.append((item.optional_vars, owner, scope, "evaluate"))
            scheduled.extend((child, owner, scope, "evaluate") for child in node.body)
            for item in reversed(node.items):
                scheduled.append((item.context_expr, owner, scope, exit_phase))
            pending.extend(reversed(scheduled))
            continue
        else:
            children = tuple(ast.iter_child_nodes(node))
        pending.extend(
            (child, owner, scope, "evaluate") for child in reversed(children)
        )
    return tuple(nodes)


def python_eager_nodes(
    tree: ast.Module,
    *,
    target_python: tuple[int, int],
    fact_result: ExpressionResultLookup | None = None,
) -> tuple[ast.AST, ...]:
    return tuple(
        region.node
        for region in python_execution_regions(
            tree, target_python=target_python, fact_result=fact_result
        )
        if region.phase == "evaluate"
    )


class PythonLexicalScopeVisitor(ast.NodeVisitor):
    """Visit enclosing lexical regions; never cross a definition body.

    Variable annotations participate in eager lexical declarations even inside
    functions, where their expressions are not executed. Runtime projections
    disable that visit explicitly for function-local annotations.
    """

    def __init__(
        self,
        *,
        eager_annotations: bool,
        variable_annotations: bool | None = None,
    ) -> None:
        self.eager_annotations = eager_annotations
        self.variable_annotations = (
            eager_annotations if variable_annotations is None else variable_annotations
        )
        self._scheduled_conditional: tuple[ast.If, list[ast.AST]] | None = None

    def conditional_children(self, node: ast.If) -> Sequence[ast.AST]:
        """Ordered lexical children; projections may select a static branch.

        Selection belongs here, not in a recursive visit_If override. Lexical
        declarations visit both arms, including statically unreachable bindings.
        """
        return (node.test, *node.body, *node.orelse)

    def visit_If(self, node: ast.If) -> None:
        scheduled = self._scheduled_conditional
        if scheduled is not None and scheduled[0] is node:
            scheduled[1].extend(self.conditional_children(node))
            return

        # Suspend only direct conditional expansion, never arbitrary visit calls:
        # definition/annotation/comprehension visitors must finish their child
        # traversal before restoring lexical state. Every nested If still enters
        # self.visit exactly once, retaining consumer counters and stop policies.
        pending = [iter(self.conditional_children(node))]
        while pending:
            child = next(pending[-1], None)
            if child is None:
                pending.pop()
                continue
            if not isinstance(child, ast.If):
                self.visit(child)
                continue
            children: list[ast.AST] = []
            previous = self._scheduled_conditional
            self._scheduled_conditional = (child, children)
            try:
                self.visit(child)
            finally:
                self._scheduled_conditional = previous
            pending.append(iter(children))

    def _visit_definition_header(
        self,
        node: LexicalDefinitionNode,
    ) -> None:
        regions = definition_lexical_regions(
            node, eager_annotations=self.eager_annotations
        )
        for expression in regions.enclosing:
            self.visit(expression)

    def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
        self._visit_definition_header(node)

    def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
        self._visit_definition_header(node)

    def visit_Lambda(self, node: ast.Lambda) -> None:
        self._visit_definition_header(node)

    def visit_ClassDef(self, node: ast.ClassDef) -> None:
        self._visit_definition_header(node)

    def visit_TypeAlias(self, node: ast.TypeAlias) -> None:
        self._visit_definition_header(node)

    def visit_AnnAssign(self, node: ast.AnnAssign) -> None:
        self.visit(node.target)
        if node.value is not None:
            self.visit(node.value)
        if self.variable_annotations:
            self.visit(node.annotation)


def class_body_functions(
    node: ast.ClassDef,
) -> tuple[ast.FunctionDef | ast.AsyncFunctionDef, ...]:
    """Method definitions in source order, across blocks but not child scopes."""
    functions: list[ast.FunctionDef | ast.AsyncFunctionDef] = []

    class Collector(PythonLexicalScopeVisitor):
        def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
            functions.append(node)

        def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
            functions.append(node)

        def visit_ClassDef(self, node: ast.ClassDef) -> None:
            return

    collector = Collector(eager_annotations=False)
    for statement in node.body:
        collector.visit(statement)
    return tuple(functions)


@dataclass(frozen=True, slots=True)
class PythonScopeSyntaxError:
    node: ast.AST
    message: str
    alternative: str


@dataclass(frozen=True, slots=True)
class _SyntaxBindingScope:
    kind: Literal["function", "class", "annotation", "comprehension", "type_parameters"]
    declarations: PythonScopeDeclarations


def python_scope_syntax_error(
    node: ast.Module, *, target_python: tuple[int, int], future_annotations: bool
) -> PythonScopeSyntaxError | None:
    """Validate lexical syntax before reachability or execution pruning.

    CPython 3.12 forbids nested code in class-visible annotation scopes. All
    supported targets forbid nonlocal rebinding of a type-parameter binding.
    Ordinary declarations, including class shadows, change that classification
    for descendants; a same-spelled name alone does not identify its owner.
    """
    eager_annotations = target_python < (3, 14) and not future_annotations
    authority = PythonDependencyAuthority(
        eager_annotations=eager_annotations, future_annotations=future_annotations
    )

    class Validator(PythonLexicalScopeVisitor):
        def __init__(self) -> None:
            super().__init__(eager_annotations=eager_annotations)
            self.class_visible = False
            self.annotation_scope = False
            self.binding_scopes: list[_SyntaxBindingScope] = []
            self.error: PythonScopeSyntaxError | None = None

        def visit(self, node: ast.AST) -> None:
            if self.error is None:
                super().visit(node)

        def _region(
            self,
            children: Sequence[ast.AST],
            *,
            class_visible: bool,
            annotation: bool,
            binding_scope: _SyntaxBindingScope | None = None,
        ) -> None:
            saved = self.class_visible, self.annotation_scope
            self.class_visible, self.annotation_scope = class_visible, annotation
            if binding_scope is not None:
                self.binding_scopes.append(binding_scope)
            try:
                for child in children:
                    self.visit(child)
            finally:
                if binding_scope is not None:
                    assert self.binding_scopes.pop() is binding_scope
                self.class_visible, self.annotation_scope = saved

        def _visit_definition_header(self, node: LexicalDefinitionNode) -> None:
            if (
                target_python < (3, 13)
                and self.class_visible
                and self.annotation_scope
                and isinstance(
                    node,
                    (
                        ast.Lambda,
                        ast.ListComp,
                        ast.SetComp,
                        ast.DictComp,
                        ast.GeneratorExp,
                    ),
                )
            ):
                kind = "lambda" if isinstance(node, ast.Lambda) else "comprehension"
                self.error = PythonScopeSyntaxError(
                    node,
                    f"Cannot use {kind} in annotation scope within class scope",
                    "Use target Python 3.13+ or remove nested code from this annotation scope.",
                )
                return
            regions = authority.regions(node)
            for expression in regions.enclosing:
                self.visit(expression)
            parameter_scope = (
                _SyntaxBindingScope(
                    "type_parameters",
                    PythonScopeDeclarations(
                        regions.type_parameters, frozenset(), frozenset()
                    ),
                )
                if regions.type_parameters
                else None
            )
            if parameter_scope is not None:
                self.binding_scopes.append(parameter_scope)
            try:
                self._region(
                    regions.annotations,
                    class_visible=self.class_visible,
                    annotation=True,
                )
                # Outside a type-parameter family there is no classification to
                # shadow. Reuse the canonical, scope-local declaration census
                # only while such a family is active.
                body_scope = (
                    _SyntaxBindingScope(regions.kind, authority.declarations(node))
                    if self.binding_scopes and regions.body
                    else None
                )
                self._region(
                    regions.body,
                    class_visible=regions.kind == "class",
                    annotation=False,
                    binding_scope=body_scope,
                )
            finally:
                if parameter_scope is not None:
                    assert self.binding_scopes.pop() is parameter_scope

        def _nonlocal_binding_kind(
            self, name: str
        ) -> Literal["ordinary", "type_parameter"] | None:
            # The directive belongs to the current body, so only outer scopes
            # classify its binding. Whole-body declarations also cover later
            # assignments and unreachable source.
            for index in range(len(self.binding_scopes) - 2, -1, -1):
                scope = self.binding_scopes[index]
                if name in scope.declarations.bound:
                    if scope.kind == "type_parameters":
                        return "type_parameter"
                    # CPython's class locals mask inherited type-parameter
                    # classification for descendants, without supplying their
                    # nonlocal storage. Ordinary binding analysis owns storage.
                    return "ordinary"
                if scope.kind != "class" and name in scope.declarations.globals:
                    return None
            return None

        def visit_Nonlocal(self, node: ast.Nonlocal) -> None:
            for name in node.names:
                if self._nonlocal_binding_kind(name) == "type_parameter":
                    self.error = PythonScopeSyntaxError(
                        node,
                        f"nonlocal binding not allowed for type parameter {name!r}",
                        "Bind an ordinary local in an enclosing function, or remove the nonlocal declaration.",
                    )
                    return

        def visit_ListComp(self, node: ast.ListComp) -> None:
            self._visit_definition_header(node)

        def visit_SetComp(self, node: ast.SetComp) -> None:
            self._visit_definition_header(node)

        def visit_DictComp(self, node: ast.DictComp) -> None:
            self._visit_definition_header(node)

        def visit_GeneratorExp(self, node: ast.GeneratorExp) -> None:
            self._visit_definition_header(node)

    validator = Validator()
    validator.visit(node)
    return validator.error


class ScopedNamedExprCollector(PythonLexicalScopeVisitor):
    """Project walrus writes, retaining source order and repeated writes."""

    def __init__(
        self, record: Callable[[str], None], *, eager_annotations: bool
    ) -> None:
        super().__init__(eager_annotations=eager_annotations)
        self.record = record

    def visit_NamedExpr(self, node: ast.NamedExpr) -> None:
        if isinstance(node.target, ast.Name):
            self.record(node.target.id)
        self.visit(node.value)


@dataclass(frozen=True, slots=True)
class PythonDependencyProjection:
    """Direct reads and transitive captures remain distinct for storage planning."""

    direct: frozenset[str]
    nested: frozenset[str]
    globals: frozenset[str]
    contains_await: bool

    @property
    def lexical(self) -> frozenset[str]:
        return self.direct | self.nested


@dataclass(frozen=True, slots=True)
class PythonScopeDeclarations:
    bound: frozenset[str]
    globals: frozenset[str]
    nonlocals: frozenset[str]


@dataclass(frozen=True, slots=True)
class PythonCodeNameLayout:
    """Name tables in compiler visitation order, before dead-code elimination."""

    varnames: tuple[str, ...]
    names: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class PythonCellStoragePlan:
    """Python closure cells and private boxed storage have distinct lifetimes."""

    captured: tuple[str, ...]
    private: tuple[str, ...]
    cellvars: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class PythonScopeCellCaptures:
    """Enclosing bindings and isolated inlined-comprehension bindings."""

    enclosing: frozenset[str]
    inlined: frozenset[str]


def python_code_name_layout(
    body: Sequence[ast.AST],
    parameters: Sequence[str] = (),
    *,
    freevars: Sequence[str] = (),
    cellvars: Sequence[str] = (),
    target_python: tuple[int, int],
    future_annotations: bool,
    module_scope: bool = False,
) -> PythonCodeNameLayout:
    """Project local and external names from the same lexical operation walk.

    Declarations decide *which* scope owns a name. Evaluation order decides its
    code slot: an assignment's RHS precedes its stores, and a read may precede
    the first assignment. Neither declaration order nor an optimizer's live
    branch selection is the code object's layout. No host code compilation or
    symbol-table API participates in this projection.
    """
    # Stringized annotations still write __annotations__; deferred annotations
    # use different namespace machinery. A single eager/not-eager bit cannot
    # project both modes, even though neither evaluates the annotation here.
    eager_annotations = target_python < (3, 14) and not future_annotations
    statements: list[ast.stmt] = []
    for node in body:
        if isinstance(node, ast.stmt):
            statements.append(node)
        elif isinstance(node, ast.expr):
            statements.append(ast.Expr(value=node))
        else:
            raise TypeError("code-name layout requires statements or expressions")
    declarations = python_scope_declarations(
        statements,
        parameters,
        eager_annotations=eager_annotations,
    )
    lexical_locals = declarations.bound
    cells = set(cellvars)
    free = set(freevars) | declarations.nonlocals
    variables = dict.fromkeys(parameters)
    names: dict[str, None] = {}

    class Collector(PythonLexicalScopeVisitor):
        comprehension_locals: frozenset[str] = frozenset()
        namespace_annotations = False
        deferred_simple_annotation = False

        def name(self, name: str) -> None:
            if name in self.comprehension_locals:
                # PEP 709's save/restore uses a fast slot even for a cell.
                # Such names appear in BOTH co_varnames and co_cellvars.
                variables.setdefault(name, None)
            elif not module_scope and name in lexical_locals:
                if name not in cells:
                    variables.setdefault(name, None)
            elif module_scope or name not in free:
                names.setdefault(name, None)

        def visit_Name(self, node: ast.Name) -> None:
            self.name(node.id)

        def visit_Attribute(self, node: ast.Attribute) -> None:
            self.visit(node.value)
            names.setdefault(node.attr, None)

        def visit_Assign(self, node: ast.Assign) -> None:
            self.visit(node.value)
            for target in node.targets:
                self.visit(target)

        def visit_NamedExpr(self, node: ast.NamedExpr) -> None:
            self.visit(node.value)
            self.visit(node.target)

        def visit_AnnAssign(self, node: ast.AnnAssign) -> None:
            if node.value is not None:
                self.visit(node.value)
                self.visit(node.target)
            elif isinstance(node.target, ast.Attribute):
                self.visit(node.target.value)
            elif isinstance(node.target, ast.Subscript):
                self.visit(node.target.value)
                self.visit(node.target.slice)
            if not module_scope:
                # Function-local annotation expressions and namespace storage
                # are absent; target/value evaluation above still takes place.
                return
            self.namespace_annotations = True
            if eager_annotations:
                self.visit(node.annotation)
            if isinstance(node.target, ast.Name) and node.simple:
                if eager_annotations or future_annotations:
                    names.setdefault("__annotations__", None)
                else:
                    self.deferred_simple_annotation = True

        def visit_Dict(self, node: ast.Dict) -> None:
            for key, value in zip(node.keys, node.values):
                if key is not None:
                    self.visit(key)
                self.visit(value)

        def visit_For(self, node: ast.For | ast.AsyncFor) -> None:
            self.visit(node.iter)
            self.visit(node.target)
            for statement in (*node.body, *node.orelse):
                self.visit(statement)

        visit_AsyncFor = visit_For

        def visit_ExceptHandler(self, node: ast.ExceptHandler) -> None:
            if node.type is not None:
                self.visit(node.type)
            if node.name is not None:
                self.name(node.name)
            for statement in node.body:
                self.visit(statement)

        def visit_Try(self, node: ast.Try | ast.TryStar) -> None:
            # The compiler emits the success continuation before handlers.
            for child in (*node.body, *node.orelse, *node.handlers, *node.finalbody):
                self.visit(child)

        visit_TryStar = visit_Try

        def _visit_definition_header(self, node: LexicalDefinitionNode) -> None:
            super()._visit_definition_header(node)
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                self.name(node.name)
            elif isinstance(node, ast.TypeAlias):
                self.visit(node.name)

        def visit_ListComp(
            self, node: ast.ListComp | ast.SetComp | ast.DictComp
        ) -> None:
            # PEP 709: collection comprehensions have lexical isolation but
            # share the containing code object's local-slot table on 3.12+.
            self.visit(node.generators[0].iter)
            previous = self.comprehension_locals
            targets = frozenset(
                child.id
                for generator in node.generators
                for child in ast.walk(generator.target)
                if isinstance(child, ast.Name) and isinstance(child.ctx, ast.Store)
            )
            self.comprehension_locals = previous | targets
            try:
                for index, generator in enumerate(node.generators):
                    if index:
                        self.visit(generator.iter)
                    self.visit(generator.target)
                    for condition in generator.ifs:
                        self.visit(condition)
                if isinstance(node, ast.DictComp):
                    self.visit(node.key)
                    self.visit(node.value)
                else:
                    self.visit(node.elt)
            finally:
                self.comprehension_locals = previous

        visit_SetComp = visit_ListComp
        visit_DictComp = visit_ListComp

        def visit_GeneratorExp(self, node: ast.GeneratorExp) -> None:
            self.visit(node.generators[0].iter)

        def visit_MatchAs(self, node: ast.MatchAs) -> None:
            if node.pattern is not None:
                self.visit(node.pattern)
            if node.name is not None:
                self.name(node.name)

        def visit_MatchStar(self, node: ast.MatchStar) -> None:
            if node.name is not None:
                self.name(node.name)

        def visit_MatchMapping(self, node: ast.MatchMapping) -> None:
            for key in node.keys:
                self.visit(key)
            for pattern in node.patterns:
                self.visit(pattern)
            if node.rest is not None:
                self.name(node.rest)

        def visit_Import(self, node: ast.Import) -> None:
            for alias in node.names:
                names.setdefault(alias.name, None)
                if alias.asname and "." in alias.name:
                    for part in alias.name.split(".")[1:]:
                        names.setdefault(part, None)
                self.name(python_import_binding(alias))

        def visit_ImportFrom(self, node: ast.ImportFrom) -> None:
            # Relative depth is an instruction operand, not part of co_names.
            names.setdefault(node.module or "", None)
            for alias in node.names:
                if alias.name != "*":
                    names.setdefault(alias.name, None)
                    self.name(alias.asname or alias.name)

    collector = Collector(
        eager_annotations=eager_annotations,
        variable_annotations=module_scope and eager_annotations,
    )
    for node in body:
        collector.visit(node)
    if module_scope and target_python >= (3, 14) and collector.namespace_annotations:
        # CPython reserves this module prologue name for every scoped annotated
        # assignment, including non-simple targets and unreachable statements.
        # Definition bodies remain excluded by the shared lexical visitor.
        names = {"__conditional_annotations__": None, **names}
    if collector.deferred_simple_annotation:
        # The generated evaluator is published after the ordinary body. An
        # earlier explicit use keeps its existing name-table position.
        names.setdefault("__annotate__", None)
    return PythonCodeNameLayout(tuple(variables), tuple(names))


class _DeclarationCollector(PythonLexicalScopeVisitor):
    """One scope-local symbol-table pass; nested lexical scopes are skipped."""

    def __init__(self, *, eager_annotations: bool) -> None:
        super().__init__(eager_annotations=eager_annotations)
        self.bound: set[str] = set()
        self.globals: set[str] = set()
        self.nonlocals: set[str] = set()

    def visit_Name(self, node: ast.Name) -> None:
        if isinstance(node.ctx, (ast.Store, ast.Del)):
            self.bound.add(node.id)

    def visit_Import(self, node: ast.Import) -> None:
        self.bound.update(python_import_binding(alias) for alias in node.names)

    def visit_ImportFrom(self, node: ast.ImportFrom) -> None:
        self.bound.update(
            alias.asname or alias.name for alias in node.names if alias.name != "*"
        )

    def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
        self.bound.add(node.name)
        super().visit_FunctionDef(node)

    def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
        self.bound.add(node.name)
        super().visit_AsyncFunctionDef(node)

    def visit_ClassDef(self, node: ast.ClassDef) -> None:
        self.bound.add(node.name)
        super().visit_ClassDef(node)

    def visit_TypeAlias(self, node: ast.TypeAlias) -> None:
        self.visit(node.name)

    def visit_Global(self, node: ast.Global) -> None:
        self.globals.update(node.names)

    def visit_Nonlocal(self, node: ast.Nonlocal) -> None:
        self.nonlocals.update(node.names)

    def visit_ExceptHandler(self, node: ast.ExceptHandler) -> None:
        if node.name is not None:
            self.bound.add(node.name)
        self.generic_visit(node)

    def visit_Match(self, node: ast.Match) -> None:
        for case in node.cases:
            self.bound.update(python_pattern_capture_names(case.pattern))
        self.generic_visit(node)

    def visit_comprehension(self, node: ast.comprehension) -> None:
        self.visit(node.iter)
        for condition in node.ifs:
            self.visit(condition)


@dataclass(frozen=True, slots=True)
class PythonLexicalDependencies:
    lexical: frozenset[str]
    globals: frozenset[str]


@dataclass(frozen=True, slots=True)
class PythonDefinitionDependencies:
    body: PythonLexicalDependencies
    annotations: PythonLexicalDependencies
    body_captures: frozenset[str]
    class_cell_required: bool = False
    contains_yield: bool = False
    contains_await: bool = False
    # A declaration anywhere below this definition can invalidate the class
    # cell used by direct super dispatch, including inside nested definitions.
    contains_nonlocal_class: bool = False
    # Enclosing bindings this definition's code can delete: a `del` of a
    # `nonlocal` name, here or in a nested scope, that resolves outside it.
    # A call that can run this code may leave the enclosing cell empty.
    nonlocal_deletions: frozenset[str] = frozenset()


class _DependencyProjection(PythonLexicalScopeVisitor):
    """Collect direct loads and already summarized nested lexical regions."""

    def __init__(
        self,
        authority: PythonDependencyAuthority,
        *,
        variable_annotations: bool,
        deferred_variable_annotations: bool = False,
        suspension_only: bool = False,
    ) -> None:
        super().__init__(
            eager_annotations=authority.eager_annotations,
            variable_annotations=variable_annotations,
        )
        self.authority = authority
        self.deferred_variable_annotations = deferred_variable_annotations
        self.suspension_only = suspension_only
        self.loads: set[str] = set()
        self.loads_class_cell = False
        self.contains_yield = False
        self.contains_await = False
        self.loads_class_name = False
        self.nested: set[str] = set()
        self.globals: set[str] = set()
        self.deleted: set[str] = set()
        self.nested_deletions: set[str] = set()
        self.contains_nonlocal_class = False

    def visit(self, node: ast.AST) -> None:
        if self.suspension_only:
            cached = self.authority._suspension_expressions.get(node)
            if cached is not None:
                awaits, yields = cached
                self.contains_await |= awaits
                self.contains_yield |= yields
                return
        self.authority.node_visits += 1
        enclosing_await, enclosing_yield = self.contains_await, self.contains_yield
        self.contains_await = self.contains_yield = False
        super().visit(node)
        if isinstance(node, ast.expr):
            self.authority._suspension_expressions[node] = (
                self.contains_await,
                self.contains_yield,
            )
        self.contains_await |= enclosing_await
        self.contains_yield |= enclosing_yield

    def visit_Name(self, node: ast.Name) -> None:
        if isinstance(node.ctx, ast.Load) and node.id in {"super", "__class__"}:
            # CPython's implicit cell rule is syntactic, including a shadowed
            # super. Record it before value/global lookup filters erase the load.
            self.loads_class_cell = True
            self.loads_class_name |= node.id == "__class__"
        if isinstance(node.ctx, ast.Load) and (
            self.authority.include_lexical_read is None
            or self.authority.include_lexical_read(node)
        ):
            self.loads.add(node.id)
        elif isinstance(node.ctx, ast.Del):
            self.deleted.add(node.id)

    def visit_Yield(self, node: ast.Yield) -> None:
        self.contains_yield = True
        self.generic_visit(node)

    def visit_Nonlocal(self, node: ast.Nonlocal) -> None:
        self.contains_nonlocal_class |= "__class__" in node.names

    def visit_YieldFrom(self, node: ast.YieldFrom) -> None:
        self.contains_yield = True
        self.generic_visit(node)

    def visit_Await(self, node: ast.Await) -> None:
        self.contains_await = True
        self.generic_visit(node)

    def visit_AnnAssign(self, node: ast.AnnAssign) -> None:
        super().visit_AnnAssign(node)
        if self.deferred_variable_annotations and node.simple:
            annotation = self.authority.project(
                (node.annotation,), implicit_class_cell=True
            )
            self.nested.update(annotation.lexical)
            self.globals.update(annotation.globals)

    def _visit_definition_header(self, node: LexicalDefinitionNode) -> None:
        regions = self.authority.regions(node)
        for expression in regions.enclosing:
            self.visit(expression)
        summary = self.authority.summary(node)
        if isinstance(node, (ast.ListComp, ast.SetComp, ast.DictComp)):
            self.contains_await |= summary.contains_await or any(
                generator.is_async for generator in node.generators
            )
        self.nested.update(
            (summary.body.lexical | summary.annotations.lexical)
            - regions.type_parameters
        )
        self.globals.update(summary.body.globals | summary.annotations.globals)
        self.nested_deletions.update(summary.nonlocal_deletions)
        self.contains_nonlocal_class |= summary.contains_nonlocal_class

    def visit_ListComp(self, node: ast.ListComp) -> None:
        self._visit_definition_header(node)

    def visit_SetComp(self, node: ast.SetComp) -> None:
        self._visit_definition_header(node)

    def visit_DictComp(self, node: ast.DictComp) -> None:
        self._visit_definition_header(node)

    def visit_GeneratorExp(self, node: ast.GeneratorExp) -> None:
        self._visit_definition_header(node)


class PythonDependencyAuthority:
    """Memoized transitive free/global dependencies, one summary per AST scope.

    Function locals suppress nested free dependencies; class locals do not.
    Explicit global references remain separate when a sibling captures the same
    spelling lexically. Header regions are scanned in their enclosing scope,
    while generic/deferred annotations retain their own type-parameter custody.
    """

    def __init__(
        self,
        *,
        eager_annotations: bool,
        future_annotations: bool,
        include_lexical_read: Callable[[ast.Name], bool] | None = None,
    ) -> None:
        self.eager_annotations = eager_annotations
        self.future_annotations = future_annotations
        self.include_lexical_read = include_lexical_read
        self._lock = RLock()
        self.node_visits = 0
        self.declaration_scans = 0
        self._declarations: dict[ast.AST, PythonScopeDeclarations] = {}
        self.summaries: dict[ast.AST, PythonDefinitionDependencies] = {}
        self._module_read_names: dict[ast.Module, tuple[str, ...]] = {}
        self._parameter_plans: dict[ast.AST, ParameterLiteralPlan] = {}
        self._regions: dict[ast.AST, DefinitionLexicalRegions] = {}
        # Per expression: (contains an await, contains a yield or yield from),
        # each counted only where it suspends the evaluating frame.
        self._suspension_expressions: dict[ast.AST, tuple[bool, bool]] = {}

    def _expression_suspension(self, node: ast.AST) -> tuple[bool, bool]:
        """Reuse descendant facts without skipping the dependency traversal."""
        cached = self._suspension_expressions.get(node)
        if cached is not None:
            return cached
        with self._lock:
            cached = self._suspension_expressions.get(node)
            if cached is None:
                visitor = _DependencyProjection(
                    self, variable_annotations=False, suspension_only=True
                )
                visitor.visit(node)
                cached = (visitor.contains_await, visitor.contains_yield)
                self._suspension_expressions[node] = cached
            return cached

    def expression_contains_await(self, node: ast.AST) -> bool:
        """Whether evaluating this node awaits in its enclosing code scope."""
        return self._expression_suspension(node)[0]

    def expression_may_suspend(self, node: ast.AST) -> bool:
        """Whether evaluating this node can suspend the frame that evaluates it:
        an ``await``, a ``yield`` or ``yield from``, an inline async
        comprehension, or one of those in a generator expression's outermost
        iterable or a lambda's defaults."""
        return any(self._expression_suspension(node))

    def project(
        self,
        nodes: Sequence[ast.AST],
        *,
        variable_annotations: bool = False,
        implicit_class_cell: bool = False,
    ) -> PythonDependencyProjection:
        with self._lock:
            visitor = _DependencyProjection(
                self, variable_annotations=variable_annotations
            )
            for node in nodes:
                visitor.visit(node)
            if implicit_class_cell and visitor.loads_class_cell:
                visitor.loads.add("__class__")
            return PythonDependencyProjection(
                frozenset(visitor.loads),
                frozenset(visitor.nested),
                frozenset(visitor.globals),
                visitor.contains_await,
            )

    def parameter_plan(
        self, node: ast.FunctionDef | ast.AsyncFunctionDef | ast.Lambda
    ) -> ParameterLiteralPlan:
        plan = self._parameter_plans.get(node)
        if plan is not None:
            return plan
        with self._lock:
            plan = self._parameter_plans.get(node)
            if plan is None:
                from molt.compiler_analysis.python_parameter_classes import (
                    ParameterLiteralPlan,
                )

                plan = ParameterLiteralPlan(node)
                self._parameter_plans[node] = plan
            return plan

    def module_read_names(self, tree: ast.Module) -> tuple[str, ...]:
        """All names a module namespace expiration must be able to reach."""
        names = self._module_read_names.get(tree)
        if names is not None:
            return names
        with self._lock:
            names = self._module_read_names.get(tree)
            if names is None:
                reads = self.project(
                    tree.body, variable_annotations=not self.future_annotations
                )
                names = tuple(sorted(reads.lexical | reads.globals))
                self._module_read_names[tree] = names
            return names

    def regions(self, node: LexicalDefinitionNode) -> DefinitionLexicalRegions:
        result = self._regions.get(node)
        if result is not None:
            return result
        with self._lock:
            result = self._regions.get(node)
            if result is None:
                result = definition_lexical_regions(
                    node,
                    eager_annotations=self.eager_annotations,
                    future_annotations=self.future_annotations,
                )
                self._regions[node] = result
            return result

    def declarations(self, node: LexicalDefinitionNode) -> PythonScopeDeclarations:
        cached = self._declarations.get(node)
        if cached is not None:
            return cached
        with self._lock:
            cached = self._declarations.get(node)
            if cached is None:
                cached = self._compute_declarations(node)
                self._declarations[node] = cached
            return cached

    def _compute_declarations(
        self, node: LexicalDefinitionNode
    ) -> PythonScopeDeclarations:
        regions = self.regions(node)
        self.declaration_scans += 1
        if regions.kind == "comprehension":
            # Walrus targets in a comprehension belong to its enclosing scope.
            nonlocals: set[str] = set()
            collector = ScopedNamedExprCollector(
                nonlocals.add,
                eager_annotations=self.eager_annotations
                and not self.future_annotations,
            )
            for expression in regions.body:
                collector.visit(expression)
            declarations = PythonScopeDeclarations(
                frozenset(regions.parameters), frozenset(), frozenset(nonlocals)
            )
        else:
            declaration_body = [
                statement
                if isinstance(statement, ast.stmt)
                else ast.Expr(value=statement)
                for statement in regions.body
                if isinstance(statement, (ast.stmt, ast.expr))
            ]
            declarations = python_scope_declarations(
                declaration_body,
                regions.parameters,
                eager_annotations=self.eager_annotations
                and not self.future_annotations,
            )
        return declarations

    def summary(self, node: LexicalDefinitionNode) -> PythonDefinitionDependencies:
        cached = self.summaries.get(node)
        if cached is not None:
            return cached
        with self._lock:
            cached = self.summaries.get(node)
            if cached is None:
                cached = self._compute_summary(node)
                self.summaries[node] = cached
            return cached

    def _compute_summary(
        self, node: LexicalDefinitionNode
    ) -> PythonDefinitionDependencies:
        regions = self.regions(node)
        declarations = self.declarations(node)
        body = _DependencyProjection(
            self,
            variable_annotations=(
                self.eager_annotations
                and not self.future_annotations
                and regions.kind == "class"
            ),
            deferred_variable_annotations=(
                not self.eager_annotations
                and not self.future_annotations
                and regions.kind == "class"
            ),
        )
        for statement in regions.body:
            body.visit(statement)
        if regions.kind == "class":
            lexical = (
                (
                    (body.loads | ({"__class__"} if body.loads_class_name else set()))
                    - declarations.bound
                    - declarations.globals
                )
                | (body.nested - {"__class__"})
                | declarations.nonlocals
            )
            global_names = body.globals | (
                body.loads & (declarations.bound | declarations.globals)
            )
        else:
            names = body.loads | body.nested | declarations.nonlocals
            if regions.kind in {"function", "comprehension"} and body.loads_class_cell:
                names.add("__class__")
            lexical = names - declarations.bound - declarations.globals
            global_names = body.globals | (names & declarations.globals)
        annotations = self.project(regions.annotations, implicit_class_cell=True)
        result = PythonDefinitionDependencies(
            PythonLexicalDependencies(frozenset(lexical), frozenset(global_names)),
            PythonLexicalDependencies(
                annotations.lexical,
                frozenset(annotations.globals),
            ),
            body_captures=frozenset(body.nested),
            class_cell_required=(
                regions.kind == "class" and "__class__" in body.nested
            ),
            contains_yield=body.contains_yield,
            contains_await=body.contains_await,
            contains_nonlocal_class=body.contains_nonlocal_class,
            nonlocal_deletions=frozenset(
                (body.deleted & declarations.nonlocals)
                | (body.nested_deletions - declarations.bound - declarations.globals)
            ),
        )
        return result


@dataclass(frozen=True, slots=True)
class PythonModuleLexicalPlan:
    """Target-checked syntax shared by every binding of an admitted AST."""

    authority: PythonDependencyAuthority
    module_declarations: PythonScopeDeclarations
    star_import_origins: frozenset[PythonSourceKey]

    @classmethod
    def build(
        cls, tree: ast.Module, *, target_python: tuple[int, int]
    ) -> PythonModuleLexicalPlan:
        future, eager = module_annotation_execution(tree, target_python=target_python)
        star_origins: set[PythonSourceKey] = set()
        for node in ast.walk(tree):
            if isinstance(node, PYTHON_SYNTAX_NODE_TYPES):
                require_python_syntax_target(node, target_python)
            if isinstance(node, ast.ImportFrom):
                star_origins.update(
                    python_node_source_key(alias)
                    for alias in node.names
                    if alias.name == "*"
                )
        return cls(
            PythonDependencyAuthority(
                eager_annotations=eager, future_annotations=future
            ),
            python_scope_declarations(tree.body, eager_annotations=eager),
            frozenset(star_origins),
        )


def python_scope_declarations(
    body: Sequence[ast.stmt],
    parameters: Iterable[str] = (),
    *,
    eager_annotations: bool,
) -> PythonScopeDeclarations:
    collector = _DeclarationCollector(eager_annotations=eager_annotations)
    for statement in body:
        collector.visit(statement)
    bound = (
        (collector.bound | set(parameters)) - collector.globals - collector.nonlocals
    )
    return PythonScopeDeclarations(
        frozenset(bound), frozenset(collector.globals), frozenset(collector.nonlocals)
    )


def _push_arg_annotations(stack: list[ast.AST], args: ast.arguments) -> None:
    for arg in (
        args.posonlyargs
        + args.args
        + args.kwonlyargs
        + ([] if args.vararg is None else [args.vararg])
        + ([] if args.kwarg is None else [args.kwarg])
    ):
        if arg.annotation is not None:
            stack.append(arg.annotation)


def expression_contains_yield(node: ast.AST) -> bool:
    class YieldVisitor(ast.NodeVisitor):
        def __init__(self) -> None:
            self.found = False

        def visit_Yield(self, node: ast.Yield) -> None:
            self.found = True

        def visit_YieldFrom(self, node: ast.YieldFrom) -> None:
            self.found = True

        def visit_Lambda(self, node: ast.Lambda) -> None:
            return

        def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
            return

        def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
            return

        def visit_ClassDef(self, node: ast.ClassDef) -> None:
            return

    visitor = YieldVisitor()
    visitor.visit(node)
    return visitor.found


def function_contains_yield(
    node: ast.FunctionDef | ast.AsyncFunctionDef,
) -> bool:
    stack: list[ast.AST] = list(node.body)
    while stack:
        current = stack.pop()
        if isinstance(current, (ast.Yield, ast.YieldFrom)):
            return True
        if isinstance(current, (ast.FunctionDef, ast.AsyncFunctionDef)):
            stack.extend(current.decorator_list)
            stack.extend(current.args.defaults)
            stack.extend(
                default for default in current.args.kw_defaults if default is not None
            )
            _push_arg_annotations(stack, current.args)
            if current.returns is not None:
                stack.append(current.returns)
            continue
        if isinstance(current, ast.ClassDef):
            stack.extend(current.decorator_list)
            stack.extend(current.bases)
            stack.extend(keyword.value for keyword in current.keywords)
            continue
        if isinstance(current, ast.Lambda):
            continue
        stack.extend(ast.iter_child_nodes(current))
    return False
