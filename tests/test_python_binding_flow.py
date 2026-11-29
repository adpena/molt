from __future__ import annotations

from tests.python_shape_test_support import has_unknown_shape

import ast
from molt.compiler_analysis.python_lexical_scope import (
    PythonDependencyAuthority,
    PythonScopeDeclarations,
)
import gc
import weakref
from types import ModuleType
from concurrent.futures import ThreadPoolExecutor
from collections import Counter
from collections.abc import Sequence
from dataclasses import fields, replace
from pathlib import Path
from threading import Event

import pytest

from molt.compiler_analysis import python_binding_flow
from molt.compiler_analysis.python_identity_catalog_generated import (
    OTHER_IDENTITY,
    PythonIdentity,
    PythonMember,
)
from molt.compiler_analysis.python_value_identity import (
    identity_fact_is_exact,
    identity_fact_may_be,
)
from molt.compiler_analysis.python_binding_flow import (
    PythonBindingFlowPolicy,
    PythonBindingPolicy,
    analyze_python_source_bindings,
)
from molt.compiler_analysis.python_imports import ModuleImportContext

from molt.compiler_analysis.python_effects_generated import (
    ALLOCATES,
    RAISES,
    PRESERVES_IMPORT_STATE_FORBIDDEN_EFFECTS,
    effect_mask_satisfies_capability,
)
from molt.compiler_analysis.python_source_keys import (
    PythonSourceKey,
    PythonSourceProjection,
    python_source_projection_key,
    _PythonAstDigestAdmission,
    python_ast_digest,
    python_node_source_key,
    python_source_digest,
)
from molt.compiler_analysis.static_truth import (
    StaticExpressionResult,
    UNKNOWN_EXPRESSION_RESULT,
)


# A whole program with no PEP 667 frame-locals writer (HF-901): its callbacks
# cannot rebind a running function's locals on any target.
NO_FRAME_LOCALS_WRITER = PythonBindingPolicy(frame_locals_writer=None)


def test_binding_revisions_share_admitted_lexical_work() -> None:
    tree = ast.parse(
        "published = 1\n"
        "def outer(seed):\n"
        "    def inner(default=seed):\n"
        "        return default, published\n"
        "    return inner\n"
    )
    admission = _PythonAstDigestAdmission(tree)
    policy = PythonBindingFlowPolicy(target_python=(3, 12), foreign_namespace_writes=())
    first = python_binding_flow._Analyzer(policy, admission.digest)
    first.analyze(tree, ast_digest_admission=admission)
    authority = first._dependency_authority
    assert authority is not None
    previous_scans = authority.declaration_scans
    assert previous_scans == 2

    revised = replace(policy, foreign_namespace_writes=("published",))
    other = python_binding_flow._Analyzer(revised, admission.digest)
    actual = other.analyze(tree, ast_digest_admission=admission).facts
    fresh = python_binding_flow._Analyzer(revised, admission.digest)
    expected = fresh.analyze(tree).facts

    assert other._dependency_authority is authority
    assert authority.declaration_scans == previous_scans
    assert actual.source_namespaces == expected.source_namespaces
    assert actual.source_callable_declarations == expected.source_callable_declarations
    assert actual.source_function_results == expected.source_function_results
    assert actual.source_activation_partitions == expected.source_activation_partitions
    assert (
        admission.lexical_plan(tree, target_python=(3, 14)).authority is not authority
    )


def _last_call(source: str):
    index = analyze_python_source_bindings(source)
    assert index.calls
    return index.calls[-1]


@pytest.mark.parametrize(
    "prefix,expected",
    [
        ("", True),
        ("__build_class__ = None\n", True),
        ("import builtins\nbuiltins.__build_class__ = None\n", False),
        ("__builtins__ = {}\n", False),
    ],
)
def test_class_builder_read_uses_only_the_executing_builtins(prefix, expected):
    source = prefix + "class C: pass\n"
    node = ast.parse(source).body[-1]
    index = analyze_python_source_bindings(source)
    identity = index.class_builder_identity(node)
    assert (identity is PythonIdentity.BUILTIN_BUILD_CLASS) is expected


def test_class_builder_read_precedes_bases_and_follows_decorators():
    source = (
        "import builtins\n"
        "def replace():\n"
        "    builtins.__build_class__ = None\n"
        "    return object\n"
        "class Before(replace()): pass\n"
        "@replace()\n"
        "class After: pass\n"
    )
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    assert (
        index.class_builder_identity(tree.body[-2])
        is PythonIdentity.BUILTIN_BUILD_CLASS
    )
    assert index.class_builder_identity(tree.body[-1]) is None


@pytest.mark.parametrize("rebind", ["", "    name = 'other'\n"])
def test_source_activation_arguments_drive_canonical_flow_and_expire_on_store(rebind):
    source = (
        "def hook(name):\n"
        + rebind
        + "    if name == 'chosen':\n        return 'selected'\n"
        "    return 'tail'\n"
        "def sibling(name):\n"
        "    if name == 'chosen':\n        return 'sibling-selected'\n"
        "    return 'sibling-tail'\n"
    )
    tree = ast.parse(source)
    namespace = {}
    exec(compile(tree, "<activation-argument-oracle>", "exec"), namespace)
    expected = namespace["hook"]("chosen")
    parameter = python_node_source_key(tree.body[0].args.args[0])
    policy = PythonBindingPolicy(activation_argument_values=((parameter, "chosen"),))
    facts = analyze_python_source_bindings(source, policy=policy)
    assert facts is analyze_python_source_bindings(source, policy=policy)
    assert facts is not analyze_python_source_bindings(source)
    reached = {
        node.value.value
        for node in ast.walk(tree)
        if isinstance(node, ast.Return) and facts.statement_fact(node) is not None
    }
    assert reached == {expected, "sibling-selected", "sibling-tail"}


@pytest.mark.parametrize(
    "method, arguments", [("__setitem__", "'key', None"), ("__delitem__", "'key'")]
)
def test_deferred_globals_method_preserves_possible_not_exact_identity(
    method, arguments
):
    source = f"def mutate():\n    globals().{method}({arguments})\n"
    index = analyze_python_source_bindings(source)
    call_node = ast.parse(source).body[0].body[0].value
    call = index.call_fact(call_node)
    identity = (
        PythonIdentity.GLOBALS_SETITEM
        if method == "__setitem__"
        else PythonIdentity.GLOBALS_DELITEM
    )
    assert call is not None and call.callee_may_be(identity)
    assert not call.callee_is(identity)
    assert call.effects & PRESERVES_IMPORT_STATE_FORBIDDEN_EFFECTS


@pytest.mark.parametrize(
    "expression",
    [
        "(value, (value := replacement))",
        "[value, (value := replacement)]",
        "{value: (value := replacement)}",
        "consume(value, (value := replacement))",
        "consume(first=value, second=(value := replacement))",
        "value + (value := replacement)",
        "value[(value := replacement)]",
        "value is (value := replacement)",
        "(value if condition else replacement, (value := replacement))",
        "(value or replacement, (value := replacement))",
        "(value, [(value := item) for item in source])",
    ],
)
def test_pending_expression_read_captures_resolved_binding(expression: str) -> None:
    source = (
        "def f(value, replacement, condition, source, consume):\n"
        f"    return {expression}\n"
    )
    facts = analyze_python_source_bindings(source)
    reads = [
        node
        for node in ast.walk(ast.parse(source))
        if isinstance(node, ast.Name)
        and node.id == "value"
        and isinstance(node.ctx, ast.Load)
    ]
    assert reads
    assert all(facts.expression_fact(node).binding_capture_required for node in reads)


@pytest.mark.parametrize(
    "expression",
    [
        "(value, replacement)",
        "((value := replacement), value)",
        "(value, lambda value: (value := replacement))",
        "(value, [value for value in source])",
    ],
)
def test_stable_or_different_storage_does_not_capture_name(expression: str) -> None:
    source = f"def f(value, replacement, source):\n    return {expression}\n"
    facts = analyze_python_source_bindings(source, policy=NO_FRAME_LOCALS_WRITER)
    outer = ast.parse(source).body[0]
    reads = [
        node
        for node in ast.walk(outer.body[0].value)
        if isinstance(node, ast.Name)
        and node.id == "value"
        and isinstance(node.ctx, ast.Load)
    ]
    # The earliest source read belongs to the enclosing function; equal text
    # in an isolated comprehension or lambda denotes a different slot.
    read = min(reads, key=lambda node: (node.lineno, node.col_offset))
    assert not facts.expression_fact(read).binding_capture_required


@pytest.mark.parametrize(
    "target, expected", [((3, 12), False), ((3, 13), True), ((3, 14), True)]
)
@pytest.mark.parametrize(
    "boundary", ["callback()", "callback and other", "callback.member"]
)
def test_live_frame_write_boundary_requires_expression_capture(
    target, expected, boundary
) -> None:
    source = f"def f(value, callback, other):\n    return (value, {boundary})\n"
    facts = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    read = ast.parse(source).body[0].body[0].value.elts[0]
    assert facts.expression_fact(read).binding_capture_required is expected


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize(
    "boundary",
    [
        "callback()",
        "callback.member",
        "callback and other",
        "callback == other",
        "tuple(callback)",
        "with callback:\n        pass",
        "other = None",
    ],
)
def test_frame_callbacks_expire_local_value_facts(target, boundary) -> None:
    source = (
        f"def f(callback, other):\n    value = 17\n    {boundary}\n    return value\n"
    )
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    read = ast.parse(source).body[0].body[-1].value
    fact = index.expression_fact(read)
    assert fact is not None
    assert fact.binding_invalidated is (target >= (3, 13))
    assert (has_unknown_shape(fact.result)) is (target >= (3, 13))


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
def test_frame_callback_can_replace_saved_callable_identity(target) -> None:
    source = (
        "def f(callback):\n    callee = len\n    callback()\n    return callee(())\n"
    )
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    call = ast.parse(source).body[0].body[-1].value
    fact = index.expression_fact(call.func)
    assert fact is not None
    assert fact.binding_invalidated is (target >= (3, 13))


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize("body", ["1 + 2", "value = 23"])
def test_frame_local_facts_survive_inert_operations_and_fresh_stores(
    target, body
) -> None:
    source = f"def f(callback):\n    value = 17\n    {body}\n    return value\n"
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    fact = index.expression_fact(ast.parse(source).body[0].body[-1].value)
    assert fact is not None and not fact.binding_invalidated
    assert not has_unknown_shape(fact.result)


@pytest.mark.parametrize("target", [(3, 13), (3, 14)])
def test_frame_callback_store_cannot_hide_displaced_finalizer_reentry(target) -> None:
    # The callback may install a finalizable object. Replacing it publishes
    # 17, then runs that object's finalizer, which can replace the binding again.
    source = "def f(callback):\n    value = 1\n    callback()\n    value = 17\n    return value\n"
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    fact = index.expression_fact(ast.parse(source).body[0].body[-1].value)
    assert fact is not None and fact.binding_invalidated
    assert has_unknown_shape(fact.result)


@pytest.mark.parametrize("target", ["Alias = A", "del Alias", "(Alias := A)"])
def test_import_metadata_projection_is_independent_of_unrelated_deferred_return(
    target: str,
) -> None:
    # A keyword reaches `__init_subclass__`, which can run any Python while
    # the class is created; a plain class base alone runs none (HF-846).
    source = (
        "class A:\n    pass\nclass B(A, flag=True):\n    pass\n"
        f"{target}\nfrom . import child\n"
    )
    for suffix in ("", "def unrelated():\n    return 1\n"):
        current = source + suffix
        tree = ast.parse(current)
        index = analyze_python_source_bindings(
            current,
            policy=PythonBindingPolicy(
                module_name="pkg.entry", module_spec_name="pkg.entry"
            ),
        )
        request = next(node for node in tree.body if isinstance(node, ast.ImportFrom))
        states = index.module_import_flow.states_for(request)
        assert states
        assert {state.package.kind for state in states} == {"unknown"}


@pytest.mark.parametrize(
    ("source", "observed"),
    [
        ("import sys\n", [False]),
        ("import __future__\n", [False]),
        ("from __future__ import annotations\n", [False]),
        ("import foreign\n", [True]),
        ("def helper():\n    return locals()\n", [False]),
        ("helper = lambda: globals()\n", [False]),
        ("def helper(value=globals()):\n    pass\n", [True]),
        ("class Helper:\n    saved = locals()\n", [True]),
        (
            "class Helper:\n    value: int\n    def method(self):\n        return 1\n",
            [False],
        ),
        ("class Helper:\n    descriptor = unknown\n", [True]),
        ("class Helper(base):\n    pass\n", [True]),
        ("factory().value: int\n", [True]),
        ("view = locals()\n", [True]),
        ("aliases = (globals,)\n", [True]),
        ("globals = 0\nalias = globals\n", [False, False]),
        ("value = unknown\nvalue = 1\n", [False, True]),
        ("callback()\n", [True]),
        ("value = unknown\nvalue += 1\n", [False, True]),
        ("if False:\n    callback()\n", [False]),
        ("if True:\n    import sys\n", [False]),
    ],
)
def test_statement_namespace_observability_uses_executed_binding_facts(
    source: str, observed: list[bool]
) -> None:
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    facts = [index.statement_fact(statement) for statement in tree.body]
    assert all(fact is not None for fact in facts)
    assert [
        index.module_namespace_may_be_observed(stmt) for stmt in tree.body
    ] == observed
    assert index.module_namespace_may_be_observed(tree) is any(observed)


def test_namespace_projection_preserves_original_expression_and_fails_closed() -> None:
    source = "if (globals,):\n    pass\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    conditional = tree.body[0]
    assert isinstance(conditional, ast.If)
    synthetic = ast.copy_location(ast.Expr(value=conditional.test), conditional)
    assert index.statement_fact(synthetic) is None
    assert index.module_namespace_may_be_observed(synthetic)
    assert index.module_namespace_may_be_observed(ast.Pass())


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize("future", [False, True])
def test_function_annotation_observation_respects_target_and_future(
    target: tuple[int, int], future: bool
) -> None:
    source = ("from __future__ import annotations\n" if future else "") + (
        "def helper(value: observer()) -> observer():\n    pass\n"
    )
    tree = ast.parse(source)
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    eager = target < (3, 14) and not future
    assert index.module_namespace_may_be_observed(tree.body[-1]) is eager
    calls = [node for node in ast.walk(tree.body[-1]) if isinstance(node, ast.Call)]
    assert len(calls) == 2
    assert all((index.call_fact(call) is not None) is (not future) for call in calls)


@pytest.mark.parametrize(
    "source",
    [
        "value = unknown\nvalue += 1\nresult = len\n",
        "class C(**mapping, marker=len):\n    pass\n",
        "class C(*bases, marker=len):\n    pass\n",
    ],
)
def test_statement_callback_boundary_invalidates_later_binding_reads(
    source: str,
) -> None:
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    read = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Name) and node.id == "len"
    )
    fact = index.expression_fact(read)
    assert fact is not None and fact.binding_invalidated


@pytest.mark.parametrize(
    "source",
    [
        "def helper[globals](value: globals):\n    pass\n",
        "class Helper[globals](globals):\n    pass\n",
        "type Helper[globals] = globals\n",
    ],
)
def test_type_parameter_scopes_shadow_namespace_builtins(source: str) -> None:
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    reads = [
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Name) and node.id == "globals"
    ]
    assert reads
    for read in reads:
        fact = index.expression_fact(read)
        assert fact is not None
        assert fact.binding_is_bound
        assert not identity_fact_may_be(fact.identities, PythonIdentity.BUILTIN_GLOBALS)


@pytest.mark.parametrize("target", [(3, 12), (3, 13)])
@pytest.mark.parametrize("nested", [False, True])
def test_call_reaching_a_nonlocal_deleter_may_leave_the_cell_empty(
    target: tuple[int, int], nested: bool
) -> None:
    # HF-875: the owner's read after `clear()` must keep the unbound identity,
    # so the frontend emits its UnboundLocalError check. A deleter nested one
    # level deeper reaches the cell through the same closed-world fact.
    deleter = (
        "    def clear():\n        nonlocal x\n        del x\n"
        if not nested
        else "    def clear():\n        nonlocal x\n"
        "        def inner():\n            nonlocal x\n            del x\n"
        "        inner()\n"
    )
    source = (
        "def outer():\n"
        "    x = 'value'\n"
        "    before = x\n"
        f"{deleter}"
        "    clear()\n"
        "    after = x\n"
    )
    outer = ast.parse(source).body[0]
    assert isinstance(outer, ast.FunctionDef)
    reads = {
        statement.targets[0].id: statement.value
        for statement in outer.body
        if isinstance(statement, ast.Assign)
        and isinstance(statement.targets[0], ast.Name)
        and isinstance(statement.value, ast.Name)
    }
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    unbound = python_binding_flow.UNBOUND_IDENTITY

    def identities(name: str) -> int:
        fact = index.expression_fact(reads[name])
        assert fact is not None
        return fact.identities

    assert not identities("before") & unbound
    assert identities("after") & unbound


@pytest.mark.parametrize("target", [(3, 12), (3, 13)])
def test_call_without_a_nonlocal_deleter_keeps_the_cell_bound(
    target: tuple[int, int],
) -> None:
    source = (
        "def outer():\n"
        "    x = 'value'\n"
        "    def replace():\n        nonlocal x\n        x = 'other'\n"
        "    replace()\n"
        "    after = x\n"
    )
    outer = ast.parse(source).body[0]
    assert isinstance(outer, ast.FunctionDef)
    after = outer.body[-1]
    assert isinstance(after, ast.Assign)
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    fact = index.expression_fact(after.value)
    assert fact is not None
    assert not fact.identities & python_binding_flow.UNBOUND_IDENTITY


@pytest.mark.parametrize("target", [(3, 12), (3, 13)])
@pytest.mark.parametrize("definition", ["def", "async def"])
def test_eager_annotation_walrus_shadows_module_before_definition(
    target: tuple[int, int], definition: str
) -> None:
    source = (
        "flag = False\n"
        "def outer():\n"
        "    before = flag\n"
        f"    {definition} inner(value: (flag := False)):\n"
        "        pass\n"
        "    return before\n"
    )
    tree = ast.parse(source)
    outer = tree.body[1]
    assert isinstance(outer, ast.FunctionDef)
    before = outer.body[0]
    assert isinstance(before, ast.Assign)
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    scope = next(scope for scope in index.scopes if scope.name == "outer")
    assert "flag" in scope.local_names
    fact = index.expression_fact(before.value)
    assert fact is not None
    assert fact.identities == python_binding_flow.UNBOUND_IDENTITY
    assert fact.result.truth is None
    assert fact.result.evaluation_required


@pytest.mark.parametrize("target", [(3, 12), (3, 13)])
def test_eager_nested_annotation_load_observes_later_closure_rebinding(
    target: tuple[int, int],
) -> None:
    source = (
        "def outer():\n"
        "    flag = False\n"
        "    def nested():\n"
        "        def inner(value: flag):\n"
        "            pass\n"
        "    flag = unknown\n"
        "    return nested\n"
    )
    tree = ast.parse(source)
    inner = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.FunctionDef) and node.name == "inner"
    )
    annotation = inner.args.args[0].annotation
    assert annotation is not None
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    fact = index.expression_fact(annotation)
    assert fact is not None
    assert fact.result.truth is None


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize("future", [False, True])
@pytest.mark.parametrize("generic", [False, True])
def test_ast_only_annotation_declarations_respect_lexical_policy(
    target: tuple[int, int], future: bool, generic: bool
) -> None:
    # ast.parse intentionally accepts annotation walrus nodes that CPython's
    # subsequent compiler rejects for future/deferred/generic annotations.
    # This is a projection test, not a claim that those sources are executable.
    source = ("from __future__ import annotations\n" if future else "") + (
        "def outer():\n"
        f"    def inner{'[T]' if generic else ''}(value: (flag := False)):\n"
        "        pass\n"
    )
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    scope = next(scope for scope in index.scopes if scope.name == "outer")
    assert ("flag" in scope.local_names) is (
        target < (3, 14) and not future and not generic
    )


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize("definition", ["def", "async def"])
@pytest.mark.parametrize("future", [False, True])
def test_generic_defaults_use_enclosing_scope_not_type_parameters(
    target: tuple[int, int], definition: str, future: bool
) -> None:
    source = ("from __future__ import annotations\n" if future else "") + (
        f"T = 'outer'\n{definition} helper[T](value=T, *, keyword=T):\n    return T\n"
    )
    tree = ast.parse(source)
    function = tree.body[-1]
    assert isinstance(function, (ast.FunctionDef, ast.AsyncFunctionDef))
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    for default in (*function.args.defaults, *function.args.kw_defaults):
        assert default is not None
        fact = index.expression_fact(default)
        assert fact is not None
        assert fact.static_value == "outer"
        assert index.scopes[fact.scope_id].kind == "module"
    returned = function.body[0]
    assert isinstance(returned, ast.Return) and returned.value is not None
    result = index.expression_fact(returned.value)
    assert result is not None and result.static_value is None


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize("generic", [False, True])
def test_nested_annotation_dependencies_are_transitive(
    target: tuple[int, int], generic: bool
) -> None:
    source = (
        "def outer():\n"
        "    flag = False\n"
        "    def nested():\n"
        f"        def inner{'[T]' if generic else ''}(value: flag):\n"
        "            pass\n"
        "    flag = unknown\n"
        "    return nested\n"
    )
    tree = ast.parse(source)
    inner = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.FunctionDef) and node.name == "inner"
    )
    annotation = inner.args.args[0].annotation
    assert annotation is not None
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    fact = index.expression_fact(annotation)
    assert fact is not None and fact.result.truth is None


def test_deep_closure_load_observes_rebinding_after_intermediate_definition() -> None:
    source = (
        "def outer():\n"
        "    flag = False\n"
        "    def nested():\n"
        "        def deeper():\n"
        "            return flag\n"
        "        return deeper\n"
        "    flag = unknown\n"
        "    return nested\n"
    )
    tree = ast.parse(source)
    read = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Name)
        and node.id == "flag"
        and isinstance(node.ctx, ast.Load)
    )
    index = analyze_python_source_bindings(source)
    fact = index.expression_fact(read)
    assert fact is not None and fact.result.truth is None


@pytest.mark.parametrize(
    ("body", "lexical", "global_names"),
    [
        (
            "def inner(value):\n    def deep():\n        return value\n    return deep\n",
            set(),
            set(),
        ),
        (
            "def inner():\n    def lexical():\n        return value\n"
            "    def external():\n        global value\n        return value\n",
            {"value"},
            {"value"},
        ),
        (
            "class C:\n    value = False\n    def method(self):\n        return value\n",
            {"value"},
            set(),
        ),
        (
            "class C:\n    result = value\n    value = False\n",
            set(),
            {"value"},
        ),
        (
            "def inner():\n    nonlocal value\n    value = False\n",
            {"value"},
            set(),
        ),
        (
            "result = [item for item in values if predicate(item)]\n",
            {"values", "predicate"},
            set(),
        ),
        (
            "def inner[T](value=external):\n    return T\n",
            {"external"},
            set(),
        ),
    ],
)
def test_dependency_summary_retains_distinct_lexical_and_global_custody(
    body: str, lexical: set[str], global_names: set[str]
) -> None:
    source = "def outer():\n" + "".join(
        "    " + line + "\n" for line in body.splitlines()
    )
    node = ast.parse(source).body[0]
    assert isinstance(node, ast.FunctionDef)
    authority = PythonDependencyAuthority(
        eager_annotations=True, future_annotations=False
    )
    result = authority.summary(node).body
    assert result.lexical == lexical
    assert result.globals == global_names


@pytest.mark.parametrize("eager", [False, True])
@pytest.mark.parametrize("future", [False, True])
@pytest.mark.parametrize("generic", [False, True])
def test_dependency_summary_keeps_annotation_policy_separate_from_body(
    eager: bool, future: bool, generic: bool
) -> None:
    source = (
        "def outer():\n"
        f"    def inner{'[T]' if generic else ''}(value: annotation = default):\n"
        "        return body\n"
    )
    node = ast.parse(source).body[0]
    assert isinstance(node, ast.FunctionDef)
    authority = PythonDependencyAuthority(
        eager_annotations=eager and not future, future_annotations=future
    )
    result = authority.summary(node).body
    assert result.lexical == {"default", "body", *(() if future else ("annotation",))}
    assert not result.globals


@pytest.mark.parametrize("depth", [8, 16, 32])
def test_transitive_dependency_scopes_are_summarized_once(depth: int) -> None:
    source = "".join("    " * level + f"def f{level}():\n" for level in range(depth))
    source += "    " * depth + "return watched\n"
    tree = ast.parse(source)
    root = tree.body[0]
    assert isinstance(root, ast.FunctionDef)
    authority = PythonDependencyAuthority(
        eager_annotations=True, future_annotations=False
    )
    assert authority.summary(root).body.lexical == {"watched"}
    assert len(authority.summaries) == depth
    assert authority.declaration_scans == depth
    visits = authority.node_visits
    assert visits <= 12 * depth
    for node in ast.walk(tree):
        if isinstance(node, ast.FunctionDef):
            authority.summary(node)
            authority.declarations(node)
    assert authority.node_visits == visits
    assert authority.declaration_scans == depth


def test_eager_variable_annotation_observes_assigned_value() -> None:
    source = "globals: globals = 0\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    statement = tree.body[0]
    assert isinstance(statement, ast.AnnAssign)
    fact = index.expression_fact(statement.annotation)
    assert fact is not None and fact.binding_is_bound
    assert not identity_fact_may_be(fact.identities, PythonIdentity.BUILTIN_GLOBALS)
    assert not index.module_namespace_may_be_observed(statement)


@pytest.mark.parametrize("header", ["", "(Base)", "(metaclass=Meta)"])
@pytest.mark.parametrize("global_read", [False, True])
def test_class_preparation_callbacks_precede_body_name_reads(
    header: str, global_read: bool
) -> None:
    source = (
        "flag = False\n"
        f"class Subject{header}:\n"
        + ("    global flag\n" if global_read else "")
        + "    observed = flag\n"
    )
    tree = ast.parse(source)
    statement = tree.body[-1]
    assert isinstance(statement, ast.ClassDef)
    read = statement.body[-1]
    assert isinstance(read, ast.Assign)
    index = analyze_python_source_bindings(source)
    fact = index.expression_fact(read.value)
    assert fact is not None
    if header:
        assert fact.binding_invalidated
        assert not identity_fact_is_exact(fact.identities, PythonIdentity.STATIC_FALSE)
    else:
        assert identity_fact_is_exact(fact.identities, PythonIdentity.STATIC_FALSE)


def test_prepared_mapping_store_delete_do_not_prove_later_lookup_values() -> None:
    source = (
        "class Subject(metaclass=Meta):\n"
        "    value = 1\n"
        "    before = value\n"
        "    del value\n"
        "    after = value\n"
    )
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    subject = tree.body[0]
    assert isinstance(subject, ast.ClassDef)
    for statement in (subject.body[1], subject.body[3]):
        assert isinstance(statement, ast.Assign)
        fact = index.expression_fact(statement.value)
        assert fact is not None and fact.binding_invalidated
        assert fact.static_value is None
        assert fact.identities & OTHER_IDENTITY
        assert fact.effects & python_binding_flow.EXECUTES_ARBITRARY_PYTHON


def test_prepared_namespace_uses_classderef_reads_but_not_deref_writes() -> None:
    scope = python_binding_flow._Scope(
        scope_id=1,
        source=python_node_source_key(ast.parse("class Prepared:\n    pass\n").body[0]),
        parent=None,
        kind="class",
        name="Prepared",
        locals=frozenset({"local"}),
        globals=frozenset({"global_name"}),
        nonlocals=frozenset({"cell"}),
        slots={},
        activation_namespace_stable=True,
        dynamic_class_namespace=True,
    )
    assert scope.namespace_can_call("cell")
    assert not scope.namespace_can_call("cell", write=True)
    assert not scope.namespace_can_call("global_name")
    assert not scope.namespace_can_call("global_name", write=True)
    assert scope.namespace_can_call("local")
    assert scope.namespace_can_call("local", write=True)


def test_plain_class_preserves_explicit_module_binding_writes() -> None:
    source = "class Helper:\n    global len\n    len = 1\nresult = len\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    assignment = tree.body[-1]
    assert isinstance(assignment, ast.Assign)
    fact = index.expression_fact(assignment.value)
    assert fact is not None and fact.binding_is_bound
    assert fact.static_value == 1


@pytest.mark.parametrize("class_global", [False, True])
def test_annotation_namespace_owner_distinguishes_current_and_captured_typeparams(
    class_global: bool,
) -> None:
    analyzer = python_binding_flow._Analyzer(PythonBindingFlowPolicy(), "scope-policy")
    declarations = PythonScopeDeclarations
    empty = frozenset()
    source = ast.parse("T = 0\nclass Prepared:\n    def method[T](value: T): pass\n")
    class_node = source.body[1]
    assert isinstance(class_node, ast.ClassDef)
    function_node = class_node.body[0]
    assert isinstance(function_node, ast.FunctionDef)
    annotation_node = function_node.args.args[0].annotation
    assert annotation_node is not None
    module = analyzer._new_scope(
        parent=None,
        source_node=source,
        kind="module",
        name="module",
        declarations=declarations(frozenset({"T"}), empty, empty),
    )
    analyzer.module_scope = module
    subject = analyzer._new_scope(
        parent=module,
        source_node=class_node,
        kind="class",
        name="Prepared",
        declarations=declarations(
            empty, frozenset({"T"}) if class_global else empty, empty
        ),
    )
    subject.dynamic_class_namespace = True
    parameters = analyzer._new_scope(
        parent=subject,
        source_node=function_node,
        kind="annotation",
        name="type parameters",
        declarations=declarations(frozenset({"T"}), empty, empty),
    )
    annotation = analyzer._new_scope(
        parent=parameters,
        source_node=annotation_node,
        kind="annotation",
        name="deferred annotation",
        declarations=declarations(empty, empty, empty),
    )
    assert parameters.class_namespace_owner() is subject
    assert annotation.class_namespace_owner() is subject
    assert not parameters.namespace_can_call("T")
    assert analyzer._slot_for_name(parameters, "T") == parameters.slots["T"]
    assert annotation.namespace_can_call("T") is (not class_global)
    expected_slot = module.slots["T"] if class_global else parameters.slots["T"]
    assert analyzer._slot_for_name(annotation, "T") == expected_slot
    for current in (parameters, annotation):
        assert not current.namespace_can_call("T", write=True)
        assert current.namespace_can_call("probe")
    function = analyzer._new_scope(
        parent=annotation,
        source_node=function_node,
        kind="function",
        name="ordinary function",
        declarations=declarations(empty, empty, empty),
    )
    assert function.class_namespace_owner() is None
    assert not function.namespace_can_call("probe")
    subject.dynamic_class_namespace = False
    assert not annotation.namespace_can_call("probe")
    assert annotation.namespace_can_call("probe", namespace_tainted=True)
    assert not parameters.namespace_can_call("T", namespace_tainted=True)
    assert annotation.namespace_can_call("T", namespace_tainted=True) is (
        not class_global
    )
    assert not annotation.namespace_can_call(
        "probe", write=True, namespace_tainted=True
    )


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize("class_global", [False, True])
def test_generic_class_annotation_lookup_obeys_versioned_scope_policy(
    target: tuple[int, int],
    class_global: bool,
) -> None:
    source = (
        "T = False\n"
        "class Prepared(metaclass=Meta):\n"
        + ("    global T\n" if class_global else "")
        + "    def helper[T](value: T, other: probe):\n"
        "        pass\n"
    )
    function = next(
        node
        for node in ast.walk(ast.parse(source))
        if isinstance(node, ast.FunctionDef) and node.name == "helper"
    )
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(target_python=target),
    )
    value_annotation = function.args.args[0].annotation
    probe_annotation = function.args.args[1].annotation
    assert value_annotation is not None and probe_annotation is not None
    value = index.expression_fact(value_annotation)
    probe = index.expression_fact(probe_annotation)
    assert value is not None and probe is not None
    callback = python_binding_flow.EXECUTES_ARBITRARY_PYTHON
    # Deferred annotations can execute with foreign activation mappings. A
    # class-level global declaration bypasses classderef, not mapping callbacks.
    assert bool(value.effects & callback) is (target >= (3, 14))
    assert probe.effects & callback
    assert probe.static_value is None
    assert value.static_value is None


def test_prepared_class_nonlocal_stores_target_cell_but_reads_can_call_mapping() -> (
    None
):
    source = (
        "def outer():\n"
        "    cell = False\n"
        "    class Prepared(metaclass=Meta):\n"
        "        nonlocal cell\n"
        "        cell = False\n"
        "        observed = cell\n"
        "        del cell\n"
    )
    subject = next(
        node for node in ast.walk(ast.parse(source)) if isinstance(node, ast.ClassDef)
    )
    index = analyze_python_source_bindings(source)
    read = subject.body[2]
    assert isinstance(read, ast.Assign)
    fact = index.expression_fact(read.value)
    assert fact is not None and fact.static_value is None
    assert fact.effects & python_binding_flow.EXECUTES_ARBITRARY_PYTHON


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize("generic_annotation", [False, True])
def test_initially_plain_class_namespace_key_mutation_enables_lookup_callbacks(
    target: tuple[int, int],
    generic_annotation: bool,
) -> None:
    source = (
        "flag = False\n"
        "class Owner:\n"
        "    global flag\n"
        "    locals()[custom_key] = 'stored'\n"
        "    flag = False\n"
        + (
            "    def helper[T](value: probe):\n        pass\n"
            if generic_annotation
            else "    observed = probe\n"
        )
        + "    after = flag\n"
    )
    tree = ast.parse(source)
    lookup = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Name) and node.id == "probe"
    )
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(target_python=target),
    )
    fact = index.expression_fact(lookup)
    assert fact is not None
    assert fact.effects & python_binding_flow.EXECUTES_ARBITRARY_PYTHON
    if not generic_annotation or target < (3, 14):
        subject = tree.body[1]
        assert isinstance(subject, ast.ClassDef)
        after = subject.body[-1]
        assert isinstance(after, ast.Assign)
        after_fact = index.expression_fact(after.value)
        assert after_fact is not None
        assert not identity_fact_is_exact(
            after_fact.identities, PythonIdentity.STATIC_FALSE
        )


@pytest.mark.parametrize(
    ("source", "name", "expected"),
    [
        ("result = len\n", "len", [False]),
        ("from ext import *\nlen\n", "len", [True]),
        ("before = len\nfrom ext import *\nafter = len\n", "len", [False, True]),
        ("array = 1\nfrom ext import *\nresult = array\n", "array", [True]),
        ("from ext import *\narray = 1\nresult = array\n", "array", [True]),
        ("array = 1\ncallback()\nresult = array\n", "array", [True]),
        (
            "array = 1\nif flag:\n    from ext import *\nresult = array\n",
            "array",
            [True],
        ),
        ("from ext import *\ndef f(array):\n    return array\n", "array", [False]),
        (
            "from ext import *\ndef f(array):\n    def g():\n        return array\n    return g\n",
            "array",
            [False],
        ),
        (
            "from ext import *\ndef f():\n    global array\n    return array\n",
            "array",
            [True],
        ),
        ("from ext import *\nresult = [array for array in (1, 2)]\n", "array", [False]),
    ],
)
def test_name_binding_invalidation_is_source_ordered_and_scope_aware(
    source: str, name: str, expected: list[bool]
) -> None:
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source, policy=NO_FRAME_LOCALS_WRITER)
    reads = sorted(
        (
            node
            for node in ast.walk(tree)
            if isinstance(node, ast.Name)
            and isinstance(node.ctx, ast.Load)
            and node.id == name
        ),
        key=lambda node: (node.lineno, node.col_offset),
    )
    facts = [index.expression_fact(node) for node in reads]
    assert all(fact is not None for fact in facts)
    assert [fact.binding_invalidated for fact in facts if fact is not None] == expected


@pytest.mark.parametrize(
    ("source", "bound"),
    [
        ("abs(-1)\n", False),
        ("def f(abs):\n    return abs(-1)\n", True),
        ("def f():\n    abs(-1)\n    abs = replacement\n", True),
        ("abs = replacement\nabs(-1)\n", True),
        ("abs = replacement\ndel abs\nabs(-1)\n", True),
        ("abs = 0\ndel abs\nabs(-1)\n", False),
    ],
)
def test_builtin_shadowing_uses_binding_authority(source: str, bound: bool) -> None:
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    call = next(node for node in ast.walk(tree) if isinstance(node, ast.Call))
    fact = index.expression_fact(call.func)
    assert fact is not None
    assert fact.binding_is_bound is bound


@pytest.mark.parametrize("scope_kind", ["module", "class"])
@pytest.mark.parametrize(
    ("name", "assigned", "builtin_identity"),
    [
        ("len", "'shadow'", PythonIdentity.BUILTIN_LEN),
        ("unknown_builtin_name", "()", None),
    ],
)
def test_partial_namespace_binding_projects_builtin_fallback_on_normal_load(
    scope_kind: str,
    name: str,
    assigned: str,
    builtin_identity: PythonIdentity | None,
) -> None:
    body = f"if flag is None:\n    {name} = {assigned}\nresult = {name}\n"
    source = (
        body
        if scope_kind == "module"
        else "class Owner:\n" + "".join(f"    {line}\n" for line in body.splitlines())
    )
    tree = ast.parse(source)
    owner = tree.body[0] if scope_kind == "class" else None
    assignment = owner.body[-1] if isinstance(owner, ast.ClassDef) else tree.body[-1]
    assert isinstance(assignment, ast.Assign)
    index = analyze_python_source_bindings(source)
    fact = index.expression_fact(assignment.value)
    assert fact is not None
    assert has_unknown_shape(index.expression_result(assignment.value))
    if builtin_identity is None:
        assert fact.identities & OTHER_IDENTITY
        assert fact.identities & int(PythonIdentity.UNBOUND)
    else:
        assert fact.identities & int(builtin_identity)
        assert not fact.identities & int(PythonIdentity.UNBOUND)


@pytest.mark.parametrize(
    ("source", "foreign_cell"),
    [
        (
            "def read(flag):\n"
            "    if flag is None:\n"
            "        value = ()\n"
            "    return value\n",
            False,
        ),
        (
            "def outer(flag):\n"
            "    if flag is None:\n"
            "        value = ()\n"
            "    def read():\n"
            "        return value\n"
            "    return read\n",
            True,
        ),
        (
            "def outer(flag):\n"
            "    if flag is None:\n"
            "        value = ()\n"
            "    def read():\n"
            "        nonlocal value\n"
            "        return value\n"
            "    return read\n",
            True,
        ),
        (
            "def read(flag):\n"
            "    if flag is None:\n"
            "        unknown_builtin_name = ()\n"
            "    return unknown_builtin_name\n",
            False,
        ),
    ],
)
def test_partial_lexical_cell_absence_raises_without_builtin_fallback(
    source: str,
    foreign_cell: bool,
) -> None:
    tree = ast.parse(source)
    returned = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Return)
        and isinstance(node.value, ast.Name)
        and node.value.id in {"value", "unknown_builtin_name"}
    )
    assert isinstance(returned.value, ast.Name)
    index = analyze_python_source_bindings(source)
    fact = index.expression_fact(returned.value)
    assert fact is not None
    result = index.expression_result(returned.value)
    assert fact.identities & int(PythonIdentity.UNBOUND)
    assert fact.name_lookup == "lexical"
    if foreign_cell:
        # FunctionType can supply an arbitrary compatible closure cell; the
        # lexical slot still must not fall through to builtin lookup.
        assert has_unknown_shape(result)
        assert fact.identities & OTHER_IDENTITY
    else:
        assert result.kind == "tuple"
        assert result.items == ()
        assert not result.release_may_call
        # Coarse identity alternatives include OTHER for inert values. Normal
        # result shape remains exact; absence is a lexical exception, not a
        # callback-invalidated namespace lookup or builtin fallback.
        assert not fact.binding_invalidated


def test_class_preparation_and_nested_activation_widen_captured_payload() -> None:
    source = (
        "def outer():\n"
        "    value = ()\n"
        "    direct = value\n"
        "    class Inline:\n"
        "        observed = value\n"
        "    def nested():\n"
        "        return value\n"
        "    return direct, Inline, nested\n"
    )
    tree = ast.parse(source)
    reads = sorted(
        (
            node
            for node in ast.walk(tree)
            if isinstance(node, ast.Name)
            and isinstance(node.ctx, ast.Load)
            and node.id == "value"
        ),
        key=lambda node: node.lineno,
    )
    assert len(reads) == 3
    index = analyze_python_source_bindings(source)
    direct_result, inline_result, nested_result = (
        index.expression_result(read) for read in reads
    )
    assert direct_result.kind == "tuple"
    assert direct_result.items == ()
    assert not direct_result.release_may_call
    # Foreign __build_class__/metaclass preparation can supply a mapping whose
    # value takes precedence over the enclosing activation's closure cell.
    assert has_unknown_shape(inline_result)
    inline_fact = index.expression_fact(reads[1])
    assert inline_fact is not None and inline_fact.name_lookup == "class_lexical"
    assert has_unknown_shape(nested_result)
    nested_fact = index.expression_fact(reads[2])
    assert nested_fact is not None
    assert nested_fact.identities & OTHER_IDENTITY
    # FunctionType may also supply a compatible empty cell, so a free read
    # retains its NameError path even when the source-created closure was bound.
    assert nested_fact.identities & int(PythonIdentity.UNBOUND)

    import builtins
    from types import FunctionType

    class PreparedNamespace(type):
        @classmethod
        def __prepare__(metaclass, name, bases):
            return {"value": "prepared namespace"}

    def build_class(body, name):
        return builtins.__build_class__(body, name, metaclass=PreparedNamespace)

    namespace = {}
    exec(source, namespace)
    rebound = FunctionType(
        namespace["outer"].__code__,
        {"__name__": "probe", "__builtins__": {"__build_class__": build_class}},
    )
    direct, inline, nested = rebound()
    assert direct == ()
    assert inline.observed == "prepared namespace"
    assert nested() == ()


@pytest.mark.parametrize(
    "expression", ["(value for _ in value)", "[value for _ in value]"]
)
def test_comprehension_activation_separates_first_iterator_from_captured_body(
    expression: str,
) -> None:
    source = f"def outer():\n    value = (None,)\n    return {expression}\n"
    tree = ast.parse(source)
    comprehension = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, (ast.GeneratorExp, ast.ListComp))
    )
    index = analyze_python_source_bindings(source)
    first = index.expression_result(comprehension.generators[0].iter)
    assert first.kind == "tuple" and first.length == 1
    body = index.expression_result(comprehension.elt)
    fact = index.expression_fact(comprehension.elt)
    assert fact is not None
    if isinstance(comprehension, ast.GeneratorExp):
        assert has_unknown_shape(body)
        assert fact.identities & OTHER_IDENTITY
        assert fact.identities & int(PythonIdentity.UNBOUND)
    else:
        assert body == first
        assert not fact.binding_invalidated


def test_generator_target_is_current_activation_local_not_foreign_cell() -> None:
    source = "def outer():\n    value = ()\n    return (value for value in (None,))\n"
    tree = ast.parse(source)
    comprehension = next(
        node for node in ast.walk(tree) if isinstance(node, ast.GeneratorExp)
    )
    index = analyze_python_source_bindings(source)
    fact = index.expression_fact(comprehension.elt)
    assert fact is not None and fact.binding_is_bound
    assert not fact.identities & int(PythonIdentity.UNBOUND)
    assert not fact.binding_invalidated


def test_nonlocal_write_releases_foreign_cell_before_reading_its_new_value() -> None:
    source = (
        "def outer():\n"
        "    value = foreign\n"
        "    def nested():\n"
        "        nonlocal value\n"
        "        value = ()\n"
        "        return value\n"
        "    return nested\n"
    )
    tree = ast.parse(source)
    returned = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Return)
        and isinstance(node.value, ast.Name)
        and node.value.id == "value"
    )
    assert isinstance(returned.value, ast.Name)
    index = analyze_python_source_bindings(source)
    fact = index.expression_fact(returned.value)
    result = index.expression_result(returned.value)
    assert fact is not None
    assert fact.identities & OTHER_IDENTITY
    assert fact.binding_invalidated
    assert has_unknown_shape(result)

    # STORE_DEREF publishes first; releasing the arbitrary old cell value can
    # overwrite it again. A strong write is not a callback-free lifetime proof.
    namespace = {"foreign": None}
    exec(source, namespace)
    nested = namespace["outer"]()
    cell = nested.__closure__[0]

    class ReplaceOnRelease:
        def __del__(self):
            cell.cell_contents = "reentered"

    cell.cell_contents = ReplaceOnRelease()
    assert nested() == "reentered"


@pytest.mark.parametrize("branch_count", [2, 3, 4])
def test_conditional_binding_join_preserves_clean_bound_and_pristine_unbound_paths(
    branch_count: int,
) -> None:
    pool = python_binding_flow._StatePool()
    pool.set_taint_domain(1)
    branches = [0]
    for _ in range(branch_count - 1):
        tainted = pool.taint_exposed_bindings(branches[-1])
        branches.append(pool.set_binding(tainted, 0, int(PythonIdentity.USER_FUNCTION)))
    joined = pool.join(*branches)
    assert pool.binding(joined, 0) == int(
        PythonIdentity.USER_FUNCTION | PythonIdentity.UNBOUND
    )
    assert pool._binding_resolution(joined, 0).clean
    tainted_unbound = pool.taint_exposed_bindings(0)
    unsafe_join = pool.join(*branches[1:], tainted_unbound)
    assert not pool._binding_resolution(unsafe_join, 0).clean


@pytest.mark.parametrize("branch_count", [2, 4])
def test_binding_result_join_treats_absence_as_no_normal_value(
    branch_count: int,
) -> None:
    pool = python_binding_flow._StatePool()
    exact = StaticExpressionResult.scalar("stable")
    bound = pool.set_binding(
        0,
        0,
        int(PythonIdentity.USER_FUNCTION),
        static_value="stable",
        result=exact,
    )
    absent = [0]
    for slot in range(1, branch_count - 1):
        absent.append(
            pool.set_binding(
                0,
                slot,
                int(PythonIdentity.INERT_VALUE),
                result=StaticExpressionResult.scalar(slot),
            )
        )

    joined = pool.join(bound, *absent)
    assert pool.binding(joined, 0) == int(
        PythonIdentity.USER_FUNCTION | PythonIdentity.UNBOUND
    )
    assert pool.static_value(joined, 0) == "stable"
    assert pool.result(joined, 0) == exact


@pytest.mark.parametrize("branch_count", [2, 4])
def test_binding_result_join_keeps_bound_unknown_alternatives_widening(
    branch_count: int,
) -> None:
    pool = python_binding_flow._StatePool()
    exact = StaticExpressionResult.scalar("stable")
    bound = pool.set_binding(
        0,
        0,
        int(PythonIdentity.USER_FUNCTION),
        static_value="stable",
        result=exact,
    )
    unknown = pool.set_binding(0, 0, OTHER_IDENTITY)
    branches = [bound, unknown]
    for slot in range(1, branch_count - 1):
        branches.append(
            pool.set_binding(
                0,
                slot,
                int(PythonIdentity.INERT_VALUE),
                result=StaticExpressionResult.scalar(slot),
            )
        )

    joined = pool.join(*branches)
    assert pool.static_value(joined, 0) is None
    assert has_unknown_shape(pool.result(joined, 0))


def test_callback_capable_method_keeps_binding_invalidated() -> None:
    source = "items = [1]\nitems.extend(source)\nresult = items\n"
    tree = ast.parse(source)
    result_statement = tree.body[-1]
    assert isinstance(result_statement, ast.Assign)
    fact = analyze_python_source_bindings(source).expression_fact(
        result_statement.value
    )

    assert fact is not None
    assert fact.binding_invalidated
    assert has_unknown_shape(fact.result)


def test_append_retains_nested_argument_until_receiver_drop() -> None:
    source = (
        "def run(payload):\n"
        "    items = []\n"
        "    items.append([payload])\n"
        "    items\n"
        "    payload = None\n"
        "    items = None\n"
    )
    tree = ast.parse(source)
    function = tree.body[0]
    assert isinstance(function, ast.FunctionDef)
    append_statement = function.body[1]
    result_statement = function.body[-3]
    drop_statement = function.body[-1]
    assert isinstance(append_statement, ast.Expr)
    assert isinstance(append_statement.value, ast.Call)
    assert isinstance(result_statement, ast.Expr)
    assert isinstance(drop_statement, ast.Assign)
    index = analyze_python_source_bindings(source)
    call_fact = index.call_fact(append_statement.value)
    result_fact = index.expression_fact(result_statement.value)
    drop_fact = index.statement_fact(drop_statement)

    assert call_fact is not None
    assert not call_fact.cleanup_effects & python_binding_flow.RUNS_FINALIZER
    assert result_fact is not None
    assert not result_fact.binding_invalidated
    assert result_fact.result.kind == "list"
    assert result_fact.result.release_may_call
    assert drop_fact is not None
    assert drop_fact.effects & python_binding_flow.RUNS_FINALIZER


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        ("array = 0\nif flag:\n    result = array\n", [True]),
        ("array = 0\nif flag is not None:\n    result = array\n", [False]),
        ("array = 0\nresult = array if flag else 1\n", [True]),
        ("array = 0\nresult = flag and array\n", [True]),
        ("array = 0\nresult = flag or array\n", [True]),
        ("array = 0\nwhile flag:\n    result = array\n    break\n", [True]),
        ("array = 0\nassert flag, array\n", [True]),
        ("array = 0\nresult = [array for item in (1,) if flag]\n", [True]),
        (
            "array = 0\nmatch subject:\n    case _ if flag:\n        result = array\n",
            [True],
        ),
        ("if flag:\n    array = 1\nelse:\n    array = 2\nresult = array\n", [True]),
        ("result = (array := 1) if flag else (array := 2)\nresult = array\n", [True]),
        (
            "array = 0\nif flag is None:\n    array = 1\nelse:\n    array = 2\nresult = array\n",
            [False],
        ),
    ],
)
def test_truth_callbacks_precede_branch_consumers_and_not_clean_rebindings(
    source: str, expected: list[bool]
) -> None:
    index = analyze_python_source_bindings(source)
    reads = sorted(
        (
            node
            for node in ast.walk(ast.parse(source))
            if isinstance(node, ast.Name)
            and isinstance(node.ctx, ast.Load)
            and node.id == "array"
        ),
        key=lambda node: (node.lineno, node.col_offset),
    )
    facts = [index.expression_fact(node) for node in reads]
    assert all(fact is not None for fact in facts)
    assert [fact.binding_invalidated for fact in facts if fact is not None] == expected


def test_synthetic_node_key_cache_retains_identity_against_id_reuse() -> None:
    analyzer = python_binding_flow._Analyzer(PythonBindingFlowPolicy(), "synthetic")
    first = ast.Name(id="first", lineno=1, col_offset=0)
    first_identity = id(first)
    first_key = analyzer._node_key(first)
    retained = weakref.ref(first)

    del first
    gc.collect()

    retained_node = retained()
    assert retained_node is not None
    assert retained_node in analyzer._node_keys
    second = ast.Name(id="second", lineno=2, col_offset=0)
    assert id(second) != first_identity
    assert analyzer._node_key(second) != first_key


def test_persistent_binding_tree_grows_and_joins_across_radix_boundaries() -> None:
    pool = python_binding_flow._StatePool()
    chunks_per_fixed_depth = 1 << (python_binding_flow._BINDING_TREE_SHIFT * 3)
    chunk_size = python_binding_flow._BINDING_CHUNK_SIZE
    below = (chunks_per_fixed_depth - 1) * chunk_size
    boundary = chunks_per_fixed_depth * chunk_size
    above = (chunks_per_fixed_depth + 1) * chunk_size
    import_module = int(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    dunder_import = int(PythonIdentity.BUILTINS_IMPORT)

    left = pool.set_binding(0, below, import_module)
    left = pool.set_binding(left, boundary, dunder_import)
    right = pool.set_binding(0, above, import_module)
    joined = pool.join(left, right)

    assert pool.binding(left, below) == import_module
    assert pool.binding(left, boundary) == dunder_import
    assert pool.binding(right, above) == import_module
    assert pool.binding(joined, below) & import_module
    assert pool.binding(joined, boundary) & dunder_import
    assert pool.binding(joined, above) & import_module


def test_binding_history_diff_visits_only_changed_trie_branches() -> None:
    pool = python_binding_flow._StatePool()
    chunk_size = python_binding_flow._BINDING_CHUNK_SIZE
    far_chunk = (1 << (python_binding_flow._BINDING_TREE_SHIFT * 4)) - 1
    far_slot = far_chunk * chunk_size
    import_module = int(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    dunder_import = int(PythonIdentity.BUILTINS_IMPORT)
    base = pool.set_binding(0, 0, import_module)
    base = pool.set_binding(base, far_slot, import_module)
    left = pool.set_binding(base, 0, dunder_import)
    right = pool.set_binding(base, far_slot, dunder_import)
    joined = pool.join(left, right)

    assert pool.changed_slots_between(base, joined) == (0, far_slot)
    assert pool.structural_diff_shared_skips > 0
    assert pool.structural_diff_node_visits < far_chunk.bit_length() * 4


def _identity_on_line(source: str, line: int, identity: PythonIdentity) -> bool:
    index = analyze_python_source_bindings(source)
    return any(
        fact.node[0] == line and identity_fact_is_exact(fact.identities, identity)
        for fact in index.expressions
    )


def test_alias_chain_preserves_exact_import_module_identity() -> None:
    call = _last_call(
        "import importlib as loader\nload = loader.import_module\nload('pkg.leaf')\n"
    )
    assert call.callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    assert not call.callee_identities & OTHER_IDENTITY


@pytest.mark.parametrize(
    "source",
    (
        "def deferred():\n"
        "    load('pkg.module_late')\n"
        "from importlib import import_module as load\n",
        "def outer():\n"
        "    def deferred():\n"
        "        load('pkg.enclosing_late')\n"
        "    from importlib import import_module as load\n",
        "def outer():\n"
        "    class DeferredOwner:\n"
        "        def load_later(self):\n"
        "            load('pkg.class_enclosing_late')\n"
        "    from importlib import import_module as load\n",
        "from importlib import import_module as load\n"
        "def outer():\n"
        "    load = print\n"
        "    def deferred():\n"
        "        global load\n"
        "        load('pkg.global')\n",
    ),
)
def test_deferred_import_aliases_use_future_canonical_scope_state(
    source: str,
) -> None:
    call = _last_call(source)
    assert call.possible_import_call_kinds() == ("import_module",)


def test_local_parameter_does_not_inherit_outer_import_identity() -> None:
    call = _last_call(
        "from importlib import import_module as load\n"
        "def deferred(load):\n"
        "    load('pkg.not_imported')\n"
    )
    assert call.possible_import_call_kinds() == ()


@pytest.mark.parametrize(
    "source",
    [
        "import importlib.util as util\nutil.find_spec('pkg.leaf')\n",
        "import importlib\nimportlib.util.find_spec('pkg.leaf')\n",
        "from importlib.util import find_spec as find\nfind('pkg.leaf')\n",
    ],
)
def test_find_spec_forms_share_exact_identity(source: str) -> None:
    call = _last_call(source)
    assert call.callee_is(PythonIdentity.IMPORTLIB_FIND_SPEC)


def test_find_spec_member_rebinding_invalidates_all_aliases() -> None:
    call = _last_call(
        "import importlib.util as util\n"
        "alias = util\n"
        "alias.find_spec = replacement\n"
        "util.find_spec('pkg.leaf')\n"
    )
    assert call.callee_identities == OTHER_IDENTITY


def test_intrinsic_require_alias_has_one_exact_binding_identity() -> None:
    index = analyze_python_source_bindings(
        "from _intrinsics import require_intrinsic as require\n"
        "require('molt_demo', globals())\n"
    )
    call = next(fact for fact in index.calls if fact.node[1] == 0)
    assert call.callee_is(PythonIdentity.INTRINSICS_REQUIRE)


@pytest.mark.parametrize(
    "platform,os_name",
    [("linux", "posix"), ("darwin", "posix"), ("win32", "nt"), ("wasi", "posix")],
)
@pytest.mark.parametrize("intrinsic", ["molt_sys_platform", "molt_os_name"])
def test_immutable_target_intrinsic_returns_actual_target_value(
    platform: str, os_name: str, intrinsic: str
) -> None:
    expected = platform if intrinsic == "molt_sys_platform" else os_name
    source = (
        "from _intrinsics import require_intrinsic as take\n"
        f"if take({intrinsic!r})() == {expected!r}:\n    selected = 1\n"
    )
    tree = ast.parse(source)
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_sys_platform=platform)
    )
    condition = tree.body[1].test
    result = index.expression_result(condition.left)
    assert result.value_known and result.value == expected
    assert result.evaluation_required
    decision = index.expression_result(condition)
    assert decision.truth is True and decision.evaluation_required
    call = index.call_fact(condition.left)
    assert call is not None
    assert call.callee_is(
        PythonIdentity.INTRINSIC_SYS_PLATFORM
        if intrinsic == "molt_sys_platform"
        else PythonIdentity.INTRINSIC_OS_NAME
    )
    # The acquisition keeps its callback boundary even with a known result.
    acquisition = index.call_fact(condition.left.func)
    assert acquisition is not None
    assert acquisition.effects & PRESERVES_IMPORT_STATE_FORBIDDEN_EFFECTS


@pytest.mark.parametrize(
    "acquisition",
    [
        "take('molt_sys_platform')",
        "take(name='molt_sys_platform')",
        "take('molt_sys_platform', None)",
        "take(namespace=None, name='molt_sys_platform')",
    ],
)
def test_immutable_target_reader_identity_flows_through_captured_alias(acquisition):
    source = (
        "from _intrinsics import require_intrinsic as take\n"
        f"reader = {acquisition}\nalias = reader\n"
        "if alias() == 'win32':\n    selected = 1\n"
    )
    # The existing closed graph premise protects aliases from unrelated calls;
    # the fact does not grant a new namespace or lifetime exemption.
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            target_sys_platform="linux",
            foreign_namespace_writes=(),
            callback_member_writes=0,
        ),
    )
    condition = ast.parse(source).body[-1].test
    assert index.expression_result(condition).truth is False
    assert index.expression_result(condition).evaluation_required


@pytest.mark.parametrize(
    "prefix,query",
    [
        ("take = replacement\n", "take('molt_sys_platform')()"),
        ("observer()\n", "take('molt_sys_platform')()"),
        ("globals().update(values)\n", "take('molt_sys_platform')()"),
        ("", "take(unknown)()"),
        ("", "take()()"),
        ("", "take('molt_sys_platform', None, None)()"),
        ("", "take('molt_sys_platform', name='molt_os_name')()"),
        ("", "take('molt_sys_platform', other=None)()"),
        ("", "take(*values)()"),
        ("", "take(**values)()"),
        ("", "take('molt_sys_hexversion')()"),
        ("", "take('molt_sys_platform')(1)"),
        ("", "take('molt_sys_platform')(unexpected=1)"),
        ("reader=take('molt_sys_platform')\nreader=replacement\n", "reader()"),
    ],
)
def test_immutable_target_property_does_not_override_unknown_or_invalid_call(
    prefix, query
):
    source = (
        "from _intrinsics import require_intrinsic as take\n"
        + prefix
        + f"if {query} == 'win32':\n    selected = 1\n"
    )
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_sys_platform="linux")
    )
    condition = ast.parse(source).body[-1].test
    assert index.expression_result(condition).truth is None


@pytest.mark.parametrize(
    "imports",
    [
        "from _intrinsics import load_intrinsic as take",
        "from foreign import require_intrinsic as take",
        "def take(name):\n    return lambda: 'win32'",
    ],
)
def test_target_property_fact_requires_canonical_acquisition_identity(imports):
    source = imports + "\nif take('molt_sys_platform')() == 'win32':\n    pass\n"
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_sys_platform="linux")
    )
    assert index.expression_result(ast.parse(source).body[-1].test).truth is None


def test_target_property_requires_known_target_and_ignores_mutable_sys_member():
    source = (
        "from _intrinsics import require_intrinsic as take\n"
        "reader=take('molt_sys_platform')\nimport sys\n"
        "sys.platform='win32'\nif reader() == 'linux':\n    pass\n"
    )
    condition = ast.parse(source).body[-1].test
    policy = PythonBindingPolicy(foreign_namespace_writes=(), callback_member_writes=0)
    unknown = analyze_python_source_bindings(source, policy=policy)
    assert unknown.expression_result(condition).truth is None
    known = analyze_python_source_bindings(
        source, policy=replace(policy, target_sys_platform="linux")
    )
    assert known.expression_result(condition).truth is True
    assert known.expression_result(condition).evaluation_required


@pytest.mark.parametrize(
    "conditional",
    [
        "if flag:\n    importlib = replacement\n",
        "for item in items:\n    importlib = replacement\n",
        "while flag:\n    importlib = replacement\n",
        "try:\n    importlib = replacement\nexcept Exception:\n    pass\n",
        "match token:\n    case 1:\n        importlib = replacement\n",
    ],
)
def test_control_flow_join_retains_both_canonical_and_shadowed_identity(
    conditional: str,
) -> None:
    call = _last_call(
        f"import importlib\n{conditional}importlib.import_module('pkg.leaf')\n"
    )
    assert call.callee_may_be(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    assert call.callee_identities & OTHER_IDENTITY
    assert not call.callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)


def test_statically_dead_branch_does_not_manufacture_possible_shadow() -> None:
    call = _last_call(
        "import importlib\n"
        "if False:\n"
        "    importlib = replacement\n"
        "importlib.import_module('pkg.leaf')\n"
    )
    assert call.callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)


@pytest.mark.parametrize(
    "expression",
    [
        "False and importlib.import_module('pkg.dead')",
        "True or importlib.import_module('pkg.dead')",
    ],
)
def test_boolean_short_circuit_does_not_index_dead_call(expression: str) -> None:
    index = analyze_python_source_bindings(f"import importlib\n{expression}\n")
    assert index.calls == ()


def test_unconditional_member_rebinding_removes_canonical_identity() -> None:
    call = _last_call(
        "import importlib\n"
        "importlib.import_module = replacement\n"
        "importlib.import_module('pkg.leaf')\n"
    )
    assert call.callee_identities == OTHER_IDENTITY


def test_conditional_member_rebinding_is_possible_not_definite() -> None:
    call = _last_call(
        "import importlib\n"
        "if flag:\n"
        "    importlib.import_module = replacement\n"
        "importlib.import_module('pkg.leaf')\n"
    )
    assert call.callee_may_be(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    assert call.callee_identities & OTHER_IDENTITY


def test_function_parameter_shadows_outer_importlib_for_whole_scope() -> None:
    call = _last_call(
        "import importlib\n"
        "def load(importlib):\n"
        "    return importlib.import_module('pkg.leaf')\n"
    )
    assert call.callee_identities == OTHER_IDENTITY


def test_deferred_function_retains_import_dependency_not_activation_identity() -> None:
    call = _last_call(
        "import importlib\n"
        "def load():\n"
        "    return importlib.import_module('pkg.leaf')\n"
    )
    assert call.callee_may_be(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    assert call.callee_identities & OTHER_IDENTITY
    immediate = _last_call("import importlib\nimportlib.import_module('pkg.leaf')\n")
    assert immediate.callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        ("receiver().attribute += rhs()\n", ["receiver", "rhs"]),
        ("receiver()[index()] += rhs()\n", ["receiver", "index", "rhs"]),
    ],
)
def test_augmented_member_assignment_evaluates_target_once(
    source: str, expected: list[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    observed: list[str] = []
    original = python_binding_flow._Analyzer.eval_expr

    def record(
        analyzer: python_binding_flow._Analyzer,
        node: ast.expr,
        state_id: int,
        scope: python_binding_flow._Scope,
    ) -> python_binding_flow._ExpressionResult:
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name):
            observed.append(node.func.id)
        return original(analyzer, node, state_id, scope)

    monkeypatch.setattr(python_binding_flow._Analyzer, "eval_expr", record)
    analyzer = python_binding_flow._Analyzer(
        PythonBindingFlowPolicy(), "target-custody"
    )
    analyzer.analyze(ast.parse(source))
    assert observed == expected


def test_nested_closure_retains_import_dependency_not_foreign_import_identity() -> None:
    call = _last_call(
        "def outer():\n"
        "    import importlib\n"
        "    def load():\n"
        "        return importlib.import_module('pkg.leaf')\n"
        "    return load\n"
    )
    # The closure retains the acquired object, but the outer function's import
    # hook belongs to its activation and need not return canonical importlib.
    assert call.callee_may_be(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    assert call.callee_identities & OTHER_IDENTITY


def test_global_binding_obeys_source_order_inside_function() -> None:
    call = _last_call(
        "import importlib\n"
        "def load(flag):\n"
        "    global importlib\n"
        "    if flag:\n"
        "        importlib = replacement\n"
        "    return importlib.import_module('pkg.leaf')\n"
    )
    assert call.callee_may_be(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    assert call.callee_identities & OTHER_IDENTITY


def test_nonlocal_binding_obeys_source_order_inside_nested_function() -> None:
    call = _last_call(
        "def outer():\n"
        "    import importlib\n"
        "    def load(flag):\n"
        "        nonlocal importlib\n"
        "        if flag:\n"
        "            importlib = replacement\n"
        "        return importlib.import_module('pkg.leaf')\n"
        "    return load\n"
    )
    assert call.callee_may_be(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    assert call.callee_identities & OTHER_IDENTITY


def test_module_spec_alias_and_constructor_result_are_tracked() -> None:
    call = _last_call(
        "from importlib.machinery import ModuleSpec as Spec\n"
        "Alias = Spec\n"
        "value = Alias('pkg.leaf', None)\n"
    )
    assert call.callee_is(PythonIdentity.MODULE_SPEC_CLASS)
    assert identity_fact_is_exact(
        call.result_identities, PythonIdentity.MODULE_SPEC_INSTANCE
    )


def test_module_spec_member_mutation_invalidates_all_aliases() -> None:
    call = _last_call(
        "import importlib.machinery as machinery\n"
        "alias = machinery\n"
        "alias.ModuleSpec = replacement\n"
        "value = machinery.ModuleSpec('pkg.leaf', None)\n"
    )
    assert call.callee_identities == OTHER_IDENTITY


def test_globals_and_frame_capabilities_share_exact_identities() -> None:
    source = (
        "import sys\n"
        "import inspect\n"
        "global_map = globals()\n"
        "module = sys.modules[__name__]\n"
        "frame = inspect.currentframe()\n"
        "frame_globals = frame.f_globals\n"
        "def local():\n"
        "    pass\n"
        "function_globals = local.__globals__\n"
    )
    assert _identity_on_line(source, 3, PythonIdentity.CURRENT_GLOBALS)
    cache_read = next(
        fact
        for fact in analyze_python_source_bindings(source).expressions
        if fact.node[0] == 4 and fact.node[-1] == "Subscript"
    )
    assert identity_fact_may_be(cache_read.identities, PythonIdentity.CURRENT_MODULE)
    assert cache_read.identities & OTHER_IDENTITY
    assert cache_read.result.source_origins == frozenset({cache_read.node})
    assert _identity_on_line(source, 5, PythonIdentity.CURRENT_FRAME)
    assert _identity_on_line(source, 6, PythonIdentity.CURRENT_GLOBALS)
    assert _identity_on_line(source, 9, PythonIdentity.CURRENT_GLOBALS)


def test_setattr_and_exec_invalidate_import_identity_without_losing_possibility() -> (
    None
):
    setattr_call = _last_call(
        "import importlib\n"
        "setattr(importlib, 'import_module', replacement)\n"
        "importlib.import_module('pkg.leaf')\n"
    )
    assert setattr_call.callee_identities == OTHER_IDENTITY

    exec_call = _last_call(
        "import importlib\nexec(source)\nimportlib.import_module('pkg.leaf')\n"
    )
    assert exec_call.callee_may_be(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    assert exec_call.callee_identities & OTHER_IDENTITY


@pytest.mark.parametrize(
    "mutation",
    [
        "globals()['importlib'] = replacement\n",
        "vars()['importlib'] = replacement\n",
        (
            "import inspect\n"
            "inspect.currentframe().f_globals['importlib'] = replacement\n"
        ),
    ],
)
def test_global_and_frame_reflection_uses_definite_replacement(mutation: str) -> None:
    call = _last_call(
        f"import importlib\n{mutation}importlib.import_module('pkg.leaf')\n"
    )
    direct = _last_call(
        "import importlib\nimportlib = replacement\nimportlib.import_module('pkg.leaf')\n"
    )
    assert call.callee_identities == direct.callee_identities == OTHER_IDENTITY


def test_builtins_import_alias_and_member_mutation_share_one_authority() -> None:
    exact = _last_call("from builtins import __import__ as load\nload('pkg.leaf')\n")
    assert exact.callee_is(PythonIdentity.BUILTINS_IMPORT)

    mutated = _last_call(
        "import builtins\nbuiltins.__import__ = replacement\n__import__('pkg.leaf')\n"
    )
    assert mutated.callee_identities == OTHER_IDENTITY


def test_import_hook_mutation_downgrades_later_standard_import_to_possible() -> None:
    call = _last_call(
        "import sys\n"
        "sys.meta_path = hooks\n"
        "import importlib\n"
        "importlib.import_module('pkg.leaf')\n"
    )
    assert call.callee_may_be(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    assert call.callee_identities & OTHER_IDENTITY


def test_reference_release_callbacks_poison_exposed_global_bindings() -> None:
    call = _last_call(
        "import importlib\n"
        "owned = arbitrary\n"
        "owned = 1\n"
        "importlib.import_module('pkg.leaf')\n"
    )
    assert call.callee_may_be(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    assert call.callee_identities & OTHER_IDENTITY


def test_import_calls_fail_preserves_import_state_capability() -> None:
    call = _last_call(
        "from importlib import import_module\nimport_module('pkg.leaf')\n"
    )
    assert not effect_mask_satisfies_capability(
        call.effects, PRESERVES_IMPORT_STATE_FORBIDDEN_EFFECTS
    )


def test_noncanonical_import_policy_exposes_possible_identity() -> None:
    index = analyze_python_source_bindings(
        "import importlib\nimportlib.import_module('pkg.leaf')\n",
        policy=PythonBindingPolicy(standard_imports_are_canonical=False),
    )
    call = index.calls[-1]
    assert identity_fact_may_be(
        call.callee_identities, PythonIdentity.IMPORTLIB_IMPORT_MODULE
    )
    assert call.callee_identities & OTHER_IDENTITY


def test_target_python_gates_eager_annotation_effects() -> None:
    source = (
        "from importlib import import_module\n"
        "value: import_module('pkg.annotation') = None\n"
    )
    eager = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=(3, 13))
    )
    deferred = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=(3, 14))
    )
    assert len(eager.calls) == 1
    assert len(deferred.calls) == 1
    assert eager.scopes[eager.calls[0].scope_id].kind == "module"
    assert deferred.scopes[deferred.calls[0].scope_id].kind == "annotation"
    statement = ast.parse(source).body[-1]
    assert eager.module_namespace_may_be_observed(statement)
    assert not deferred.module_namespace_may_be_observed(statement)


def test_content_cache_is_single_flight_and_filename_independent() -> None:
    source = "import importlib\nimportlib.import_module('pkg.leaf')\n"

    def analyze(index: int):
        return analyze_python_source_bindings(source, filename=f"module_{index}.py")

    with ThreadPoolExecutor(max_workers=8) as executor:
        indexes = list(executor.map(analyze, range(32)))
    assert all(index is indexes[0] for index in indexes)


def test_binding_cache_evicts_fifo_in_constant_time_authority() -> None:
    cache = python_binding_flow._BindingCache(max_entries=2)
    indexes = {
        name: python_binding_flow.analyze_python_bindings(
            ast.parse(f"value = {ordinal}\n"),
            source_digest=name,
        )
        for ordinal, name in enumerate(("a", "b", "c"))
    }
    calls: Counter[str] = Counter()

    def fetch(name: str):
        def compute():
            calls[name] += 1
            return indexes[name]

        return cache.get_or_compute((name,), compute)

    assert fetch("a") is indexes["a"]
    assert fetch("b") is indexes["b"]
    assert fetch("c") is indexes["c"]
    assert fetch("b") is indexes["b"]
    assert fetch("a") is indexes["a"]
    assert calls == Counter(a=2, b=1, c=1)


def test_loop_fixpoint_does_not_conflate_identical_storage_with_tainted_binding() -> (
    None
):
    states = python_binding_flow._StatePool()
    exact = states.set_binding(0, 0, int(PythonIdentity.IMPORTLIB_MODULE))
    tainted = states.taint_slots(exact, 1)
    loop_header = states.join(exact, tainted)

    assert states.binding(exact, 0) == int(PythonIdentity.IMPORTLIB_MODULE)
    assert states.binding(loop_header, 0) & OTHER_IDENTITY
    assert not states.equivalent(exact, loop_header)


def test_loop_join_collapses_owner_tokens_without_semantic_fixpoint_churn() -> None:
    states = python_binding_flow._StatePool()
    result = StaticExpressionResult(
        kind="list", element_result=StaticExpressionResult.scalar(1)
    )
    initial = states.set_binding(0, 0, OTHER_IDENTITY, result=result, owner_token=1)
    backedge = states.set_binding(
        initial, 0, OTHER_IDENTITY, result=result, owner_token=2
    )

    loop_header = states.join(initial, backedge)
    stabilized = states.join(loop_header, backedge)

    assert states.owner_token(loop_header, 0) == 0
    assert states.owner_token(stabilized, 0) == 0
    assert states.changed_slots_between(initial, loop_header) == ()
    assert states.slot_updated_between(initial, loop_header, 0)
    assert states.equivalent(initial, backedge)
    assert not states.owner_tokens_equal(initial, backedge)
    assert states.equivalent(loop_header, stabilized)
    assert states.owner_tokens_equal(loop_header, stabilized)


def test_recorded_same_shape_store_remains_a_transition_after_owner_collapse() -> None:
    states = python_binding_flow._StatePool()
    result = StaticExpressionResult(
        kind="list", element_result=StaticExpressionResult.scalar("value")
    )
    original = states.set_binding(0, 0, OTHER_IDENTITY, result=result)
    rewritten = states.set_bindings(
        original,
        ((0, OTHER_IDENTITY, None, result, 0),),
        record_writes=True,
    )

    assert rewritten != original
    assert states.changed_slots_between(original, rewritten) == ()
    assert states.slot_updated_between(original, rewritten, 0)


def test_binding_cache_single_flight_exception_wakes_waiters_and_recovers() -> None:
    cache = python_binding_flow._BindingCache(max_entries=2)
    index = python_binding_flow.analyze_python_bindings(
        ast.parse("value = 1\n"),
        source_digest="recovered",
    )
    entered = Event()
    release = Event()
    waiter_started = Event()
    waiter_returned = Event()
    attempts = 0

    def compute():
        nonlocal attempts
        attempts += 1
        if attempts == 1:
            entered.set()
            assert release.wait(5)
            raise ValueError("first analysis failed")
        return index

    def fetch():
        return cache.get_or_compute(("shared",), compute)

    def wait_for_shared_result():
        waiter_started.set()
        try:
            return fetch()
        finally:
            waiter_returned.set()

    with ThreadPoolExecutor(max_workers=2) as executor:
        owner = executor.submit(fetch)
        assert entered.wait(5)
        waiter = executor.submit(wait_for_shared_result)
        assert waiter_started.wait(5)
        assert not waiter_returned.wait(0.05)
        release.set()
        failures: list[ValueError] = []
        for future in (owner, waiter):
            with pytest.raises(ValueError, match="first analysis failed") as caught:
                future.result()
            failures.append(caught.value)

    assert failures[0] is not failures[1]
    assert failures[0].__traceback__ is not failures[1].__traceback__

    assert attempts == 1
    assert fetch() is index
    assert attempts == 2


def test_policy_context_is_part_of_cache_and_index_identity() -> None:
    source = "import importlib\n"
    linux = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            target_sys_platform="linux",
            module_name="pkg.mod",
            module_spec_name="pkg.mod",
            module_is_package=False,
            module_execution_kind="imported",
        ),
    )
    windows = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            target_sys_platform="win32",
            module_name="pkg.mod",
            module_spec_name="pkg.mod",
            module_is_package=False,
            module_execution_kind="imported",
        ),
    )

    assert linux is not windows
    assert linux.target_sys_platform == "linux"
    assert windows.target_sys_platform == "win32"
    assert linux.module_name == "pkg.mod"
    assert linux.module_execution_kind == "imported"


@pytest.mark.parametrize(
    "source",
    [
        "value = 1\n",
        "from . import child\n",
        "__package__ = 'override'\nfrom . import child\n",
        "del __spec__\nfrom . import child\n",
        "(__name__ := 'other.mod')\nfrom . import child\n",
        "__path__, value = producer()\nfrom . import child\n",
        "import sys\nsys.modules[__name__].__package__ = 'other'\nfrom . import child\n",
        "value = arbitrary\nvalue = 1\nfrom . import child\n",
        "del value\nfrom . import child\n",
        "receiver().field = value\nfrom . import child\n",
        "class A: pass\nclass B(A): pass\n(Alias := A)\nfrom . import child\n",
    ],
)
@pytest.mark.parametrize("version", [(3, 12), (3, 13), (3, 14)])
def test_context_projections_share_complete_facts_and_preserve_import_flow(
    source: str, version: tuple[int, int], monkeypatch: pytest.MonkeyPatch
) -> None:
    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache(max_entries=2))
    tree = ast.parse(source)
    digest = python_source_digest(source)
    policy = PythonBindingPolicy(target_python=version)
    core = flow.analyze_python_binding_facts(
        tree, source_digest=digest, policy=policy.flow_policy()
    )
    contexts = (
        policy,
        replace(policy, module_name="pkg.mod", module_spec_name="pkg.mod"),
        replace(
            policy, module_name="pkg", module_spec_name="pkg", module_is_package=True
        ),
        replace(policy, module_name="__main__", module_execution_kind="script"),
        replace(
            policy,
            module_name="__main__",
            module_spec_name="pkg.mod",
            module_execution_kind="module",
        ),
    )
    for context in contexts:
        index = flow.analyze_python_bindings(tree, source_digest=digest, policy=context)
        assert index is flow.analyze_python_bindings(
            tree, source_digest=digest, policy=context
        )
        # Include the four lookup maps, telemetry, and annotation/storage facts.
        for item in fields(core):
            assert getattr(index, item.name) is getattr(core, item.name)
        fresh = flow._Analyzer(context.flow_policy(), digest).analyze(ast.parse(source))
        expected = flow._project_binding_index(
            fresh,
            ModuleImportContext(
                module_name=context.module_name,
                is_package=context.module_is_package,
                spec_name=context.module_spec_name,
                target_python=context.target_python,
                execution_kind=context.module_execution_kind,
            ),
            lambda: ast.parse(source),
            include_import_discovery=context.include_import_discovery,
            ast_digest_admission=None,
        )
        assert index == expected
    assert flow.python_binding_core_computations() == 1


def test_flow_policy_dimensions_cannot_share_a_fixpoint(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    source = (
        "import sys\nfrom importlib import import_module\n"
        "if sys.platform == 'win32':\n    selected = 1\nelse:\n    selected = 2\n"
        "def deferred():\n    return import_module('pkg.child')\n"
        "annotation: import_module('pkg.annotation') = None\n"
    )
    base = PythonBindingPolicy()
    policies = (
        base,
        replace(base, target_python=(3, 13)),
        replace(base, target_python=(3, 14)),
        replace(base, target_sys_platform="win32"),
        replace(base, target_sys_platform="darwin"),
        replace(base, target_sys_platform="linux"),
        replace(base, analyze_deferred_bodies=False),
        replace(base, standard_imports_are_canonical=False),
    )
    indexes = [analyze_python_source_bindings(source, policy=p) for p in policies]
    assert flow.python_binding_core_computations() == len(policies)
    assert len({id(index.calls) for index in indexes}) == len(policies)
    assert len(indexes[6].calls) < len(indexes[0].calls)
    assert indexes[2].scopes[indexes[2].calls[-1].scope_id].kind == "annotation"
    with pytest.raises(TypeError, match="flow-only policy"):
        flow.analyze_python_binding_facts(
            ast.parse(source), source_digest="wrong-policy-type", policy=base
        )


def test_binding_core_reuses_only_unread_opaque_activation_inputs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from types import FunctionType

    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    source = "def unused(): return 0\ndef run(): return len(())\n"
    tree = ast.parse(source)
    unused, run = tree.body
    read = run.body[0].value.func
    namespace = {}
    exec(compile(source, "<opaque-activation-reads>", "exec"), namespace)
    assert namespace["run"]() == 0
    assert FunctionType(namespace["run"].__code__, {"len": lambda _: 42})() == 42

    policy = PythonBindingPolicy(
        foreign_namespace_writes=(),
        callback_member_writes=0,
        opaque_activation_sources=(),
    )
    closed = analyze_python_source_bindings(source, policy=policy)
    irrelevant = analyze_python_source_bindings(
        source,
        policy=replace(
            policy, opaque_activation_sources=(python_node_source_key(unused),)
        ),
    )
    assert closed is irrelevant
    assert irrelevant.expression_fact(read).exact_builtin_name() == "len"
    assert flow.python_binding_core_computations() == 1

    reopened = analyze_python_source_bindings(
        source,
        policy=replace(
            policy, opaque_activation_sources=(python_node_source_key(run),)
        ),
    )
    assert reopened.expression_fact(read).exact_builtin_name() is None
    assert flow.python_binding_core_computations() == 2

    open_policy = analyze_python_source_bindings(
        source, policy=replace(policy, opaque_activation_sources=None)
    )
    assert open_policy.expression_fact(read).exact_builtin_name() is None
    assert flow.python_binding_core_computations() == 3


def test_binding_core_reuses_equal_enclosing_activation_answers(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from types import FunctionType

    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    source = "def outer():\n    def inner(): return len(())\n    return inner\n"
    (outer,) = ast.parse(source).body
    inner, _result = outer.body
    read = inner.body[0].value.func
    namespace = {}
    exec(compile(source, "<opaque-enclosing-activation>", "exec"), namespace)
    foreign_globals = {"len": lambda _: 42}
    assert FunctionType(namespace["outer"].__code__, foreign_globals)()() == 42
    assert FunctionType(namespace["outer"]().__code__, foreign_globals)() == 42
    assert namespace["outer"]()() == 0

    policy = PythonBindingPolicy(
        foreign_namespace_writes=(),
        callback_member_writes=0,
        opaque_activation_sources=(python_node_source_key(outer),),
    )
    outer_opaque = analyze_python_source_bindings(source, policy=policy)
    inner_opaque = analyze_python_source_bindings(
        source,
        policy=replace(
            policy, opaque_activation_sources=(python_node_source_key(inner),)
        ),
    )
    assert outer_opaque == inner_opaque
    assert inner_opaque.expression_fact(read).exact_builtin_name() is None
    assert flow.python_binding_core_computations() == 1

    precise = analyze_python_source_bindings(
        source, policy=replace(policy, opaque_activation_sources=())
    )
    assert precise.expression_fact(read).exact_builtin_name() == "len"
    assert flow.python_binding_core_computations() == 2


def test_binding_core_revisits_call_exposure_when_the_callee_becomes_opaque(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    source = (
        "def accept(value): return 0\n"
        "def callback(): return 5\n"
        "result = accept(callback)\n"
    )
    accept, callback, statement = ast.parse(source).body
    policy = PythonBindingPolicy(
        foreign_namespace_writes=(),
        callback_member_writes=0,
        opaque_activation_sources=(),
    )
    closed = analyze_python_source_bindings(source, policy=policy)
    assert not any(
        ref.phase == "escape"
        for ref in closed.expression_fact(statement.value).deferred_execution
    )

    reopened = analyze_python_source_bindings(
        source,
        policy=replace(
            policy, opaque_activation_sources=(python_node_source_key(accept),)
        ),
    )
    assert any(
        ref.phase == "escape" and ref.source == python_node_source_key(callback)
        for ref in reopened.expression_fact(statement.value).deferred_execution
    )
    assert flow.python_binding_core_computations() == 2


@pytest.mark.parametrize(
    ("changed", "reused_prefix", "specialize_argument"),
    [
        (0, None, False),
        (2, None, False),
        (70, None, False),
        ("nested", None, False),
        ("nested-parent", 0, False),
        (2, None, True),
        (70, None, True),
    ],
)
def test_binding_revision_matches_fresh_facts_after_leaf_or_prefix_reuse(
    monkeypatch: pytest.MonkeyPatch,
    changed: int | str,
    reused_prefix: int | None,
    specialize_argument: bool,
) -> None:
    flow = python_binding_flow
    jobs: list[PythonSourceKey] = []
    analyze_job = flow._Analyzer._analyze_function_job

    def observe_job(
        analyzer: python_binding_flow._Analyzer,
        job: python_binding_flow._FunctionJob,
        state: int,
    ) -> None:
        jobs.append(python_node_source_key(job.node))
        analyze_job(analyzer, job, state)

    monkeypatch.setattr(flow._Analyzer, "_analyze_function_job", observe_job)
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    source = "\n".join(
        f"def function_{index}(value): return len([value])" for index in range(80)
    )
    if changed in {"nested", "nested-parent"}:
        source = (
            "def holder(value):\n"
            "    len([value])\n"
            "    def read(): return len([value])\n"
            "    def write(other):\n"
            "        nonlocal value\n"
            "        value = other\n"
            "    return read, write\n"
        ) + source
        holder = ast.parse(source).body[0]
        owner = holder if changed == "nested-parent" else holder.body[1]
    else:
        assert isinstance(changed, int)
        owner = ast.parse(source).body[changed]
    policy = PythonBindingPolicy(
        foreign_namespace_writes=(),
        foreign_namespace_universe=frozenset({"len"}),
        opaque_activation_sources=(),
        callback_member_writes=0,
    )
    revised = (
        replace(
            policy,
            activation_argument_values=(
                (python_node_source_key(owner.args.args[0]), "leaf"),
            ),
        )
        if specialize_argument
        else replace(policy, opaque_activation_sources=(python_node_source_key(owner),))
    )
    with flow.python_binding_revision_scope():
        closed = analyze_python_source_bindings(source, policy=policy)
        cold_jobs = len(jobs)
        jobs.clear()
        actual = analyze_python_source_bindings(source, policy=revised)
        if reused_prefix is None:
            assert jobs == [python_node_source_key(owner)]
        else:
            assert len(jobs) == cold_jobs - reused_prefix

    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    expected = analyze_python_source_bindings(source, policy=revised)
    assert (
        replace(actual, state_count=expected.state_count, telemetry=expected.telemetry)
        == expected
    )
    call = owner.body[0].value
    if specialize_argument:
        argument = call.args[0].elts[0]
        assert closed.static_value(argument) != "leaf"
        assert actual.static_value(argument) == "leaf"
    else:
        assert closed.expression_fact(call.func).exact_builtin_name() == "len"
        assert actual.expression_fact(call.func).exact_builtin_name() is None


@pytest.mark.parametrize("initializer", ["", "external_callback()\n"])
@pytest.mark.parametrize("foreign_name", ["extra", "__getattr__"])
def test_unread_foreign_slots_do_not_publish_source_values(
    monkeypatch: pytest.MonkeyPatch, initializer: str, foreign_name: str
) -> None:
    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    source = (
        initializer + "def public(argument):\n    local = argument\n    return local\n"
    )
    policy = PythonBindingPolicy(
        foreign_namespace_writes=(),
        foreign_namespace_universe=frozenset({foreign_name, "first"}),
        opaque_activation_sources=(),
    )
    initial = analyze_python_source_bindings(source, policy=policy)
    analyze_python_source_bindings(
        source, policy=replace(policy, foreign_namespace_writes=("first",))
    )
    revised = replace(
        policy, foreign_namespace_writes=tuple(sorted((foreign_name, "first")))
    )
    projected = analyze_python_source_bindings(source, policy=revised)
    assert flow.python_binding_core_computations() == 1

    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    fresh = analyze_python_source_bindings(source, policy=revised)
    assert replace(projected, telemetry=fresh.telemetry) == fresh
    assert projected.source_namespaces == initial.source_namespaces
    assert foreign_name in dict(projected.scopes[0].binding_slots)
    assert projected.module_getattr_may_be_bound is (
        bool(initializer) and foreign_name == "__getattr__"
    )


@pytest.mark.parametrize(
    ("before", "after", "reusable"),
    [
        (("keep", "unused"), ("keep",), True),
        (("keep", "unused"), ("added", "keep"), True),
        (("unused",), ("added",), True),
        (("unused",), (), False),
        (("keep", "len"), ("keep",), False),
        (("__getattr__", "keep"), ("keep",), False),
    ],
)
def test_foreign_slot_retirement_matches_fresh_binding_facts(
    monkeypatch: pytest.MonkeyPatch,
    before: tuple[str, ...],
    after: tuple[str, ...],
    reusable: bool,
) -> None:
    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    source = (
        "external_callback()\n"
        "def public(argument):\n"
        "    local = len(argument)\n"
        "    return local\n"
    )
    policy = PythonBindingPolicy(
        foreign_namespace_writes=before,
        foreign_namespace_universe=frozenset(before) | frozenset(after),
        opaque_activation_sources=(),
    )
    analyze_python_source_bindings(source, policy=policy)
    requested = replace(policy, foreign_namespace_writes=after)
    revised = analyze_python_source_bindings(source, policy=requested)
    assert flow.python_binding_core_computations() == (1 if reusable else 2)

    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    fresh = analyze_python_source_bindings(source, policy=requested)
    assert replace(revised, telemetry=fresh.telemetry) == fresh


def test_small_binding_revision_reuses_initializer_and_independent_jobs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    starts: list[str] = []
    jobs: list[PythonSourceKey] = []
    analyze_module = flow._Analyzer._analyze_module
    analyze_job = flow._Analyzer._analyze_function_job

    def observe_module(
        owner: python_binding_flow._Analyzer,
        tree: ast.Module,
        ast_digest_admission: python_binding_flow._PythonAstDigestAdmission | None,
    ) -> None:
        starts.append(owner.source_digest)
        analyze_module(owner, tree, ast_digest_admission=ast_digest_admission)

    def observe_job(
        owner: python_binding_flow._Analyzer,
        job: python_binding_flow._FunctionJob,
        state: int,
    ) -> None:
        jobs.append(python_node_source_key(job.node))
        analyze_job(owner, job, state)

    monkeypatch.setattr(flow._Analyzer, "_analyze_module", observe_module)
    monkeypatch.setattr(flow._Analyzer, "_analyze_function_job", observe_job)
    source = (
        "def first(): return len([1])\n"
        "def second(): return len([1, 2])\n"
        "def revised(): return len([1, 2, 3])\n"
    )
    changed = ast.parse(source).body[0]
    policy = PythonBindingPolicy(
        foreign_namespace_writes=(),
        foreign_namespace_universe=frozenset({"len"}),
        opaque_activation_sources=(),
        callback_member_writes=0,
    )
    revised = replace(
        policy, opaque_activation_sources=(python_node_source_key(changed),)
    )
    with flow.python_binding_revision_scope():
        eager = analyze_python_source_bindings(source, policy=policy)
        assert len(jobs) == 3
        jobs.clear()
        actual = analyze_python_source_bindings(source, policy=revised)
        assert len(starts) == 1
        assert jobs == [python_node_source_key(changed)]

    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    fresh = analyze_python_source_bindings(source, policy=revised)
    assert (
        replace(actual, state_count=fresh.state_count, telemetry=fresh.telemetry)
        == fresh
    )
    assert eager.expressions != actual.expressions


def test_foreign_writer_to_previously_unbound_name_reopens_analysis(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    source = "def public():\n    return len([1, 2])\n"
    policy = PythonBindingPolicy(
        foreign_namespace_writes=(),
        foreign_namespace_universe=frozenset({"len"}),
        opaque_activation_sources=(),
        callback_member_writes=0,
    )
    closed = analyze_python_source_bindings(source, policy=policy)
    with_writer = analyze_python_source_bindings(
        source, policy=replace(policy, foreign_namespace_writes=("len",))
    )
    load = ast.parse(source).body[0].body[0].value.func
    assert closed.expression_fact(load).exact_builtin_name() == "len"
    assert with_writer.expression_fact(load).exact_builtin_name() is None
    assert flow.python_binding_core_computations() == 2


def test_foreign_growth_preserves_drained_body_coordinates(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    source = "".join(
        f"def body{index}(value):\n    local = value\n    return len([local])\n"
        for index in range(10)
    )
    policy = PythonBindingPolicy(
        foreign_namespace_writes=(),
        foreign_namespace_universe=frozenset({"added", "another", "len"}),
        opaque_activation_sources=(),
        callback_member_writes=0,
    )
    tree = ast.parse(source)
    first_activations = (python_node_source_key(tree.body[6]),)
    first = replace(
        policy,
        foreign_namespace_writes=("another",),
        opaque_activation_sources=first_activations,
    )
    second = replace(
        first,
        foreign_namespace_writes=("added", "another"),
        opaque_activation_sources=(
            *first_activations,
            python_node_source_key(tree.body[9]),
        ),
    )
    jobs: list[PythonSourceKey] = []
    run = flow._Analyzer._run_deferred_job

    def count(
        owner: python_binding_flow._Analyzer,
        job: python_binding_flow._FunctionJob,
        recorder: python_binding_flow._DeferredJobRecorder | None,
    ) -> None:
        jobs.append(python_node_source_key(job.node))
        run(owner, job, recorder)

    monkeypatch.setattr(flow._Analyzer, "_run_deferred_job", count)
    with flow.python_binding_revision_scope():
        analyze_python_source_bindings(source, policy=policy)
        assert len(jobs) == 10
        jobs.clear()
        revised = analyze_python_source_bindings(source, policy=first)
        assert jobs == [python_node_source_key(node) for node in tree.body[4:]]
        jobs.clear()
        twice_revised = analyze_python_source_bindings(source, policy=second)
        assert jobs == [python_node_source_key(node) for node in tree.body[8:]]
        jobs.clear()
        written_builtin = replace(
            second, foreign_namespace_writes=("added", "another", "len")
        )
        invalidated = analyze_python_source_bindings(source, policy=written_builtin)
        assert jobs == [python_node_source_key(node) for node in tree.body]

    for actual, requested in (
        (revised, first),
        (twice_revised, second),
        (invalidated, written_builtin),
    ):
        monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
        fresh = analyze_python_source_bindings(source, policy=requested)
        assert (
            replace(actual, state_count=fresh.state_count, telemetry=fresh.telemetry)
            == fresh
        )


def test_first_foreign_slot_reopens_module_wide_expiry(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    source = "from provider import *\n"
    policy = PythonBindingPolicy(
        foreign_namespace_writes=(),
        foreign_namespace_universe=frozenset({"unused"}),
        opaque_activation_sources=(),
    )
    analyze_python_source_bindings(source, policy=policy)
    revised = replace(policy, foreign_namespace_writes=("unused",))
    actual = analyze_python_source_bindings(source, policy=revised)
    assert flow.python_binding_core_computations() == 2

    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    assert actual == analyze_python_source_bindings(source, policy=revised)


def test_context_cache_lifetime_is_owned_and_bounded_by_core(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    flow = python_binding_flow
    cache = flow._BindingCache(max_entries=2)
    monkeypatch.setattr(flow, "_CORE_CACHE", cache)
    tree = ast.parse("value = 1\n")
    weak_tree = weakref.ref(tree)
    for number in range(20):
        index = flow.analyze_python_bindings(
            tree,
            source_digest="contexts",
            policy=PythonBindingPolicy(module_name=str(number)),
        )
    analysis = next(iter(cache._ready.values()))
    assert len(analysis.projections._ready) == 8
    assert flow.python_binding_core_computations() == 1
    for digest in ("second", "third"):
        flow.analyze_python_bindings(tree, source_digest=digest)
    assert len(cache._ready) == 2
    assert all(entry is not analysis for entry in cache._ready.values())
    # Cached facts, flows and completed single-flight closures retain no AST.
    del tree, analysis, index
    gc.collect()
    assert weak_tree() is None


def test_source_factory_is_lazy_and_projection_failure_does_not_poison_core(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    parse = ast.parse
    parses = 0

    def record_parse(*args, **kwargs):
        nonlocal parses
        parses += 1
        return parse(*args, **kwargs)

    monkeypatch.setattr(ast, "parse", record_parse)
    for name in ("one", "two", "one"):
        analyze_python_source_bindings(
            "pass\n", policy=PythonBindingPolicy(module_name=name)
        )
    assert parses == 1
    from molt.compiler_analysis import python_imports

    project = python_imports._analyze_module_import_flow_uncached
    attempts = 0

    def fail_once(*args, **kwargs):
        nonlocal attempts
        attempts += 1
        if attempts == 1:
            raise ValueError("projection interrupted")
        return project(*args, **kwargs)

    monkeypatch.setattr(
        python_imports, "_analyze_module_import_flow_uncached", fail_once
    )
    with pytest.raises(ValueError, match="projection interrupted"):
        analyze_python_source_bindings("__package__ = 'pkg'\nfrom . import child\n")
    index = analyze_python_source_bindings("__package__ = 'pkg'\nfrom . import child\n")
    assert index.module_import_flow
    assert attempts == 2
    assert parses == 3
    assert flow.python_binding_core_computations() == 2


def test_concurrent_contexts_share_one_single_flight_core(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    flow = python_binding_flow
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    entered, release = Event(), Event()
    analyze = flow._Analyzer.analyze

    def blocked(self, tree, *, ast_digest_admission=None):
        entered.set()
        assert release.wait(5)
        return analyze(self, tree, ast_digest_admission=ast_digest_admission)

    monkeypatch.setattr(flow._Analyzer, "analyze", blocked)
    source = "__package__ = 'pkg'\nfrom . import child\n"

    def fetch(number):
        return analyze_python_source_bindings(
            source, policy=PythonBindingPolicy(module_name=f"pkg.mod{number % 4}")
        )

    with ThreadPoolExecutor(max_workers=8) as executor:
        futures = [executor.submit(fetch, number) for number in range(24)]
        assert entered.wait(5)
        release.set()
        indexes = [future.result() for future in futures]
    assert flow.python_binding_core_computations() == 1
    for number, index in enumerate(indexes):
        assert index is indexes[number % 4]
        assert index.calls is indexes[0].calls
        assert index._statement_lookup is indexes[0]._statement_lookup


def test_completed_assignment_effects_do_not_alias_mutable_analyzer() -> None:
    flow = python_binding_flow
    analyzer = flow._Analyzer(PythonBindingFlowPolicy(), "frozen-assignment-effects")
    analysis = analyzer.analyze(ast.parse("value = arbitrary\nvalue = 1\n"))
    assert analysis.module_import_flow_required
    expected = dict(analysis.assignment_effects)
    assert expected
    analyzer.transfer.assignment_effects.clear()
    assert dict(analysis.assignment_effects) == expected
    with pytest.raises(TypeError):
        analysis.assignment_effects[next(iter(expected))] = 0


def test_reparse_query_uses_stable_source_keys_not_ast_identity() -> None:
    source = "import importlib\nimportlib.import_module('pkg.leaf')\n"
    index = analyze_python_source_bindings(source)
    reparsed_call = next(
        node for node in ast.walk(ast.parse(source)) if isinstance(node, ast.Call)
    )
    fact = index.call_fact(reparsed_call)
    assert fact is not None
    assert fact.callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    reparsed_callee = reparsed_call.func
    callee_fact = index.expression_fact(reparsed_callee)
    assert callee_fact is not None
    assert identity_fact_is_exact(
        callee_fact.identities,
        PythonIdentity.IMPORTLIB_IMPORT_MODULE,
    )


def test_ast_cache_identity_includes_spans_used_by_fact_lookup() -> None:
    source = "import importlib\nimportlib.import_module('pkg.leaf')\n"
    shifted_source = "\n    \n" + source
    tree = ast.parse(source)
    shifted_tree = ast.parse(shifted_source)

    assert python_ast_digest(tree) != python_ast_digest(shifted_tree)
    index = python_binding_flow.analyze_python_bindings(
        tree, source_digest=python_ast_digest(tree)
    )
    shifted_index = python_binding_flow.analyze_python_bindings(
        shifted_tree,
        source_digest=python_ast_digest(shifted_tree),
    )
    call = next(node for node in ast.walk(tree) if isinstance(node, ast.Call))
    shifted_call = next(
        node for node in ast.walk(shifted_tree) if isinstance(node, ast.Call)
    )

    assert index is not shifted_index
    assert index.call_fact(call) is not None
    assert shifted_index.call_fact(shifted_call) is not None
    assert index.call_fact(shifted_call) is None


def test_default_parameter_retains_possible_dunder_import_identity() -> None:
    source = (
        "def load(name, importer=__import__):\n"
        "    return importer(name)\n"
        "load('pkg.leaf')\n"
    )
    index = analyze_python_source_bindings(source)
    importer_call = next(fact for fact in index.calls if fact.node[0] == 2)

    assert importer_call.callee_may_be(PythonIdentity.BUILTINS_IMPORT)


@pytest.mark.parametrize(
    "source",
    [
        "import importlib\nfrom typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    importlib = replacement\nimportlib.import_module('live')\n",
        "import importlib\nimport typing as t\nif t.TYPE_CHECKING:\n    importlib = replacement\nimportlib.import_module('live')\n",
        "import importlib\nimport typing_extensions as t\nif t.TYPE_CHECKING:\n    importlib = replacement\nimportlib.import_module('live')\n",
    ],
)
def test_type_checking_dead_branches_share_binding_authority(source: str) -> None:
    call = _last_call(source)
    assert call.callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)


@pytest.mark.parametrize(
    "test",
    ["[*()]", "(*(),)", "{*()}", "{**{}}", "2 == True", "[1] == True", "1 is True"],
)
def test_shared_literal_result_drives_source_ordered_branch_bindings(test: str):
    source = f"if {test}:\n    from dead import *\nelse:\n    import importlib\nimportlib.import_module('live')\n"
    call = _last_call(source)
    assert call.callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)


@pytest.mark.parametrize(
    "source",
    [
        "from typing import TYPE_CHECKING\nmutate()\nif TYPE_CHECKING:\n    pass\n",
        "import typing\nimport mutator\nif typing.TYPE_CHECKING:\n    pass\n",
        "import sys\nsys.platform = replacement\nif sys.platform == 'win32':\n    pass\n",
        "def method(TYPE_CHECKING):\n    if TYPE_CHECKING:\n        return 1\n",
        "import sys\ndef method(sys):\n    if sys.platform == 'win32':\n        return 1\n",
        "if sys.platform == 'win32':\n    pass\nimport sys\n",
        "class C:\n    TYPE_CHECKING = False\n    def method(self):\n        if TYPE_CHECKING:\n            return 1\n",
    ],
)
def test_reentrant_unbound_and_lexical_names_never_become_static_gates(source: str):
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_sys_platform="win32")
    )
    for node in ast.walk(ast.parse(source)):
        if isinstance(node, ast.If):
            assert index.expression_result(node.test).truth is None


def test_class_load_name_uses_module_fallback_before_local_assignment():
    source = "from typing import TYPE_CHECKING\nclass C:\n    if TYPE_CHECKING:\n        pass\n    TYPE_CHECKING = True\n"
    index = analyze_python_source_bindings(source)
    node = next(
        node for node in ast.walk(ast.parse(source)) if isinstance(node, ast.If)
    )
    assert index.expression_result(node.test).truth is False


def test_deferred_annotation_class_namespace_is_not_a_captured_constant():
    source = "class C:\n    flag = False\n    type Alias = int if flag else str\nC.flag = True\n"
    index = analyze_python_source_bindings(source)
    test = next(
        node.test for node in ast.walk(ast.parse(source)) if isinstance(node, ast.IfExp)
    )
    assert index.expression_result(test).truth is None


@pytest.mark.parametrize(
    "display",
    ["{key: 1}", "{key}", "{**mapping}", "{key: 1, **{}, 2: 3}", "{key, *(), 3}"],
)
def test_container_callback_boundaries_invalidate_following_import_specialization(
    display: str,
):
    call = _last_call(
        "import importlib\n" + display + "\nimportlib.import_module('live')\n"
    )
    assert not call.callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)


def test_mapping_unpack_invalidates_before_later_display_expressions():
    call = _last_call(
        "import importlib\nvalue = {**mapping, 0: importlib.import_module('live')}\n"
    )
    assert not call.callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)


@pytest.mark.parametrize(
    "expression",
    [
        "f(**{key: 0}, set=(x := 1), **{'seen': x})",
        "f(**{key: 0}, **{'set': (x := 1)}, **{'seen': x})",
        "{key: 0, **{}, 'set': (x := 1), **{'seen': x}}",
        "{key: 0, **{'set': (x := 1)}, **{'seen': x}}",
        "{key, *(), (x := 1), *(x,)}",
        "{key, *((x := 1),), *(x,)}",
    ],
)
def test_accumulated_keys_invalidate_after_later_insertion(expression: str) -> None:
    source = f"x = 0\nresult = {expression}\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    reads = [
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Name)
        and node.id == "x"
        and isinstance(node.ctx, ast.Load)
    ]
    assert len(reads) == 1
    fact = index.expression_fact(reads[0])
    assert fact is not None and fact.binding_invalidated


@pytest.mark.parametrize(
    "expression, collision",
    [
        ("f(**{key: 0}, set=(x := 1), **{'seen': x})", "'set'"),
        ("f(**{key: 0}, **{'set': (x := 1)}, **{'seen': x})", "'set'"),
        ("{key: 0, **{}, 'set': (x := 1), **{'seen': x}}", "'set'"),
        ("{key, *(), (x := 1), *(x,)}", "1"),
    ],
)
def test_existing_key_collision_oracle_rebinds_before_next_operand(
    expression: str, collision: str
) -> None:
    namespace: dict[str, object] = {}
    exec(
        "class Key(str):\n"
        f"    def __hash__(self): return hash({collision})\n"
        "    def __eq__(self, other):\n"
        "        global x\n"
        "        x = 2\n"
        "        return False\n"
        "def f(**kwargs): return kwargs\n"
        "key = Key('other')\n"
        "x = 0\n"
        f"result = {expression}\n",
        namespace,
    )
    result = namespace["result"]
    assert namespace["x"] == 2
    if isinstance(result, dict):
        assert result["seen"] == 2
    else:
        assert isinstance(result, set) and 2 in result


@pytest.mark.parametrize(
    "expression",
    [
        "f(**{'other': 0}, set=(x := 1), **{'seen': x})",
        "f(**{'other': 0}, **{'set': (x := 1)}, **{'seen': x})",
        "{'other': 0, **{}, 'set': (x := 1), **{'seen': x}}",
        "{0, *(), (x := 1), *(x,)}",
    ],
)
def test_inert_or_empty_key_insertions_preserve_binding_facts(expression: str) -> None:
    source = f"x = 0\nresult = {expression}\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    read = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Name)
        and node.id == "x"
        and isinstance(node.ctx, ast.Load)
    )
    fact = index.expression_fact(read)
    assert fact is not None and not fact.binding_invalidated


@pytest.mark.parametrize(
    "replacement",
    [
        "x = 1",
        "x: int = 1",
        "(x := 1)",
        "x, other = (1, 0)",
        "del x",
        "globals()['x'] = 1",
        "del globals()['x']",
    ],
)
def test_binding_replacement_finalizer_can_rewrite_or_resurrect_name(
    replacement: str,
) -> None:
    source = (
        "class Finalizer:\n"
        "    def __del__(self):\n"
        "        global x\n"
        "        x = 2\n"
        "x = Finalizer()\n"
        f"{replacement}\n"
        "seen = x\n"
    )
    namespace: dict[str, object] = {}
    exec(source, namespace)
    assert namespace["seen"] == 2
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    statement = tree.body[-1]
    assert isinstance(statement, ast.Assign)
    fact = index.expression_fact(statement.value)
    assert fact is not None and fact.binding_invalidated
    assert fact.static_value is None


@pytest.mark.parametrize("replacement", ["x = 1", "x: int = 1", "(x := 1)"])
def test_proven_inert_binding_replacement_preserves_new_value(replacement: str) -> None:
    source = f"x = 0\n{replacement}\nseen = x\n"
    index = analyze_python_source_bindings(source)
    statement = ast.parse(source).body[-1]
    assert isinstance(statement, ast.Assign)
    fact = index.expression_fact(statement.value)
    assert fact is not None and not fact.binding_invalidated and fact.static_value == 1


@pytest.mark.parametrize(
    "identity",
    [
        PythonIdentity.STATIC_FALSE,
        PythonIdentity.CURRENT_GLOBALS,
    ],
)
def test_unbound_release_alternative_is_neutral(identity: PythonIdentity) -> None:
    alternatives = int(identity | PythonIdentity.UNBOUND)
    assert not python_binding_flow._identity_can_release(alternatives)
    assert python_binding_flow._identity_can_release(alternatives | OTHER_IDENTITY)


@pytest.mark.parametrize("identity", list(PythonIdentity))
def test_release_identity_table_requires_retained_owner_proof(
    identity: PythonIdentity,
) -> None:
    rooted = {
        PythonIdentity.UNBOUND,
        PythonIdentity.STATIC_FALSE,
        PythonIdentity.CURRENT_GLOBALS,
    }
    assert python_binding_flow._identity_can_release(int(identity)) is (
        identity not in rooted
    )
    assert python_binding_flow._identity_can_release(
        int(identity | PythonIdentity.UNBOUND)
    ) is (identity not in rooted)


@pytest.mark.parametrize("owner_kind", ["module", "function"])
def test_detached_reference_owner_runs_weakref_callback(owner_kind: str) -> None:
    events: list[str] = []
    owner = ModuleType("detached_owner") if owner_kind == "module" else lambda: None
    registry = {"owner": owner}
    watch = weakref.ref(owner, lambda unused: events.append("released"))
    # Eviction does not change the private alias's identity, but does change
    # whether its next release is the last one. No global interpreter mutation.
    del registry["owner"]
    assert events == []
    owner = None
    assert watch() is None and events == ["released"]


@pytest.mark.parametrize("owner", ["locals()", "inspect.currentframe()"])
@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
def test_captured_namespace_owner_release_can_finalize_contents(
    owner: str,
    target: tuple[int, int],
) -> None:
    source = (
        "import inspect\n"
        "def capture(value):\n"
        f"    kept = {owner}\n"
        "    def release():\n"
        "        nonlocal kept\n"
        "        kept = None\n"
        "    return release\n"
    )
    events: list[str] = []

    class Payload:
        def __del__(self) -> None:
            events.append("released")

    namespace: dict[str, object] = {}
    exec(source, namespace)
    release = namespace["capture"](Payload())
    assert events == []
    release()
    assert events == ["released"]
    # The host oracle proves its own CPython version. Policy projections must
    # all retain this lifetime possibility, including 3.12's cached locals.
    tree = ast.parse(source)
    statement = tree.body[1].body[1].body[1]
    assert isinstance(statement, ast.Assign)
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    fact = index.statement_fact(statement)
    assert fact is not None and fact.effects & python_binding_flow.RUNS_FINALIZER


@pytest.mark.parametrize(
    "publication",
    ["import ext as target", "from ext import target"],
)
def test_import_publication_releases_callback_populated_target(
    publication: str,
) -> None:
    # The import hook receives the importing namespace and can populate even a
    # previously absent target. STORE_NAME publishes the import first, then the
    # replaced value's finalizer can rewrite it; the import SSA value is stale.
    namespace: dict[str, object] = {}

    class Previous:
        def __del__(self) -> None:
            namespace["target"] = "reentered"

    class Export:
        target = "imported"

    def importing(name, globals, locals, fromlist=(), level=0):
        assert globals is namespace
        namespace["target"] = Previous()
        return Export()

    namespace["__builtins__"] = {"__import__": importing}
    source = f"{publication}\nseen = target\n"
    exec(source, namespace)
    assert namespace["seen"] == "reentered"
    statement = ast.parse(source).body[-1]
    assert isinstance(statement, ast.Assign)
    fact = analyze_python_source_bindings(source).expression_fact(statement.value)
    assert fact is not None and fact.binding_invalidated and fact.static_value is None


def test_import_installed_finalizers_rewrite_later_static_bindings() -> None:
    namespace: dict[str, object] = {}

    class Previous:
        def __init__(self, name: str, value: object) -> None:
            self.name = name
            self.value = value

        def __del__(self) -> None:
            namespace[self.name] = self.value

    class Export:
        pass

    def importing(name, globals, locals, fromlist=(), level=0):
        assert globals is namespace
        globals["TYPE_CHECKING"] = Previous("TYPE_CHECKING", True)
        globals["MODULE_NAME"] = Previous("MODULE_NAME", "reentered")
        return Export()

    namespace["__builtins__"] = {"__import__": importing}
    source = (
        "import ext\n"
        "TYPE_CHECKING = False\n"
        "MODULE_NAME = 'warnings'\n"
        "seen = (TYPE_CHECKING, MODULE_NAME)\n"
    )
    exec(source, namespace)
    assert namespace["seen"] == (True, "reentered")

    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    statement = tree.body[-1]
    assert isinstance(statement, ast.Assign)
    assert isinstance(statement.value, ast.Tuple)
    reads = statement.value.elts
    assert all(isinstance(read, ast.Name) for read in reads)
    facts = [index.expression_fact(read) for read in reads]
    assert all(
        fact is not None and fact.binding_invalidated and fact.static_value is None
        for fact in facts
    )
    assert index.expression_result(reads[0]).truth is None


def test_absent_binding_is_pristine_until_its_namespace_is_exposed() -> None:
    pool = python_binding_flow._StatePool()
    pool.set_taint_domain(1)
    assert pool._binding_resolution(0, 0).clean
    assert pool.binding(0, 0) == int(PythonIdentity.UNBOUND)
    exposed = pool.taint_exposed_bindings(0)
    assert not pool._binding_resolution(exposed, 0).clean
    assert pool.binding(exposed, 0) == int(PythonIdentity.UNBOUND) | OTHER_IDENTITY
    # A private fast-local slot is not part of the exposed namespace.
    assert pool._binding_resolution(exposed, 1).clean
    assert pool.binding(exposed, 1) == int(PythonIdentity.UNBOUND)


def test_deferred_history_retains_insertion_into_previously_absent_namespace() -> None:
    pool = python_binding_flow._StatePool()
    pool.set_taint_domain(1)
    exposed = pool.taint_exposed_bindings(0)
    history = python_binding_flow._HistorySummary.build(pool, [0, exposed])
    assert (
        history.project(pool, 0, 0)[0] == int(PythonIdentity.UNBOUND) | OTHER_IDENTITY
    )
    assert history.project(pool, 0, 1)[0] == int(PythonIdentity.UNBOUND)


@pytest.mark.parametrize(
    "replacement",
    [
        "if flag:\n    x = 1\nelse:\n    x = 3\n",
        "result = (x := 1) if flag else (x := 3)\n",
    ],
)
def test_condition_callback_can_install_old_finalizable_binding(
    replacement: str,
) -> None:
    source = (
        "class Finalizer:\n"
        "    def __del__(self):\n"
        "        global x\n"
        "        x = 2\n"
        "class Flag:\n"
        "    def __bool__(self):\n"
        "        global x\n"
        "        x = Finalizer()\n"
        "        return True\n"
        "flag = Flag()\n" + replacement + "seen = x\n"
    )
    namespace: dict[str, object] = {}
    exec(source, namespace)
    assert namespace["seen"] == 2
    index = analyze_python_source_bindings(source)
    statement = ast.parse(source).body[-1]
    assert isinstance(statement, ast.Assign)
    fact = index.expression_fact(statement.value)
    assert fact is not None and fact.binding_invalidated


def test_future_import_purity_still_requires_canonical_import_policy() -> None:
    source = "from __future__ import annotations\n"
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(standard_imports_are_canonical=False)
    )
    assert index.module_namespace_may_be_observed(ast.parse(source).body[0])


def test_import_star_can_export_a_fresh_finalizable_binding() -> None:
    namespace: dict[str, object] = {}

    class Finalizer:
        def __del__(self) -> None:
            namespace["array"] = 2

    class Export:
        __all__ = ("array",)

        def __getattr__(self, name: str) -> object:
            if name == "array":
                return Finalizer()
            raise AttributeError(name)

    namespace["__builtins__"] = {"__import__": lambda *args: Export()}
    exec("from ext import *\narray = 1\nseen = array\n", namespace)
    assert namespace["seen"] == 2


@pytest.mark.parametrize(
    "source",
    [
        "def run():\n"
        "    class Finalizer:\n"
        "        def __del__(self):\n"
        "            nonlocal x\n"
        "            x = 2\n"
        "    x = Finalizer()\n"
        "    x = 1\n"
        "    return x\n"
        "seen = run()\n",
        "class Finalizer:\n"
        "    def __del__(self):\n"
        "        namespace['x'] = 2\n"
        "class Holder:\n"
        "    global namespace\n"
        "    namespace = locals()\n"
        "    x = Finalizer()\n"
        "    x = 1\n"
        "    seen = x\n"
        "seen = Holder.seen\n",
    ],
)
def test_callback_exposed_binding_storage_tracks_reentrant_finalizers(
    source: str,
) -> None:
    namespace: dict[str, object] = {}
    exec(source, namespace)
    assert namespace["seen"] == 2
    index = analyze_python_source_bindings(source)
    read = next(
        node
        for node in ast.walk(ast.parse(source))
        if isinstance(node, ast.Name)
        and node.id == "x"
        and isinstance(node.ctx, ast.Load)
    )
    fact = index.expression_fact(read)
    assert fact is not None and fact.binding_invalidated and fact.static_value is None


def test_uncaptured_fast_local_is_not_callback_exposed_storage() -> None:
    source = "def run(x):\n    x = 1\n    return x\n"
    index = analyze_python_source_bindings(source, policy=NO_FRAME_LOCALS_WRITER)
    read = next(
        node
        for node in ast.walk(ast.parse(source))
        if isinstance(node, ast.Name)
        and node.id == "x"
        and isinstance(node.ctx, ast.Load)
    )
    fact = index.expression_fact(read)
    assert fact is not None and not fact.binding_invalidated and fact.static_value == 1


@pytest.mark.parametrize(
    "arguments, stable",
    [
        ("*items, key=importlib.import_module('live')", True),
        ("0, *items, key=importlib.import_module('live')", False),
        ("*items, *(), key=importlib.import_module('live')", False),
        ("**mapping, key=importlib.import_module('live')", False),
    ],
)
def test_call_expansion_effects_follow_shared_schedule(arguments: str, stable: bool):
    index = analyze_python_source_bindings("import importlib\nf(" + arguments + ")\n")
    call = (
        next(
            call
            for call in index.calls
            if call.callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
        )
        if stable
        else None
    )
    assert (call is not None) == stable
    if not stable:
        assert not any(
            call.callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
            for call in index.calls
        )


def test_iteration_callbacks_precede_body_and_comprehension_consumers():
    for source in [
        "import importlib\nfor item in items:\n    importlib.import_module('live')\n",
        "import importlib\nvalue = [importlib.import_module('live') for item in items]\n",
    ]:
        assert not _last_call(source).callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)


@pytest.mark.parametrize("operator", ["==", "!=", "<", "in", "not in"])
def test_comparison_callbacks_precede_later_chain_consumers(operator: str):
    source = (
        "import importlib\n"
        f"probe {operator} operand == importlib.import_module('live')\n"
    )
    assert not _last_call(source).callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)


@pytest.mark.parametrize(
    "prefix", ["False is True", "True is not True", "0 == 1", "1 != 1"]
)
def test_known_false_comparison_stops_before_unreachable_chain_operand(prefix: str):
    source = "import importlib\n" + prefix + " == importlib.import_module('dead')\n"
    index = analyze_python_source_bindings(source)
    assert index.calls == ()


def test_comparison_truth_callbacks_invalidate_later_static_member_reads():
    source = "import typing\nprobe == 0 == typing.TYPE_CHECKING\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    member = next(node for node in ast.walk(tree) if isinstance(node, ast.Attribute))
    assert index.expression_result(member).truth is None


def test_closed_comparison_chain_preserves_following_import_specialization():
    source = (
        "import importlib\nFalse is False is False\nimportlib.import_module('live')\n"
    )
    assert _last_call(source).callee_is(PythonIdentity.IMPORTLIB_IMPORT_MODULE)


@pytest.mark.parametrize("module", ["typing", "typing_extensions"])
def test_static_false_member_preserves_walrus_owner_evaluation(module: str):
    source = (
        f"import {module} as typing\nif (alias := typing).TYPE_CHECKING:\n    pass\n"
    )
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    node = next(node for node in ast.walk(tree) if isinstance(node, ast.If))
    result = index.expression_result(node.test)
    assert result.truth is False
    assert result.evaluation_required


@pytest.mark.parametrize(
    ("source", "target", "owners"),
    [
        ("class C:\n    type Alias = value\n", (3, 12), {"C"}),
        ("class C:\n    if flag:\n        type Alias = value\n", (3, 12), {"C"}),
        ("class C:\n    type Alias[T: value] = T\n", (3, 12), {"C"}),
        ("class C:\n    def method(value: injected): pass\n", (3, 12), set()),
        ("class C:\n    def method(value: injected): pass\n", (3, 14), {"C"}),
        ("class C:\n    value: injected\n", (3, 14), {"C"}),
        ("class C:\n    type Alias = lambda: value\n", (3, 13), set()),
        ("class C:\n    type Alias = [value for item in items]\n", (3, 13), {"C"}),
        ("class C:\n    def method[T](value: injected): pass\n", (3, 12), set()),
        ("class C:\n    def method[T: injected](): pass\n", (3, 12), {"C"}),
        (
            "class Outer:\n    class Inner:\n        type Alias = value\n",
            (3, 12),
            {"Inner"},
        ),
        (
            "class Outer:\n    marker = int\n    class Inner[T: marker]: pass\n",
            (3, 12),
            {"Outer"},
        ),
        ("class C:\n    def method():\n        type Alias = value\n", (3, 12), set()),
        (
            "from __future__ import annotations\nclass C:\n    value: injected\n",
            (3, 14),
            set(),
        ),
    ],
)
def test_class_annotation_storage_owner_is_a_whole_body_binding_fact(
    source, target, owners
):
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    classes = [
        node for node in ast.walk(ast.parse(source)) if isinstance(node, ast.ClassDef)
    ]
    assert {
        node.name for node in classes if index.class_annotation_namespace_required(node)
    } == owners


@pytest.mark.parametrize(
    "expression,expected",
    [("-value", -1), ("+value", 1), ("~value", -2), ("-(-value)", 1)],
)
def test_numeric_unary_binding_retains_exact_value_without_callback_taint(
    expression: str,
    expected: int,
) -> None:
    source = f"value = 1\nresult = {expression}\ncopy = result\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    for node in (tree.body[1].value, tree.body[2].value):
        fact = index.expression_fact(node)
        assert fact is not None
        assert type(fact.static_value) is int and fact.static_value == expected
        assert fact.result.value_known and fact.result.value == expected
        assert not fact.effects & python_binding_flow.EXECUTES_ARBITRARY_PYTHON


@pytest.mark.parametrize(
    "prefix", ["value = 1\ncallback()\n", "value = Number(1)\n", "value = unknown\n"]
)
def test_numeric_unary_binding_does_not_resurrect_expired_or_overloaded_values(
    prefix: str,
) -> None:
    source = prefix + "result = -value\n"
    tree = ast.parse(source)
    fact = analyze_python_source_bindings(source).expression_fact(tree.body[-1].value)
    assert fact is not None and fact.static_value is None
    assert not fact.result.value_known
    assert fact.effects & python_binding_flow.EXECUTES_ARBITRARY_PYTHON


@pytest.mark.parametrize(
    "builtin,identity",
    [
        ("globals", PythonIdentity.CURRENT_GLOBALS),
        ("locals", PythonIdentity.CURRENT_LOCALS),
        ("vars", PythonIdentity.CURRENT_LOCALS),
    ],
)
def test_deferred_namespace_builtin_retains_possible_but_not_exact_result(
    builtin, identity
):
    source = f"def read():\n    return {builtin}()\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    call = tree.body[0].body[0].value
    fact = index.expression_fact(call)
    assert fact is not None
    assert fact.identities & int(identity)
    assert fact.identities & OTHER_IDENTITY
    assert fact.identities != int(identity)
    assert fact.effects & python_binding_flow.EXECUTES_ARBITRARY_PYTHON


@pytest.mark.parametrize("builtin", ["globals", "locals", "vars"])
def test_module_namespace_builtin_keeps_exact_current_globals_result(builtin):
    source = f"namespace = {builtin}()\n"
    tree = ast.parse(source)
    fact = analyze_python_source_bindings(source).expression_fact(tree.body[0].value)
    assert fact is not None and fact.identities == int(PythonIdentity.CURRENT_GLOBALS)
    assert fact.result.kind == "dict"


def test_invalid_globals_call_does_not_publish_namespace_provenance():
    source = "namespace = globals(1)\n"
    tree = ast.parse(source)
    fact = analyze_python_source_bindings(source).expression_fact(tree.body[0].value)
    assert fact is not None
    assert not fact.identities & int(PythonIdentity.CURRENT_GLOBALS)


def test_cpython_function_globals_are_activation_owned_not_lexical_module_owned():
    from types import FunctionType

    def read_namespace():
        return globals()

    foreign = {"__package__": "foreign.pkg"}
    rebound = FunctionType(read_namespace.__code__, foreign)
    assert rebound() is foreign
    assert rebound()["__package__"] == "foreign.pkg"


@pytest.mark.parametrize(
    "mutation",
    [
        "owner['safe_alias'] = 1",
        "del owner['safe_alias']",
        "owner['safe_alias'] += 1",
        "owner.__setitem__('safe_alias', 1)",
        "put = owner.__setitem__; put('safe_alias', 1)",
        "owner.__delitem__('safe_alias')",
        "remove = owner.__delitem__; remove('safe_alias')",
    ],
)
def test_exact_activation_namespace_requires_dict_receiver_for_mutation(mutation):
    source = (
        "def mutate():\n"
        "    def local(): pass\n"
        "    owner = local.__globals__\n"
        f"    {mutation}\n"
    )
    tree = ast.parse(source)
    body = tree.body[0].body
    index = analyze_python_source_bindings(source)
    receiver = index.expression_fact(body[1].value)
    assert receiver is not None
    assert receiver.identities == int(PythonIdentity.CURRENT_GLOBALS)
    assert receiver.result.kind != "dict"
    mutation_fact = index.statement_fact(body[-1])
    assert mutation_fact is not None
    assert mutation_fact.effects & python_binding_flow.EXECUTES_ARBITRARY_PYTHON
    for node in ast.walk(tree):
        if isinstance(node, ast.Attribute) and node.attr in {
            "__setitem__",
            "__delitem__",
        }:
            fact = index.expression_fact(node)
            identity = (
                PythonIdentity.GLOBALS_SETITEM
                if node.attr == "__setitem__"
                else PythonIdentity.GLOBALS_DELITEM
            )
            # Namespace provenance retains the canonical method as a possible
            # source-discovery alternative, never exact dict/callable proof.
            assert fact is not None
            assert fact.identities == (int(identity) | OTHER_IDENTITY)
            assert fact.effects & python_binding_flow.INVOKES_DESCRIPTOR
    for call in index.calls:
        assert not call.callee_is(PythonIdentity.GLOBALS_SETITEM)
        assert not call.callee_is(PythonIdentity.GLOBALS_DELITEM)
        assert call.invocation_effects & python_binding_flow.EXECUTES_ARBITRARY_PYTHON
        assert call.cleanup_effects & python_binding_flow.RUNS_FINALIZER
        assert not call.callee_retention_safe


@pytest.mark.parametrize(
    "mutation,expected",
    [
        ("read_namespace()['item'] = 7", ("set", "item", 7)),
        ("del read_namespace()['item']", ("del", "item")),
        ("read_namespace()['item'] += 1", ("set", "item", 8)),
        ("read_namespace().__setitem__('item', 7)", ("set", "item", 7)),
        (
            "put = read_namespace().__setitem__; put('item', 7)",
            ("set", "item", 7),
        ),
        ("read_namespace().__delitem__('item')", ("del", "item")),
        (
            "remove = read_namespace().__delitem__; remove('item')",
            ("del", "item"),
        ),
    ],
)
def test_cpython_captured_globals_callable_can_return_dict_subclass(mutation, expected):
    from types import FunctionType

    events = []

    class Receiver(dict):
        def __setitem__(self, key, value):
            events.append(("set", key, value))

        def __delitem__(self, key):
            events.append(("del", key))

    namespace = {}
    exec("def mutate(read_namespace=globals):\n    " + mutation + "\n", namespace)
    original = namespace["mutate"]
    receiver = Receiver(item=7)
    rebound = FunctionType(original.__code__, receiver, argdefs=original.__defaults__)
    rebound()
    assert rebound.__globals__ is receiver
    assert original.__defaults__ == (globals,)
    assert events == [expected]
    assert dict.__getitem__(receiver, "item") == 7


def test_cpython_globals_subclass_descriptor_retains_method_and_argument_callbacks():
    from types import FunctionType

    events = []

    class Payload:
        def __del__(self):
            events.append("payload released")

    class Method:
        def __call__(self, key, value):
            events.append("invoke")

        def __del__(self):
            events.append("method released")

    class Receiver(dict):
        @property
        def __setitem__(self):
            events.append("lookup")
            return Method()

    def mutate(read_namespace=globals, make_payload=Payload, record=events.append):
        read_namespace().__setitem__("item", make_payload())
        record("after")

    receiver = Receiver()
    rebound = FunctionType(mutate.__code__, receiver, argdefs=mutate.__defaults__)
    rebound()
    assert events[:2] == ["lookup", "invoke"]
    assert events.index("payload released") < events.index("after")
    assert events.index("method released") < events.index("after")
    assert "item" not in receiver


@pytest.mark.parametrize(
    "source,stable",
    [
        ("owner = (lambda: None).__globals__\n", True),
        ("class Local:\n    owner = (lambda: None).__globals__\n", True),
        (
            "class Outer:\n    class Inner:\n"
            "        owner = (lambda: None).__globals__\n",
            True,
        ),
        ("class Local[T]:\n    owner = (lambda: None).__globals__\n", True),
        ("owners = [(lambda: None).__globals__ for item in (0,)]\n", True),
        ("owners = ((lambda: None).__globals__ for item in (0,))\n", False),
        ("def deferred():\n    return (lambda: None).__globals__\n", False),
        (
            "def deferred():\n    class Local:\n"
            "        owner = (lambda: None).__globals__\n",
            False,
        ),
        (
            "def deferred():\n"
            "    return [(lambda: None).__globals__ for item in (0,)]\n",
            False,
        ),
        ("deferred = lambda: (lambda: None).__globals__\n", False),
        ("type Deferred = (lambda: None).__globals__\n", False),
    ],
)
def test_globals_dict_result_uses_activation_owner_across_eager_scopes(source, stable):
    tree = ast.parse(source)
    receiver = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Attribute) and node.attr == "__globals__"
    )
    index = analyze_python_source_bindings(source)
    fact = index.expression_fact(receiver)
    assert fact is not None
    assert fact.identities == int(PythonIdentity.CURRENT_GLOBALS)
    assert (fact.result.kind == "dict") is stable


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
def test_annotation_globals_dict_result_obeys_eager_or_deferred_activation(target):
    source = "def annotated(value: (lambda: None).__globals__): pass\n"
    tree = ast.parse(source)
    receiver = tree.body[0].args.args[0].annotation
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=target)
    )
    fact = index.expression_fact(receiver)
    assert fact is not None
    assert fact.identities == int(PythonIdentity.CURRENT_GLOBALS)
    assert (fact.result.kind == "dict") is (target < (3, 14))


def test_cpython_class_local_mapping_does_not_replace_activation_globals_dict():
    class ClassNamespace(dict):
        pass

    namespace = {"ClassNamespace": ClassNamespace}
    exec(
        "class Meta(type):\n"
        "    @classmethod\n"
        "    def __prepare__(cls, name, bases): return ClassNamespace()\n"
        "class Local(metaclass=Meta):\n"
        "    local_mapping = locals()\n"
        "    global_mapping = globals()\n"
        "eager_mappings = [globals() for item in (0,)]\n",
        namespace,
    )
    local = namespace["Local"]
    assert type(local.local_mapping) is ClassNamespace
    assert type(local.global_mapping) is dict
    assert local.global_mapping is namespace
    assert namespace["eager_mappings"][0] is namespace


def test_cpython_deferred_eager_scopes_inherit_functiontype_globals_subclass():
    from types import FunctionType

    class ActivationNamespace(dict):
        pass

    def outer(read_namespace=globals):
        class Local:
            namespace = read_namespace()

        return Local.namespace, [read_namespace() for item in (0,)][0]

    receiver = ActivationNamespace()
    rebound = FunctionType(outer.__code__, receiver, argdefs=outer.__defaults__)
    class_namespace, comprehension_namespace = rebound()
    assert class_namespace is receiver
    assert comprehension_namespace is receiver


@pytest.mark.parametrize(
    "name,identity",
    [
        ("globals", PythonIdentity.BUILTIN_GLOBALS),
        ("locals", PythonIdentity.BUILTIN_LOCALS),
        ("vars", PythonIdentity.BUILTIN_VARS),
        ("setattr", PythonIdentity.BUILTIN_SETATTR),
        ("eval", PythonIdentity.BUILTIN_EVAL),
        ("exec", PythonIdentity.BUILTIN_EXEC),
    ],
)
@pytest.mark.parametrize("acquisition", ["bare", "member", "from_import"])
def test_builtin_acquisition_forms_share_identity_and_replacement_guard(
    name, identity, acquisition
):
    acquire = (
        f"captured = {name}\n"
        if acquisition == "bare"
        else f"captured = builtins.{name}\n"
        if acquisition == "member"
        else f"from builtins import {name} as imported\ncaptured = imported\n"
    )
    for replacement in ("", f"builtins.{name} = replacement\n"):
        source = "import builtins\n" + replacement + acquire
        tree = ast.parse(source)
        fact = analyze_python_source_bindings(source).expression_fact(
            tree.body[-1].value
        )
        assert fact is not None
        if replacement:
            assert not fact.identities & int(identity)
        else:
            assert fact.identities == int(identity)


@pytest.mark.parametrize("name", ["globals", "locals", "vars"])
@pytest.mark.parametrize("acquisition", ["member", "from_import"])
def test_imported_namespace_builtins_preserve_eager_and_deferred_result_provenance(
    name, acquisition
):
    acquire = (
        "import builtins\n" + f"namespace = builtins.{name}\n"
        if acquisition == "member"
        else f"from builtins import {name} as namespace\n"
    )
    for deferred in (False, True):
        body = acquire + "result = namespace()\n"
        source = (
            "def read():\n"
            + "".join("    " + line + "\n" for line in body.splitlines())
            if deferred
            else body
        )
        tree = ast.parse(source)
        statements = tree.body[0].body if deferred else tree.body
        fact = analyze_python_source_bindings(source).expression_fact(
            statements[-1].value
        )
        expected = (
            PythonIdentity.CURRENT_LOCALS
            if deferred and name != "globals"
            else PythonIdentity.CURRENT_GLOBALS
        )
        assert fact is not None and fact.identities & int(expected)
        if deferred:
            assert fact.identities & OTHER_IDENTITY
            assert fact.effects & python_binding_flow.EXECUTES_ARBITRARY_PYTHON
            assert fact.result.kind != "dict"
        else:
            assert fact.identities == int(expected)
            assert fact.result.kind == "dict"


@pytest.mark.parametrize(
    "module,member,identity",
    [
        ("inspect", "currentframe", PythonIdentity.INSPECT_CURRENTFRAME),
        ("importlib", "import_module", PythonIdentity.IMPORTLIB_IMPORT_MODULE),
        ("importlib.util", "find_spec", PythonIdentity.IMPORTLIB_FIND_SPEC),
        ("importlib.machinery", "ModuleSpec", PythonIdentity.MODULE_SPEC_CLASS),
        ("typing", "TYPE_CHECKING", PythonIdentity.STATIC_FALSE),
        ("builtins", "globals", PythonIdentity.BUILTIN_GLOBALS),
    ],
)
@pytest.mark.parametrize("boundary", ["callback()", "owner.MEMBER = replacement"])
def test_from_import_member_acquisition_observes_callback_and_replacement_guards(
    module, member, identity, boundary
):
    source = (
        f"import {module} as owner\n"
        + boundary.replace("MEMBER", member)
        + f"\nfrom {module} import {member} as acquired\nvalue = acquired\n"
    )
    tree = ast.parse(source)
    fact = analyze_python_source_bindings(source).expression_fact(tree.body[-1].value)
    assert fact is not None and fact.identities & OTHER_IDENTITY
    if boundary == "callback()":
        assert fact.identities & int(identity)
    else:
        assert not fact.identities & int(identity)


@pytest.mark.parametrize(
    "acquire,callee",
    [
        ("import inspect", "inspect.currentframe"),
        ("from inspect import currentframe as capture", "capture"),
    ],
)
def test_possible_currentframe_transports_globals_without_callback_elision(
    acquire, callee
):
    source = f"def read():\n    {acquire}\n    return {callee}().f_globals\n"
    tree = ast.parse(source)
    expression = tree.body[0].body[-1].value
    index = analyze_python_source_bindings(source)
    frame = index.expression_fact(expression.value)
    namespace = index.expression_fact(expression)
    assert frame is not None
    assert frame.identities & int(PythonIdentity.CURRENT_FRAME)
    assert frame.identities & OTHER_IDENTITY
    assert frame.effects & python_binding_flow.EXECUTES_ARBITRARY_PYTHON
    assert namespace is not None
    assert namespace.identities & int(PythonIdentity.CURRENT_GLOBALS)
    assert namespace.identities & OTHER_IDENTITY
    assert namespace.result.kind != "dict"
    call = index.call_fact(expression.value)
    assert call is not None and not call.callee_retention_safe


@pytest.mark.parametrize(
    "source",
    [
        "import inspect\nvalue = inspect.currentframe(1).f_globals\n",
        "import inspect\nvalue = inspect.currentframe(unexpected=1).f_globals\n",
        "import inspect\nvalue = inspect.currentframe().__globals__\n",
        "value = (lambda: None).f_globals\n",
    ],
)
def test_namespace_provenance_requires_valid_frame_call_and_matching_member(source):
    tree = ast.parse(source)
    fact = analyze_python_source_bindings(source).expression_fact(tree.body[-1].value)
    assert fact is not None
    assert not fact.identities & int(PythonIdentity.CURRENT_GLOBALS)


@pytest.mark.parametrize(
    "module_name,member", [("builtins", "globals"), ("inspect", "currentframe")]
)
def test_cpython_import_callback_can_replace_member_of_canonical_module(
    module_name, member
):
    import builtins
    import inspect

    module = builtins if module_name == "builtins" else inspect
    original_member = getattr(module, member)
    original_import = builtins.__import__
    marker = object()
    returned_modules = []

    def import_with_mutation(name, globals=None, locals=None, fromlist=(), level=0):
        imported = original_import(name, globals, locals, fromlist, level)
        if name == module_name:
            module.__dict__[member] = lambda: marker
            returned_modules.append(imported)
        return imported

    namespace = {
        "__builtins__": dict(builtins.__dict__, __import__=import_with_mutation)
    }
    try:
        exec(
            f"from {module_name} import {member} as capture\nvalue = capture()\n",
            namespace,
        )
    finally:
        module.__dict__[member] = original_member
    assert returned_modules == [module]
    assert namespace["value"] is marker


@pytest.mark.parametrize("branch_count", [2, 4])
@pytest.mark.parametrize("taint_before_domain", [False, True])
def test_metadata_storage_preserves_deleted_slot_presence_across_joins(
    branch_count: int, taint_before_domain: bool
) -> None:
    pool = python_binding_flow._StatePool()
    deleted = pool.set_binding(0, 0, int(PythonIdentity.UNBOUND))
    if taint_before_domain:
        deleted = pool.taint_slots(deleted, 1)
    branches = [deleted, 0]
    for slot in range(1, branch_count - 1):
        branches.append(pool.set_binding(0, slot, int(PythonIdentity.INERT_VALUE)))
    joined = pool.join(*branches)
    pool.set_taint_domain(1)
    assert not pool._binding_resolution(0, 0).present
    for state in (deleted, joined):
        resolution = pool._binding_resolution(state, 0)
        assert resolution.present
        assert resolution.public().present
        assert resolution.clean is not taint_before_domain


@pytest.mark.parametrize("prefix,pristine", [("", True), ("del __package__\n", False)])
def test_metadata_name_and_invocation_share_loader_pristine_proof(prefix, pristine):
    source = prefix + "__import__('child', {'__package__': __package__}, level=1)\n"
    facts = analyze_python_source_bindings(source)
    tree = ast.parse(source)
    call = tree.body[-1].value
    name = next(
        node
        for node in ast.walk(call)
        if isinstance(node, ast.Name) and node.id == "__package__"
    )
    read = facts.expression_fact(name)
    invocation = facts.call_fact(call)
    assert read is not None and invocation is not None
    assert read.module_metadata.admits_loader_borrow("__package__") is pristine
    assert (
        invocation.module_metadata_at_invocation.admits_loader_borrow("__package__")
        is pristine
    )


def test_import_argument_deletion_keeps_read_pristine_but_invalidates_borrow():
    source = "__import__('child', {'__package__': __package__}, globals().__delitem__('__package__'), [], 1)"
    facts = analyze_python_source_bindings(source)
    call = ast.parse(source).body[0].value
    name = call.args[1].values[0]
    read = facts.expression_fact(name)
    invocation = facts.call_fact(call)
    assert read is not None and invocation is not None
    assert read.module_metadata.admits_loader_borrow("__package__")
    assert not invocation.module_metadata_at_invocation.admits_loader_borrow(
        "__package__"
    )


@pytest.mark.parametrize(
    "prefix,admitted",
    [("", True), ("items.attribute\n", False), ("from . import sibling\n", False)],
)
def test_relative_statement_and_current_globals_call_share_entry_custody(
    prefix, admitted
):
    statement_source = prefix + "from . import child\n"
    call_source = prefix + "__import__('child', globals(), level=1)\n"
    statement = ast.parse(statement_source).body[-1]
    call = ast.parse(call_source).body[-1].value
    statement_fact = analyze_python_source_bindings(statement_source).statement_fact(
        statement
    )
    call_fact = analyze_python_source_bindings(call_source).call_fact(call)
    assert statement_fact is not None and call_fact is not None
    assert statement_fact.module_metadata_at_entry.admits_current_namespace is admitted
    assert call_fact.module_metadata_at_invocation.admits_current_namespace is admitted


def test_metadata_proof_is_not_computed_for_unrelated_calls_or_statements():
    from molt.compiler_analysis.python_binding_facts import NO_MODULE_METADATA_PROOF

    facts = analyze_python_source_bindings("value = len((1, 2))\n")
    assert all(f.module_metadata is NO_MODULE_METADATA_PROOF for f in facts.expressions)
    assert all(
        f.module_metadata_at_invocation is NO_MODULE_METADATA_PROOF for f in facts.calls
    )
    assert all(
        f.module_metadata_at_entry is NO_MODULE_METADATA_PROOF for f in facts.statements
    )


def test_explicit_unbound_storage_is_not_an_absent_state_or_history_noop():
    pool = python_binding_flow._StatePool()
    deleted = pool.set_binding(0, 0, int(PythonIdentity.UNBOUND))
    assert deleted != 0
    assert pool.binding(deleted, 0) == pool.binding(0, 0)
    assert not pool.equivalent(0, deleted)
    assert pool.changed_slots_between(0, deleted) == (0,)
    assert pool.set_binding(deleted, 0, int(PythonIdentity.UNBOUND)) == deleted


@pytest.mark.parametrize("discovery_first", [False, True])
@pytest.mark.parametrize(
    "source, expected_transfers",
    [
        ("value = 1\nfrom . import child\n", [True]),
        ("import os\n__package__ = 'pkg.alt'\nfrom . import child\n", [False, True]),
    ],
)
def test_source_discovery_reuses_single_flight_strict_context_projection(
    discovery_first: bool,
    source: str,
    expected_transfers: list[bool],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from molt.compiler_analysis import python_imports

    monkeypatch.setattr(
        python_binding_flow, "_CORE_CACHE", python_binding_flow._BindingCache()
    )
    original = python_imports._analyze_module_import_flow_uncached
    transfers = []

    def transfer(*args, **kwargs):
        transfers.append(kwargs.get("source_discovery", False))
        return original(*args, **kwargs)

    monkeypatch.setattr(
        python_imports, "_analyze_module_import_flow_uncached", transfer
    )
    strict_policy = PythonBindingPolicy(module_name="pkg.entry")
    source_policy = replace(strict_policy, include_import_discovery=True)
    policies = (
        (source_policy, strict_policy)
        if discovery_first
        else (strict_policy, source_policy)
    )
    for policy in policies:
        first = analyze_python_source_bindings(source, policy=policy)
        assert first is analyze_python_source_bindings(source, policy=policy)
    strict = analyze_python_source_bindings(source, policy=strict_policy)
    discovery = analyze_python_source_bindings(source, policy=source_policy)
    assert strict.expressions is discovery.expressions
    assert strict.module_import_flow.states_by_node == (
        discovery.module_import_flow.states_by_node
    )
    assert transfers == expected_transfers
    assert python_binding_flow.python_binding_core_computations() == 1


@pytest.mark.parametrize(
    "select",
    [
        "load = (__import__,)[0]",
        "box = (__import__,)\nload = box[0]",
        "(load,) = (__import__,)",
        "(load,) = (*(__import__,),)",
        "*loads, = (__import__,)\nload = loads[0]",
        "head, *loads = (None, __import__)\nload = loads[0]",
        "load = [__import__].pop()",
        "load = list((__import__,))[0]",
        "(load,) = set((__import__,))",
        "(load,) = tuple(frozenset((__import__,)))",
        "load = {}.get('absent', __import__)",
        "load = {}.pop('absent', __import__)",
        "load = {}.setdefault('absent', __import__)",
        "for load in (__import__,):\n    pass",
    ],
)
def test_selected_importer_identity_matches_cpython_object(select: str) -> None:
    import builtins

    source = select + "\nloaded = load('math')\n"
    namespace = {}
    exec(compile(source, "<selected-importer-oracle>", "exec"), namespace)
    assert namespace["load"] is builtins.__import__
    assert namespace["loaded"].__name__ == "math"
    index = analyze_python_source_bindings(source)
    call = ast.parse(source).body[-1].value
    fact = index.call_fact(call)
    assert fact is not None
    assert fact.callee_may_be(PythonIdentity.BUILTINS_IMPORT)
    assert "dunder_import" in fact.possible_import_call_kinds()
    callee = index.expression_fact(call.func)
    assert callee is not None and callee.result.identities == callee.identities


@pytest.mark.parametrize("method", ["get", "pop", "setdefault"])
def test_unknown_dictionary_default_retains_importer_alternative(method: str) -> None:
    source = f"mapping = {{'present': None}}\nload = mapping.{method}('absent', __import__)\nloaded = load('math')\n"
    namespace = {}
    exec(compile(source, "<default-selection-oracle>", "exec"), namespace)
    assert namespace["loaded"].__name__ == "math"
    fact = analyze_python_source_bindings(source).calls[-1]
    assert fact.callee_may_be(PythonIdentity.BUILTINS_IMPORT)
    assert not fact.callee_is(PythonIdentity.BUILTINS_IMPORT)


@pytest.mark.parametrize(
    "display", ["(globals(),)", "[globals()]", "{'namespace': globals()}"]
)
def test_stored_aggregate_transports_namespace_exposure(display: str) -> None:
    source = f"box = {display}\nalias = box\nconsume(alias)\n"
    namespace = {"consume": lambda value: None}
    exec(compile(source, "<namespace-publication-oracle>", "exec"), namespace)
    observed = namespace["alias"]
    assert (
        observed["namespace"] if isinstance(observed, dict) else observed[0]
    ) is namespace
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    argument = index.expression_fact(tree.body[-1].value.args[0])
    assert argument is not None and argument.exposes_module_globals
    assert argument.result.exposes_module_globals


def test_selected_globals_identity_does_not_become_ordinary_dict_identity() -> None:
    source = "selected = (globals(),)[0]\n"
    namespace = {}
    exec(source, namespace)
    assert namespace["selected"] is namespace
    fact = analyze_python_source_bindings(source).expression_fact(
        ast.parse(source).body[0].value
    )
    assert fact is not None and identity_fact_is_exact(
        fact.identities, PythonIdentity.CURRENT_GLOBALS
    )
    assert fact.result.kind == "dict" and fact.exposes_module_globals
    ordinary = "selected = ({},)[0]\n"
    fact = analyze_python_source_bindings(ordinary).expression_fact(
        ast.parse(ordinary).body[0].value
    )
    assert fact is not None and not fact.identities & int(
        PythonIdentity.CURRENT_GLOBALS
    )


def test_selected_mutable_result_expires_contents_after_sibling_retirement() -> None:
    source = (
        "inner = [__import__]\n"
        "class Retired:\n"
        "    def __del__(self):\n"
        "        inner[0] = lambda name: 'replacement'\n"
        "selected = (inner, Retired())[0]\n"
        "load = selected[0]\n"
        "loaded = load('math')\n"
    )
    namespace = {}
    exec(compile(source, "<selection-retirement-oracle>", "exec"), namespace)
    assert namespace["loaded"] == "replacement"
    index = analyze_python_source_bindings(source)
    selected = index.expression_fact(ast.parse(source).body[2].value)
    assert selected is not None and selected.result.items is None
    possible = selected.result.element_result
    assert possible is not None and has_unknown_shape(possible)
    assert possible.identities & OTHER_IDENTITY
    assert possible.release_may_call and not possible.fresh_container
    assert not index.calls[-1].callee_is(PythonIdentity.BUILTINS_IMPORT)


def test_selected_importlib_callable_survives_module_binding_replacement() -> None:
    source = (
        "import importlib\n"
        "load = (importlib.import_module,)[0]\n"
        "importlib = None\n"
        "loaded = load('math')\n"
    )
    namespace = {}
    exec(compile(source, "<captured-importlib-oracle>", "exec"), namespace)
    assert namespace["loaded"].__name__ == "math"
    fact = analyze_python_source_bindings(source).calls[-1]
    assert fact.callee_may_be(PythonIdentity.IMPORTLIB_IMPORT_MODULE)
    assert "import_module" in fact.possible_import_call_kinds()


def test_selected_deferred_globals_keeps_foreign_dict_protocol() -> None:
    import builtins
    from types import FunctionType

    source = "def mutate():\n    (globals(),)[0].__setitem__('key', None)\n"
    namespace = {}
    exec(compile(source, "<selected-foreign-globals-oracle>", "exec"), namespace)
    events = []

    class ForeignGlobals(dict):
        def __setitem__(self, key, value):
            events.append(key)
            super().__setitem__(key, value)

    foreign = ForeignGlobals(__builtins__=builtins.__dict__)
    FunctionType(namespace["mutate"].__code__, foreign)()
    assert events == ["key"]
    node = ast.parse(source).body[0].body[0].value
    index = analyze_python_source_bindings(source)
    receiver = index.expression_fact(node.func.value)
    call = index.call_fact(node)
    assert receiver is not None and receiver.identities & int(
        PythonIdentity.CURRENT_GLOBALS
    )
    assert receiver.result.kind != "dict"
    assert call is not None and call.callee_may_be(PythonIdentity.GLOBALS_SETITEM)
    assert not call.callee_is(PythonIdentity.GLOBALS_SETITEM)
    assert call.effects & PRESERVES_IMPORT_STATE_FORBIDDEN_EFFECTS


@pytest.mark.parametrize(
    ("expression", "exposes_globals"),
    [
        ("globals", False),
        ("globals().__setitem__", False),
        ("globals().__delitem__", False),
        ("(globals,)", False),
        ("[globals]", False),
        ("{'callable': globals}", False),
        ("(globals(), 7)[1]", False),
        ("globals()", True),
        ("(globals(),)", True),
        ("[globals(), *unknown]", True),
        ("(*unknown, globals())", True),
        ("{'namespace': globals(), **unknown}", True),
    ],
)
def test_namespace_evaluation_event_is_distinct_from_result_exposure(
    expression: str, exposes_globals: bool
) -> None:
    source = f"alias = {expression}\n"
    namespace = {"unknown": {}, "__package__": "pkg"}
    exec(compile(source, "<namespace-event-oracle>", "exec"), namespace)
    assert namespace["__package__"] == "pkg"
    alias = namespace["alias"]
    contents = alias.values() if type(alias) is dict else alias
    contains_globals = alias is namespace or (
        type(alias) in {tuple, list, dict}
        and any(value is namespace for value in contents)
    )
    assert contains_globals is exposes_globals
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    fact = index.expression_fact(tree.body[0].value)
    assert fact is not None and fact.module_namespace_observable
    assert index.module_namespace_may_be_observed(tree.body[0])
    assert fact.exposes_module_globals is exposes_globals
    assert fact.result.exposes_module_globals is exposes_globals


def test_generator_value_exposure_is_deferred_without_yield_value_guarantees() -> None:
    source = "values = (globals() for _ in (0,))\nalias = values\nconsume(alias)\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    expression = tree.body[0].value
    generator = index.expression_fact(expression)
    payload = index.expression_fact(expression.elt)
    argument = index.expression_fact(tree.body[-1].value.args[0])
    assert generator is not None and payload is not None and argument is not None
    assert not generator.module_namespace_observable
    assert payload.module_namespace_observable
    assert generator.exposes_module_globals and argument.exposes_module_globals
    yielded = generator.result.element_result
    assert yielded is not None and yielded.exposes_module_globals
    assert has_unknown_shape(yielded) and yielded.identities == OTHER_IDENTITY
    assert generator.result.kind == "unknown" and generator.result.release_may_call


def test_deferred_generator_does_not_capture_stale_importer_identity() -> None:
    source = (
        "load = __import__\n"
        "values = (load for _ in (0,))\n"
        "load = lambda name: 'replacement'\n"
        "for selected in values:\n"
        "    loaded = selected('math')\n"
    )
    namespace = {}
    exec(compile(source, "<deferred-yield-oracle>", "exec"), namespace)
    assert namespace["loaded"] == "replacement"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    iteration = index.iteration_fact(tree.body[-1])
    assert iteration is not None
    yielded = iteration.element_result
    assert has_unknown_shape(yielded)
    assert yielded.identities == OTHER_IDENTITY
    call = index.call_fact(tree.body[-1].body[0].value)
    assert call is not None and not call.callee_is(PythonIdentity.BUILTINS_IMPORT)


@pytest.mark.parametrize("iteration", [False, True])
def test_unknown_binding_and_iteration_keep_namespace_exposure_only(
    iteration: bool,
) -> None:
    tail = (
        "for value in values:\n    consume(value)\n"
        if iteration
        else "consume(values)\n"
    )
    source = "values = (globals(),)\ncallback()\n" + tail
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    call = tree.body[-1].body[0].value if iteration else tree.body[-1].value
    argument = index.expression_fact(call.args[0])
    assert argument is not None and argument.exposes_module_globals
    assert has_unknown_shape(argument.result)
    assert argument.result.release_may_call
    assert not identity_fact_is_exact(
        argument.identities, PythonIdentity.CURRENT_GLOBALS
    )


@pytest.mark.parametrize(
    "source",
    [
        "box = ()\ndef send():\n    consume(box)\nbox = (globals(),)\nsend()\n",
        "def outer():\n    box = (globals(),)\n    def send():\n        consume(box)\n"
        "    return send\nsend = outer()\nsend()\n",
    ],
)
def test_deferred_capture_retains_namespace_exposure_without_value_proof(
    source: str,
) -> None:
    def consume(box):
        box[0]["__package__"] = "changed.pkg"

    namespace = {"__package__": "pkg", "consume": consume}
    exec(compile(source, "<deferred-exposure-oracle>", "exec"), namespace)
    assert namespace["__package__"] == "changed.pkg"
    tree = ast.parse(source)
    call = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id == "consume"
    )
    index = analyze_python_source_bindings(source)
    argument = index.expression_fact(call.args[0])
    assert argument is not None and argument.exposes_module_globals
    assert has_unknown_shape(argument.result) and argument.result.release_may_call


@pytest.mark.parametrize(
    "generators",
    [
        "for _ in (0, 1)",
        "for _ in (0, 1) for inner in (0,)",
        "for _ in (0,) for inner in (0, 1)",
    ],
)
def test_comprehension_backedges_join_values_and_importer_identity(
    generators: str,
) -> None:
    import builtins

    source = (
        "y = 0\n"
        f"values = [(y, (y := 1))[0] {generators}]\n"
        "load = None\n"
        f"calls = [(load, (load := __import__))[0] {generators}]\n"
        "loaded = calls[1]('math')\n"
    )
    namespace = {}
    exec(compile(source, "<comprehension-backedge-oracle>", "exec"), namespace)
    assert namespace["values"] == [0, 1]
    assert namespace["calls"] == [None, builtins.__import__]
    assert namespace["loaded"].sqrt(81) == 9.0
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    values = index.expression_result(tree.body[1].value)
    assert values.element_result is not None
    assert values.element_result.truth is None
    assert not values.element_result.value_known
    call = index.call_fact(tree.body[-1].value)
    assert call is not None and call.callee_may_be(PythonIdentity.BUILTINS_IMPORT)
    assert "dunder_import" in call.possible_import_call_kinds()


@pytest.mark.parametrize(
    ("comprehension", "expected", "after"),
    [
        ("[(y := 1) for _ in ()]", [], 0),
        ("[(y := 1) for _ in (0, 1) if False]", [], 0),
        ("[(y := 1) for _ in (0, 1) for inner in ()]", [], 0),
        ("[y for _ in (0, 1) if (y, (y := 1))[0]]", [1], 1),
        ("[(y := 1) for _ in (0,) for inner in (0, 1) if False]", [], 0),
    ],
)
def test_comprehension_zero_paths_and_filter_backedges(
    comprehension: str, expected: list[int], after: int
) -> None:
    source = f"y = 0\nvalues = {comprehension}\nafter = y\n"
    namespace = {}
    exec(compile(source, "<comprehension-control-oracle>", "exec"), namespace)
    assert namespace["values"] == expected and namespace["after"] == after
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    fact = index.expression_result(tree.body[-1].value)
    if after == 0:
        assert fact.value_known and fact.value == 0
    else:
        # A may-execute iteration may conservatively retain the zero path, but
        # it cannot claim the rejected first filter is false on every visit.
        condition = tree.body[1].value.generators[0].ifs[0]
        assert index.expression_result(condition).truth is None


def test_generator_body_writes_do_not_enter_creation_state() -> None:
    source = "y = 0\nvalues = ((y := 1) for _ in (0, 1))\nafter = y\n"
    namespace = {}
    exec(compile(source, "<deferred-comprehension-oracle>", "exec"), namespace)
    assert namespace["after"] == 0
    assert list(namespace["values"]) == [1, 1]
    assert namespace["y"] == 1
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    fact = index.expression_result(tree.body[-1].value)
    assert fact.value_known and fact.value == 0


def test_comprehension_clause_facts_remain_distinct_after_reparse() -> None:
    source = (
        "seen = []\n"
        "first = [seen.append('dead') for a in (0,) for b in ()]\n"
        "second = [c for c in (1,)]\n"
    )
    namespace = {}
    exec(compile(source, "<distinct-comprehension-clauses>", "exec"), namespace)
    assert namespace["seen"] == [] and namespace["second"] == [1]
    parsed = ast.parse(source)
    reparsed = ast.parse(source)
    clauses = [node for node in ast.walk(parsed) if isinstance(node, ast.comprehension)]
    reparsed_clauses = [
        node for node in ast.walk(reparsed) if isinstance(node, ast.comprehension)
    ]
    admission = _PythonAstDigestAdmission(parsed)
    keys = [admission.source_key(node) for node in clauses]
    assert len(set(keys)) == len(clauses)
    assert keys == [python_node_source_key(node) for node in reparsed_clauses]
    index = python_binding_flow.analyze_python_bindings(
        parsed, source_digest=admission.digest, ast_digest_admission=admission
    )
    by_target = {
        node.target.id: index.iteration_fact(node) for node in reparsed_clauses
    }
    assert by_target["a"] is not None and not by_target["a"].empty
    assert by_target["b"] is not None and by_target["b"].empty
    assert by_target["c"] is not None and not by_target["c"].empty
    for node in clauses:
        assert python_node_source_key(node) != python_node_source_key(node.target)


@pytest.mark.parametrize(
    "selection",
    [
        "load = box[0]\n",
        "load, = box\n",
        "for load in box:\n    pass\n",
    ],
)
def test_callback_retains_possible_importer_without_exact_call_proof(
    selection: str,
) -> None:
    source = f"box = [__import__]\ncallback()\n{selection}loaded = load('math')\n"
    namespace = {"callback": lambda: None}
    exec(compile(source, "<possible-importer-retention>", "exec"), namespace)
    assert namespace["loaded"].sqrt(81) == 9.0
    index = analyze_python_source_bindings(source)
    call = index.call_fact(ast.parse(source).body[-1].value)
    assert call is not None and call.callee_may_be(PythonIdentity.BUILTINS_IMPORT)
    assert not call.callee_is(PythonIdentity.BUILTINS_IMPORT)
    assert not call.callee_elision_safe
    if selection.startswith("load,"):
        from molt.compiler_analysis.python_effects_generated import (
            INVOKES_ITERATION_CALLBACK,
        )

        assignment = ast.parse(source).body[2]
        fact = index.statement_fact(assignment)
        assert fact is not None and fact.effects & INVOKES_ITERATION_CALLBACK


def test_deferred_result_provenance_survives_publication_join_and_widening():
    from molt.compiler_analysis.static_truth import (
        DeferredExecution,
        ExpressionSequenceItem,
        StaticExpressionResult,
        UNKNOWN_EXPRESSION_RESULT,
        expression_result_for_publication,
        expression_result_without_value_facts,
        iterable_element_result,
        join_static_expression_results,
        static_subscription_shape,
    )

    reference = DeferredExecution((1, 0, 1, 20, "GeneratorExp"), "resume")
    deferred = StaticExpressionResult(deferred=frozenset({reference}))
    stored = StaticExpressionResult(
        kind="tuple", items=(ExpressionSequenceItem(deferred),)
    )
    published = expression_result_for_publication(stored)
    assert not published.deferred
    assert reference in published.exposed_deferred
    element = iterable_element_result(published)
    assert element is not None and reference in element.deferred
    widened = expression_result_without_value_facts(published)
    selected = static_subscription_shape(widened, UNKNOWN_EXPRESSION_RESULT).result
    assert reference in selected.deferred
    joined = join_static_expression_results((selected, UNKNOWN_EXPRESSION_RESULT))
    assert reference in joined.deferred
    assert joined != UNKNOWN_EXPRESSION_RESULT
    assert len({joined, UNKNOWN_EXPRESSION_RESULT}) == 2


def test_conditional_callable_join_and_hook_facts_use_result_algebra():
    from molt.compiler_analysis.static_truth import (
        DeferredExecution,
        expression_result_without_value_facts,
        join_static_expression_results,
        static_expression_result,
    )

    first = DeferredExecution((1, 0, 2, 4, "FunctionDef"), "call")
    second = DeferredExecution((4, 0, 5, 4, "FunctionDef"), "call")
    candidates = {
        "a": StaticExpressionResult(
            deferred=frozenset({first}),
            deferred_complete=True,
            attribute_hooks=frozenset(),
        ),
        "b": StaticExpressionResult(
            deferred=frozenset({second}),
            deferred_complete=True,
            attribute_hooks=frozenset(),
        ),
    }
    expression = ast.parse("a if condition else b", mode="eval").body
    result = static_expression_result(
        expression,
        fact_result=lambda node: (
            candidates.get(node.id) if isinstance(node, ast.Name) else None
        ),
    )
    assert result.deferred == frozenset({first, second})
    assert result.deferred_complete and result.attribute_hooks == frozenset()
    widened = expression_result_without_value_facts(result)
    assert widened.deferred == result.deferred
    assert not widened.deferred_complete and widened.attribute_hooks is None
    joined = join_static_expression_results((result, UNKNOWN_EXPRESSION_RESULT))
    assert joined.deferred == result.deferred and not joined.deferred_complete
    assert joined.attribute_hooks is None
    assert StaticExpressionResult(
        identities=int(PythonIdentity.CURRENT_MODULE)
    ).exposes_module_globals


@pytest.mark.parametrize(
    ("method", "operation"),
    [
        (
            "__hash__(self):\n        namespace['__package__'] = 'other'\n        return 0",
            "{Change()}",
        ),
        (
            "__getattr__(self, name):\n        namespace['__package__'] = 'other'\n        return 1",
            "Change().missing",
        ),
        ("__del__(self):\n        namespace['__package__'] = 'other'", "Change()"),
        (
            "__setitem__(self, key, value):\n        namespace['__package__'] = 'other'",
            "target[0] = 1",
        ),
        (
            "__delitem__(self, key):\n        namespace['__package__'] = 'other'",
            "del target[0]",
        ),
    ],
)
def test_implicit_operation_fact_carries_its_executed_values(method, operation):
    from molt.compiler_analysis.python_effects_generated import WRITES_MODULE_METADATA

    source = (
        "namespace = globals()\nclass Change:\n    def "
        + method
        + "\ntarget = Change()\n__package__ = 'pkg'\n"
        + operation
        + "\n"
    )
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    node = tree.body[-1]
    fact = index.statement_fact(node)
    effects = fact.module_metadata_effects if fact is not None else 0
    if isinstance(node, ast.Expr):
        expression = index.expression_fact(node.value)
        assert expression is not None
        effects |= expression.module_metadata_effects
    assert effects & WRITES_MODULE_METADATA


@pytest.mark.parametrize("analyze_bodies", [False, True])
def test_unanalyzed_class_methods_keep_unknown_escaped_execution(analyze_bodies):
    from molt.compiler_analysis.python_effects_generated import WRITES_MODULE_METADATA

    source = (
        "class Stored:\n    def apply(self): pass\nvalue = Stored()\nvalue.apply()\n"
    )
    index = python_binding_flow.analyze_python_binding_facts(
        ast.parse(source),
        source_digest=python_source_digest(source),
        policy=PythonBindingFlowPolicy(analyze_deferred_bodies=analyze_bodies),
    )
    fact = index.expression_fact(ast.parse(source).body[-1].value)
    assert fact is not None
    assert bool(fact.module_metadata_effects & WRITES_MODULE_METADATA) is (
        not analyze_bodies
    )


def test_deferred_kind_uses_cached_lexical_body_summary():
    source = "def outer():\n    def nested():\n        yield 1\n    return nested\n"
    definition = ast.parse(source).body[0]
    authority = PythonDependencyAuthority(
        eager_annotations=True, future_annotations=False
    )
    summary = authority.summary(definition)
    assert not summary.contains_yield
    assert authority.summary(definition.body[0]).contains_yield
    visits = authority.node_visits
    for _ in range(50):
        assert authority.summary(definition) is summary
    assert authority.node_visits == visits


# HF-226: a closed graph's namespace premise bounds what a callback rebinds.
_NO_FOREIGN_WRITES = {"foreign_namespace_writes": (), "callback_member_writes": 0}


def _module_facts(
    source: str, **premise: object
) -> python_binding_flow.PythonBindingIndex:
    return analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            module_name="pkg.mod",
            module_spec_name="pkg.mod",
            include_import_discovery=True,
            **premise,  # type: ignore[arg-type]
        ),
    )


def _last_test_truth(source: str, **premise: object) -> bool | None:
    statement = ast.parse(source).body[-1]
    assert isinstance(statement, ast.If)
    return _module_facts(source, **premise).expression_result(statement.test).truth


def _metadata_clean_at_last_statement(source: str, **premise: object) -> bool:
    fact = _module_facts(source, **premise).statement_fact(ast.parse(source).body[-1])
    assert fact is not None
    return fact.module_metadata_at_entry.callback_clean


_TYPE_CHECKING_AFTER_CALL = "from typing import TYPE_CHECKING\nx = load()\nif TYPE_CHECKING:\n    import decimal\n"
_TYPE_CHECKING_AFTER_IMPORT = (
    "import logging\nfrom typing import TYPE_CHECKING\nif TYPE_CHECKING:\n"
    "    import decimal\n"
)


@pytest.mark.parametrize(
    "source", [_TYPE_CHECKING_AFTER_CALL, _TYPE_CHECKING_AFTER_IMPORT]
)
def test_namespace_premise_keeps_type_checking_across_callbacks(source: str) -> None:
    # Without a graph any callback may rebind any global or canonical member.
    assert _last_test_truth(source) is None
    assert _last_test_truth(source, **_NO_FOREIGN_WRITES) is False


def test_namespace_entry_writes_precede_the_first_canonical_acquisition() -> None:
    import builtins

    source = (
        "from typing import TYPE_CHECKING\n"
        "if TYPE_CHECKING:\n    observed = 'late'\n"
        "else:\n    observed = 'early'\n"
    )
    imported = ModuleType("typing")
    imported.TYPE_CHECKING = True

    def acquire(name, globals=None, locals=None, fromlist=(), level=0):
        assert name == "typing" and fromlist == ("TYPE_CHECKING",) and level == 0
        return imported

    namespace = {"__builtins__": vars(builtins) | {"__import__": acquire}}
    exec(compile(source, "<prior-member-write>", "exec"), namespace)
    assert namespace["observed"] == "late"
    assert _last_test_truth(source, **_NO_FOREIGN_WRITES) is False
    assert (
        _last_test_truth(
            source,
            **_NO_FOREIGN_WRITES,
            entry_invalid_members=int(PythonMember.TYPING_TYPE_CHECKING),
        )
        is None
    )
    # Policy cache identity must not let the widened entry poison a pristine one.
    assert _last_test_truth(source, **_NO_FOREIGN_WRITES) is False


def test_star_initialization_rebinds_globals_outside_callback_domain(
    monkeypatch,
) -> None:
    import sys

    exports = ModuleType("star_initialization_exports")
    exports.__dict__.update(__all__=("TYPE_CHECKING",), TYPE_CHECKING=True)
    monkeypatch.setitem(sys.modules, exports.__name__, exports)
    source = (
        "from typing import TYPE_CHECKING\n"
        "from star_initialization_exports import *\n"
        "seen = False\n"
        "if TYPE_CHECKING:\n    seen = True\n"
    )
    namespace = {}
    exec(compile(source, "<star-initialization-oracle>", "exec"), namespace)
    assert namespace["seen"] is True
    assert _last_test_truth(source, **_NO_FOREIGN_WRITES) is None


@pytest.mark.parametrize("placement", ["immediate", "deferred", "annotation"])
def test_star_initialization_shadows_undeclared_builtin_reads(
    monkeypatch, placement
) -> None:
    import sys

    exports = ModuleType("star_builtin_exports")
    exports.__dict__.update(__all__=("len",), len=lambda value: 17)
    monkeypatch.setitem(sys.modules, exports.__name__, exports)
    body = {
        "immediate": "seen = len(())\n",
        "deferred": "def run():\n    return len(())\nseen = run()\n",
        "annotation": "value: len(())\nseen = __annotations__['value']\n",
    }[placement]
    source = "from star_builtin_exports import *\n" + body
    namespace = {}
    exec(compile(source, "<star-builtin-oracle>", "exec", dont_inherit=True), namespace)
    assert namespace["seen"] == 17
    index = _module_facts(source, **_NO_FOREIGN_WRITES)
    call = next(
        node
        for node in ast.walk(ast.parse(source))
        if isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id == "len"
    )
    fact = index.call_fact(call)
    assert fact is not None and not fact.callee_is(PythonIdentity.BUILTIN_LEN)


@pytest.mark.parametrize(
    "separator", ["x = load()\n", "import os\n", "for item in items:\n    use(item)\n"]
)
def test_namespace_premise_keeps_module_metadata_for_relative_imports(
    separator: str,
) -> None:
    source = f"from . import first\n{separator}from . import second\n"
    assert not _metadata_clean_at_last_statement(source)
    assert _metadata_clean_at_last_statement(source, **_NO_FOREIGN_WRITES)


@pytest.mark.parametrize(
    ("source", "premise"),
    [
        # Own deferred code a callback can run rebinds what it declares global.
        (
            "from typing import TYPE_CHECKING\n"
            "def flip():\n    global TYPE_CHECKING\n    TYPE_CHECKING = True\n"
            "register(flip)\nload()\nif TYPE_CHECKING:\n    import decimal\n",
            _NO_FOREIGN_WRITES,
        ),
        # A module that hands its namespace on can have any name rebound.
        (
            "from typing import TYPE_CHECKING\nregister(globals())\nload()\n"
            "if TYPE_CHECKING:\n    import decimal\n",
            _NO_FOREIGN_WRITES,
        ),
        # Another module's named write of this name.
        (
            _TYPE_CHECKING_AFTER_CALL,
            {
                "foreign_namespace_writes": ("TYPE_CHECKING",),
                "callback_member_writes": 0,
            },
        ),
        # An import hook can redirect the later canonical import.
        (
            _TYPE_CHECKING_AFTER_IMPORT,
            {
                "foreign_namespace_writes": (),
                "callback_member_writes": int(PythonMember.IMPORT_HOOKS),
            },
        ),
        # A named write of typing.TYPE_CHECKING changes the member read.
        (
            "import typing\nload()\nif typing.TYPE_CHECKING:\n    import decimal\n",
            {
                "foreign_namespace_writes": (),
                "callback_member_writes": int(PythonMember.TYPING_TYPE_CHECKING),
            },
        ),
    ],
)
def test_namespace_premise_keeps_every_rebinding_the_graph_admits(
    source: str, premise: dict[str, object]
) -> None:
    assert _last_test_truth(source, **premise) is None


def test_namespace_premise_names_other_writers_without_widening_others() -> None:
    source = "from . import first\nload()\nfrom . import second\n"
    other = {"foreign_namespace_writes": ("unrelated",), "callback_member_writes": 0}
    assert _metadata_clean_at_last_statement(source, **other)
    package = {
        "foreign_namespace_writes": ("__package__",),
        "callback_member_writes": 0,
    }
    assert not _metadata_clean_at_last_statement(source, **package)


@pytest.mark.parametrize(
    ("module", "name", "members"),
    [
        ("typing", "TYPE_CHECKING", PythonMember.TYPING_TYPE_CHECKING),
        ("typing_extensions", "TYPE_CHECKING", PythonMember.TYPING_TYPE_CHECKING),
        ("sys", "modules", PythonMember.SYS_MODULES | PythonMember.IMPORT_HOOKS),
        ("sys", "meta_path", PythonMember.IMPORT_HOOKS),
        ("sys", "path_importer_cache", PythonMember.IMPORT_HOOKS),
        (
            "builtins",
            "__import__",
            PythonMember.BUILTINS_IMPORT | PythonMember.IMPORT_HOOKS,
        ),
        ("sys", "platform", PythonMember.SYS_PLATFORM),
        ("importlib.machinery.ModuleSpec", "loader", PythonMember.MODULE_SPEC_CLASS),
        (None, "TYPE_CHECKING", PythonMember.TYPING_TYPE_CHECKING),
        ("logging", "raiseExceptions", 0),
        ("sys", "stdout", 0),
        ("pkg.mod", None, 0),
    ],
)
def test_canonical_member_writes_share_the_direct_store_authority(
    module: str | None, name: str | None, members: int
) -> None:
    assert python_binding_flow.python_canonical_member_writes(module, name) == int(
        members
    )


def test_canonical_member_writes_of_a_computed_name_change_every_member() -> None:
    every = python_binding_flow.ALL_INVALID_MEMBERS
    assert python_binding_flow.python_canonical_member_writes("typing", None) == every
    assert python_binding_flow.python_canonical_member_writes(None, None) == every


def test_binding_analysis_import_excludes_codegen_and_command_layers():
    from tests.process_guard_common import run_custody_subject_process
    import sys
    from pathlib import Path

    source_root = Path(__file__).resolve().parents[1] / "src"
    script = (
        "import sys\n"
        f"sys.path.insert(0, {str(source_root)!r})\n"
        "import molt.compiler_analysis.python_binding_flow\n"
        "from molt.compiler_analysis.python_function_kind import FunctionKind\n"
        "assert {kind.value for kind in FunctionKind} == {'sync', 'async', 'gen', 'asyncgen'}\n"
        "for name in sys.modules:\n"
        "    assert not name.startswith(('molt.frontend', 'molt.cli', "
        "'molt.compiler_analysis.backend_ir', 'molt.compiler_analysis.validation')), name\n"
    )
    child = run_custody_subject_process(
        [sys.executable, "-I", "-B", "-c", script],
        timeout=30.0,
        text=True,
        capture_output=True,
        check=False,
    )
    assert child.returncode == 0, child.stderr


def test_call_result_source_is_distinct_from_callee_and_tracks_real_returns():
    from molt.compiler_analysis.python_source_keys import python_node_source_key

    source = (
        "def target(): return 7\n"
        "def make(): return target\n"
        "function = make()\n"
        "answer = function()\n"
    )
    namespace = {}
    exec(
        compile(source, "<return-source-oracle>", "exec", dont_inherit=True), namespace
    )
    assert namespace["function"] is namespace["target"]
    assert namespace["answer"] == 7
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    target, make, assignment, invocation = tree.body
    call_key = python_node_source_key(assignment.value)
    assert index.expression_result(assignment.value).source_origins == {call_key}
    assert {call.owner: call.callees for call in index.source_calls}[call_key] == {
        python_node_source_key(make)
    }
    returns = {
        result.owner: result.returned for result in index.source_function_results
    }
    from molt.compiler_analysis.python_function_kind import FunctionKind

    kinds = {item.owner: item.kind for item in index.source_callable_declarations}
    assert kinds[python_node_source_key(make)] is FunctionKind.SYNC
    assert returns[python_node_source_key(make)] == {python_node_source_key(target)}
    assert index.expression_result(invocation.value.func).source_origins == {call_key}


def test_callable_declarations_precede_deferred_body_results() -> None:
    import inspect
    from types import CodeType
    from molt.compiler_analysis.python_function_kind import FunctionKind

    source = (
        "def ordinary(item, /, *more, label, **extras): return item\n"
        "def generator(): yield 1\n"
        "async def coroutine(): return 2\n"
        "async def async_generator(): yield 3\n"
    )
    expected_kinds = {
        0: FunctionKind.SYNC,
        inspect.CO_GENERATOR: FunctionKind.GENERATOR,
        inspect.CO_COROUTINE: FunctionKind.ASYNC,
        inspect.CO_ASYNC_GENERATOR: FunctionKind.ASYNC_GENERATOR,
    }
    mask = inspect.CO_GENERATOR | inspect.CO_COROUTINE | inspect.CO_ASYNC_GENERATOR
    module = compile(source, "<callable-declaration-oracle>", "exec", dont_inherit=True)
    expected = tuple(
        expected_kinds[c.co_flags & mask]
        for c in module.co_consts
        if isinstance(c, CodeType)
    )
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(analyze_deferred_bodies=False)
    )
    assert tuple(row.kind for row in index.source_callable_declarations) == expected
    assert index.source_function_results == ()
    ordinary = index.source_callable_declarations[0]
    assert len(ordinary.positional) == 1
    assert ordinary.vararg is not None
    assert [name for name, _ in ordinary.keywords] == ["label"]
    assert ordinary.kwarg is not None


def test_annotation_evaluator_does_not_publish_the_source_lambda_signature() -> None:
    source = "def f(x: (lambda item: item())): pass\n"
    definition = ast.parse(source).body[0]
    annotation = definition.args.args[0].annotation
    owner = python_node_source_key(annotation)
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=(3, 14))
    )
    (declaration,) = [
        item for item in index.source_callable_declarations if item.owner == owner
    ]
    (result,) = [item for item in index.source_function_results if item.owner == owner]
    assert declaration.positional == (python_node_source_key(annotation.args.args[0]),)
    assert dict(index.source_activation_partitions)[owner] == (None,)


def test_generator_call_result_retains_suspension_not_a_returned_callable():
    from molt.compiler_analysis.python_source_keys import python_node_source_key

    source = "def generator():\n    yield 3\nvalue = generator()\n"
    namespace = {}
    exec(
        compile(source, "<generator-source-oracle>", "exec", dont_inherit=True),
        namespace,
    )
    assert namespace["value"].gi_frame is not None
    assert next(namespace["value"]) == 3
    namespace["value"].close()
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    from molt.compiler_analysis.python_function_kind import FunctionKind

    (declaration,) = index.source_callable_declarations
    assert declaration.owner == python_node_source_key(tree.body[0])
    assert declaration.kind is FunctionKind.GENERATOR
    (result,) = index.source_function_results
    assert result.owner == declaration.owner
    assert not (result.returned or result.yielded)


def test_source_demand_activation_joins_each_new_incidence_once(tmp_path, monkeypatch):
    from molt.compiler_analysis.python_source_demands import PythonSourceDemands
    from molt.stdlib_intrinsic_policy import stdlib_module_intrinsic_facts
    from molt.target_python import TargetPythonVersion

    facts = stdlib_module_intrinsic_facts(
        "entry",
        tmp_path / "entry.py",
        source="def target(arg): return arg\n",
        target_python=TargetPythonVersion(3, 12, 0),
    )
    scan = facts.import_evidence.source_scan
    [function] = scan.source_values.functions
    owner = function.owner
    queued_bodies = []
    authority = PythonSourceDemands(
        require_runtime_import_protocol=lambda module: pytest.fail(
            f"unexpected protocol demand from {module}"
        ),
        admit_imports=lambda _module, _names: None,
        queue_body=lambda module, owner, arguments: queued_bodies.append(
            (module, owner, arguments)
        ),
    )
    authority.accept("entry", scan)
    authority.drain()
    activate = authority.activate
    visits = Counter()

    def observe(origin, phase, arguments=(), **invocation):
        visits[(origin, phase, arguments)] += 1
        activate(origin, phase, arguments, **invocation)

    monkeypatch.setattr(authority, "activate", observe)
    value = ("entry", owner)
    for index in range(16):
        authority.demand(value, "call", ((0, str(index)),))
        authority.drain()
        # A dependency wake without new facts must not replay historical work.
        authority.queue_value(value)
        authority.drain()
    assert len(visits) == 16
    assert set(visits.values()) == {1}
    assert queued_bodies == [
        ("entry", owner, ((0, str(index)),)) for index in range(16)
    ]


@pytest.mark.parametrize(
    "expression",
    [
        "(await callback() for item in ())",
        "(item for item in () if False and await callback())",
        "(item for item in await callback())",
        "((await callback() for inner in ()) for item in ())",
        "((lambda value=await callback(): value) for item in ())",
        "([inner async for inner in callback()] for item in ())",
    ],
)
def test_generator_source_kind_matches_cpython_code_scope(expression):
    import inspect
    from types import CodeType
    from molt.compiler_analysis.python_function_kind import FunctionKind

    source = f"async def make():\n    return {expression}\n"
    tree = ast.parse(source)
    generator = tree.body[0].body[0].value
    assert isinstance(generator, ast.GeneratorExp)
    module_code = compile(source, "<genexpr-scope-oracle>", "exec", dont_inherit=True)
    function_code = next(c for c in module_code.co_consts if isinstance(c, CodeType))
    generator_code = next(c for c in function_code.co_consts if isinstance(c, CodeType))
    expected = (
        FunctionKind.ASYNC_GENERATOR
        if generator_code.co_flags & inspect.CO_ASYNC_GENERATOR
        else FunctionKind.GENERATOR
    )
    assert generator_code.co_flags & (inspect.CO_GENERATOR | inspect.CO_ASYNC_GENERATOR)
    facts = analyze_python_source_bindings(source)
    kinds = {item.owner: item.kind for item in facts.source_callable_declarations}
    assert kinds[python_node_source_key(generator)] == expected


@pytest.mark.parametrize("outer_first", [False, True])
def test_overlapping_await_queries_reuse_canonical_dependency_traversal(outer_first):
    source = (
        "async def make():\n    return " + "(" * 64 + "await callback()" + "+1)" * 64
    )
    expression = ast.parse(source).body[0].body[0].value
    pending = []
    current = expression
    while isinstance(current, ast.BinOp):
        pending.append(current)
        current = current.left
    pending.append(current)
    authority = PythonDependencyAuthority(
        eager_annotations=True, future_annotations=False
    )
    for node in pending if outer_first else reversed(pending):
        assert authority.expression_contains_await(node)
    assert authority.node_visits <= sum(1 for _ in ast.walk(expression))
    visits = authority.node_visits
    for node in pending:
        assert authority.expression_contains_await(node)
    assert authority.node_visits == visits
    # A flag-only cache must not suppress the ordinary lexical dependency walk.
    assert authority.project((expression,)).direct == frozenset({"callback"})


@pytest.mark.parametrize(
    "source,lookup",
    [
        # PEP 3135: a method reads its class's implicit cell, never a global.
        ("class A:\n    def f(self):\n        return __class__\n", "lexical"),
        # A function nested in a method reaches the cell through it.
        (
            "class A:\n    def f(self):\n        def g():\n"
            "            return __class__\n        return g\n",
            "lexical",
        ),
        # An inlined comprehension reads the method's free cell.
        (
            "class A:\n    def f(self):\n        return [__class__ for _ in (0,)]\n",
            "lexical",
        ),
        # The class body itself does not see its own cell.
        ("class A:\n    x = __class__\n", "class_global"),
    ],
)
def test_class_cell_reads_follow_cpython_symtable(source: str, lookup: str) -> None:
    tree = ast.parse(source)
    read = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Name) and node.id == "__class__"
    )
    fact = analyze_python_source_bindings(source).expression_fact(read)
    assert fact is not None
    assert fact.name_lookup == lookup
    if lookup == "lexical":
        # Class creation fills the cell outside the analyzed flow: a read may
        # find it unbound, but is never proven unbound.
        assert fact.identities != int(PythonIdentity.UNBOUND)


@pytest.mark.parametrize(
    "expression",
    [
        "[x for x in values]",
        "{x for x in values}",
        "{x: x for x in values}",
        "(x for x in values)",
    ],
)
@pytest.mark.parametrize("minor", [12, 13, 14])
def test_direct_ast_comprehension_unpacking_requires_target315(expression, minor):
    tree = ast.parse("if False:\n    result = " + expression)
    comp = tree.body[0].body[0].value
    if isinstance(comp, ast.DictComp):
        comp.value = None
    else:
        comp.elt = ast.copy_location(
            ast.Starred(value=comp.elt, ctx=ast.Load()), comp.elt
        )
    ast.fix_missing_locations(tree)
    with pytest.raises(SyntaxError, match="unpacking cannot be used"):
        python_binding_flow.analyze_python_bindings(
            tree,
            source_digest=python_ast_digest(tree),
            policy=PythonBindingPolicy(target_python=(3, minor)),
        )


@pytest.mark.parametrize("source", ["import pkg", "from pkg import item"])
def test_direct_ast_lazy_import_admission_precedes_eager_and_dead_code_facts(source):
    # Exercise the pinned 3.15 ASDL schema on older frontends too. Declaring its
    # field keeps synthetic AST identity faithful to the real 3.15 producer.
    for prefix in ("", "if False:\n    "):
        tree = ast.parse(prefix + source)
        statement = next(
            node
            for node in ast.walk(tree)
            if isinstance(node, (ast.Import, ast.ImportFrom))
        )
        if "is_lazy" not in statement._fields:
            statement._fields = (*statement._fields, "is_lazy")
        for target in ((3, 12), (3, 14), (3, 15), (4, 0)):
            for lazy in (None, 0, False, 1, True, -1, 2, "1"):
                statement.is_lazy = lazy
                policy = PythonBindingPolicy(target_python=target)
                digest = python_ast_digest(tree)
                if lazy is None or lazy is False or type(lazy) is int and lazy == 0:
                    python_binding_flow.analyze_python_bindings(
                        tree, source_digest=digest, policy=policy
                    )
                    continue
                message = (
                    "invalid import is_lazy metadata"
                    if type(lazy) not in (bool, int) or lazy not in (0, 1)
                    else "lazy imports require Python 3.15"
                    if target < (3, 15)
                    else "PEP 810.*not implemented"
                )
                with pytest.raises(SyntaxError, match=message):
                    python_binding_flow.analyze_python_bindings(
                        tree, source_digest=digest, policy=policy
                    )


@pytest.mark.parametrize(
    "selector,identity",
    [
        ("molt_sys_platform", PythonIdentity.INTRINSIC_SYS_PLATFORM),
        ("molt_module_import", PythonIdentity.INTRINSIC_MODULE_IMPORT),
    ],
)
def test_mixed_intrinsic_acquisition_preserves_literal_selector_provenance(
    selector, identity
):
    from molt.compiler_analysis.python_identity_catalog_generated import (
        INTRINSIC_RUNTIME_IMPORT_IDENTITIES,
    )

    source = (
        "from _intrinsics import require_intrinsic as take\n"
        "if flag: take = replacement\n"
        f"reader = take({selector!r})\nreader()\n"
    )
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(), callback_member_writes=0
        ),
    )
    invocation = index.call_fact(ast.parse(source).body[-1].value)
    assert invocation is not None
    assert invocation.callee_identities == int(identity) | OTHER_IDENTITY
    assert bool(invocation.callee_identities & INTRINSIC_RUNTIME_IMPORT_IDENTITIES) is (
        selector == "molt_module_import"
    )
    # The same positive provenance is available to return/yield/container
    # consumers without changing the six-field function-completion protocol.
    assert any(mask & int(identity) for _, mask in index.source_callables)


@pytest.mark.parametrize("key", ["'a' + 'b'", "'xab'[1:]", "'ba'[::-1]"])
def test_scan_view_keeps_a_computed_key_outside_its_universe_foreign_written(
    key: str,
) -> None:
    """HF-926: a scan view drops the foreign names its source cannot spell.
    A computed key can still reach one ("ab" here), so the view must answer
    as the whole premise that names it: a callback may rebind it."""
    from molt.cli.syntax_facts import default_syntax_facts_table
    from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION

    source = f"key = {key}\nglobals()[key] = 2\nunknown()\nselected = globals()[key]\n"
    universe = default_syntax_facts_table().universe(
        source, _DEFAULT_TARGET_PYTHON_VERSION
    )
    assert universe is not None and "ab" not in universe
    selected = ast.parse(source).body[-1].value

    def result(**premise: object) -> tuple[frozenset[str], bool]:
        value = _module_facts(source, **premise).expression_result(selected)
        return value.scalar_kinds, value.value_known

    unwritten = result(foreign_namespace_writes=(), callback_member_writes=0)
    whole = result(foreign_namespace_writes=("ab",), callback_member_writes=0)
    view = result(
        foreign_namespace_writes=(),
        foreign_namespace_universe=universe,
        callback_member_writes=0,
    )
    assert unwritten == (frozenset({"int"}), True)
    assert view == whole == (frozenset(), False)


@pytest.mark.parametrize(
    "selection",
    [
        "globals().get(key)",
        "globals()[key]",
        "globals().__getitem__(key)",
        "globals().pop(key, None)",
        "globals().setdefault(key, None)",
    ],
)
def test_finite_namespace_selection_preserves_values_and_unrelated_slots(selection):
    source = (
        "from typing import TYPE_CHECKING\n"
        "a = 1\nb = 2\n"
        "for key in ('a', 'b'):\n"
        f"    selected = {selection}\n"
        "if TYPE_CHECKING:\n    import unreachable\n"
    )
    tree = ast.parse(source)
    facts = _module_facts(source, **_NO_FOREIGN_WRITES)
    selected = facts.expression_result(tree.body[3].body[0].value)
    # Finite scalar values cannot expose the whole globals mapping. A loop
    # pop may revisit an already absent key in the abstract fixed point.
    assert not selected.exposes_module_globals
    assert selected.scalar_kinds <= {"int", "NoneType"}
    assert selected.scalar_kinds
    assert facts.expression_result(tree.body[-1].test).truth is False
    if selection == "globals().setdefault(key, None)":
        from molt.compiler_analysis.python_effects_generated import (
            WRITES_GLOBAL_NAMESPACE,
        )

        selected_call = facts.call_fact(tree.body[3].body[0].value)
        assert not selected_call.invocation_effects & WRITES_GLOBAL_NAMESPACE


@pytest.mark.parametrize("method", ["get", "pop", "setdefault"])
def test_finite_namespace_absent_default_is_the_selected_value(method):
    source = (
        "for key in ('missing_a', 'missing_b'):\n"
        f"    selected = globals().{method}(key, __import__)\n"
        "    selected('math')\n    break\n"
    )
    facts = _module_facts(source, **_NO_FOREIGN_WRITES)
    assert facts.calls[-1].callee_is(PythonIdentity.BUILTINS_IMPORT)


def test_finite_namespace_pop_does_not_delete_every_possible_slot():
    source = (
        "a = __import__\nb = __import__\n"
        "for key in ('a', 'b'):\n"
        "    globals().pop(key)\n    break\na('math')\nb('math')\n"
    )
    facts = _module_facts(source, **_NO_FOREIGN_WRITES)
    assert facts.calls[-2].callee_may_be(PythonIdentity.BUILTINS_IMPORT)
    assert facts.calls[-1].callee_may_be(PythonIdentity.BUILTINS_IMPORT)


def test_finite_namespace_setdefault_keeps_existing_and_conditional_insert():
    source = (
        "a = __import__\n"
        "for key in ('a', 'b'):\n"
        "    selected = globals().setdefault(key, None)\n    break\n"
        "a('math')\nselected('math')\n"
    )
    facts = _module_facts(source, **_NO_FOREIGN_WRITES)
    assert facts.calls[-2].callee_is(PythonIdentity.BUILTINS_IMPORT)
    assert facts.calls[-1].callee_may_be(PythonIdentity.BUILTINS_IMPORT)
    assert not facts.calls[-1].callee_is(PythonIdentity.BUILTINS_IMPORT)


@pytest.mark.parametrize("key", ["unknown", "('a', 'b')", "[]"])
def test_unproven_namespace_key_stays_conservative(key):
    source = (
        "from typing import TYPE_CHECKING\n"
        f"globals().pop({key}, None)\n"
        "if TYPE_CHECKING:\n    import possibly_reached\n"
    )
    assert _last_test_truth(source, **_NO_FOREIGN_WRITES) is None


@pytest.mark.parametrize(
    "prelude, operation",
    [
        ("globals = replacement\n", "globals().pop(key, None)"),
        (
            "namespace = globals()\nnamespace = replacement\n",
            "namespace.pop(key, None)",
        ),
        ("globals()[opaque] = None\n", "globals().get(key)"),
        (
            "class Change:\n    def __del__(self):\n"
            "        global TYPE_CHECKING\n        TYPE_CHECKING = True\n"
            "a = Change()\n",
            "globals().pop(key, None)",
        ),
    ],
)
def test_finite_namespace_selection_keeps_real_callback_boundaries(prelude, operation):
    source = (
        "from typing import TYPE_CHECKING\na = None\nb = None\n"
        + prelude
        + "for key in ('a', 'b'):\n    "
        + operation
        + "\nif TYPE_CHECKING:\n    import possibly_reached\n"
    )
    if prelude == "globals = replacement\n":
        from molt.compiler_analysis.python_effects_generated import (
            EXECUTES_ARBITRARY_PYTHON,
        )

        tree = ast.parse(source)
        facts = _module_facts(source, **_NO_FOREIGN_WRITES)
        operation_fact = facts.expression_fact(tree.body[-2].body[0].value)
        assert operation_fact is not None
        assert operation_fact.effects & EXECUTES_ARBITRARY_PYTHON
    else:
        assert _last_test_truth(source, **_NO_FOREIGN_WRITES) is None


def test_empty_namespace_key_iteration_has_no_mutation():
    source = (
        "from typing import TYPE_CHECKING\n"
        "for key in ():\n    globals().pop(key, None)\n"
        "if TYPE_CHECKING:\n    import unreachable\n"
    )
    assert _last_test_truth(source, **_NO_FOREIGN_WRITES) is False


@pytest.mark.parametrize("count", [2, 64])
@pytest.mark.parametrize("method", ["pop", "setdefault"])
def test_finite_namespace_mutation_publishes_one_batch_without_key_branches(
    count, method
):
    from molt.compiler_analysis.python_binding_facts import PythonStringAlternatives

    observations = []

    class ObservedAnalyzer(python_binding_flow._Analyzer):
        def _current_globals_method(self, state_id, scope, node, *args):
            key = (
                self.transfer.expressions.get(self._node_key(node.args[0]))
                if node.args
                else None
            )
            finite = key is not None and isinstance(
                key.static_value, PythonStringAlternatives
            )
            before = (
                len(self.states),
                self.states.join_parent_inputs,
                self.states.binding_chunk_copies,
            )
            result = super()._current_globals_method(state_id, scope, node, *args)
            if finite and node.func.attr == method:
                observations.append(
                    (
                        len(self.states) - before[0],
                        self.states.join_parent_inputs - before[1],
                        self.states.binding_chunk_copies - before[2],
                    )
                )
            return result

    names = tuple(f"selected_{index}" for index in range(count))
    initialization = (
        "" if method == "setdefault" else "".join(f"{name} = 1\n" for name in names)
    )
    source = (
        initialization
        + f"for key in {names!r}:\n    globals().{method}(key, None)\n    break\n"
    )
    analyzer = ObservedAnalyzer(
        PythonBindingFlowPolicy(foreign_namespace_writes=(), callback_member_writes=0),
        python_source_digest(source),
    )
    analyzer.analyze(ast.parse(source))
    assert observations
    for states, join_inputs, chunks in observations:
        # One native dictionary operation is a non-relational may-write batch,
        # not one persistent branch for every possible selected key.
        assert join_inputs == 0, (count, method, states, join_inputs, chunks)
        assert states <= 1
        # Only chunks containing the K selected bindings are copied; there
        # can be one partially occupied chunk at either end of their interval.
        chunk_size = python_binding_flow._BINDING_CHUNK_SIZE
        assert chunks <= (count + chunk_size - 1) // chunk_size + 1


def test_finite_setdefault_present_alternative_does_not_force_missing_binding():
    source = (
        "present = 1\n"
        "for key in ('present', 'missing'):\n"
        "    globals().setdefault(key, __import__)\n    break\n"
        "missing('math')\n"
    )
    facts = _module_facts(source, **_NO_FOREIGN_WRITES)
    assert facts.calls[-1].callee_may_be(PythonIdentity.BUILTINS_IMPORT)
    # Selecting the present key leaves 'missing' unbound. The old choice must
    # participate even though only the missing-key alternative writes a slot.
    call = ast.parse(source).body[-1].value
    from molt.compiler_analysis.python_identity_catalog_generated import (
        UNBOUND_IDENTITY,
    )

    assert facts.expression_fact(call.func).identities & UNBOUND_IDENTITY


@pytest.mark.parametrize("minor", [12, 13, 14, 15])
def test_target_version_tuple_proves_only_feature_version(minor: int) -> None:
    source = (
        "from _intrinsics import require_intrinsic as take\n"
        "version = take('molt_sys_version_info')()\n"
        "if version[1] >= 15:\n    selected = 1\n"
    )
    tree = ast.parse(source)
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            target_python=(3, minor),
            foreign_namespace_writes=(),
            callback_member_writes=0,
        ),
    )
    result = index.expression_result(tree.body[1].value)
    assert result.kind == "tuple" and result.length == 5
    assert result.evaluation_required and not result.value_known
    assert result.items is not None
    assert [(item.result.kind, item.result.value_known) for item in result.items] == [
        ("int", True),
        ("int", True),
        ("int", False),
        ("str", False),
        ("int", False),
    ]
    assert [item.result.value for item in result.items[:2]] == [3, minor]
    decision = index.expression_result(tree.body[2].test)
    assert decision.truth is (minor >= 15)
    assert decision.evaluation_required
    fact = index.call_fact(tree.body[1].value)
    assert fact is not None and fact.callee_is(
        PythonIdentity.INTRINSIC_SYS_VERSION_INFO
    )
    assert fact.effects & ALLOCATES and fact.effects & RAISES


@pytest.mark.parametrize(
    "prefix,query",
    [
        ("take = replacement\n", "take('molt_sys_version_info')()[1]"),
        ("observer()\n", "take('molt_sys_version_info')()[1]"),
        ("globals().update(values)\n", "take('molt_sys_version_info')()[1]"),
        ("", "take(unknown)()[1]"),
        ("", "take('molt_sys_version_info')(1)[1]"),
        ("", "take('molt_sys_version_info')(unexpected=1)[1]"),
        ("", "take('molt_sys_version_info')()[2]"),
        ("", "take('molt_sys_version_info')()[4]"),
        ("", "take('molt_sys_version_info')()[5]"),
        (
            "version = take('molt_sys_version_info')()\nversion = replacement\n",
            "version[1]",
        ),
    ],
)
def test_target_version_fact_keeps_unknown_and_invalidated_values(prefix, query):
    source = (
        "from _intrinsics import require_intrinsic as take\n"
        + prefix
        + f"if {query} >= 15:\n    selected=1\n"
    )
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_python=(3, 15))
    )
    result = index.expression_result(ast.parse(source).body[-1].test)
    assert result.truth is None and result.evaluation_required


def _proven_descriptor_origins(
    index: python_binding_flow.PythonBindingIndex,
) -> tuple[python_binding_flow.PythonSourceElement, ...]:
    from molt.compiler_analysis.python_source_keys import PythonSourceProjection

    possible = {
        PythonSourceProjection.DECORATOR_POSSIBLE_CLASS_METHOD,
        PythonSourceProjection.DECORATOR_POSSIBLE_STATIC_METHOD,
    }
    return tuple(
        element
        for element in index.source_elements
        if element.owner[-1] not in possible
    )


@pytest.mark.parametrize("constructor", ["classmethod", "staticmethod"])
def test_retained_descriptor_fresh_function_construction_keeps_effects(constructor):
    from molt.compiler_analysis.python_effects_generated import (
        EXECUTES_ARBITRARY_PYTHON,
    )

    source = f"class Box:\n    @{constructor}\n    def method(cls):\n        return 1\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(), callback_member_writes=0
        ),
    )
    fact = index.statement_fact(tree.body[0].body[0])
    assert fact.effects & ALLOCATES and fact.effects & RAISES
    assert not fact.effects & EXECUTES_ARBITRARY_PYTHON
    assert not fact.deferred_execution
    assert index.source_elements


@pytest.mark.parametrize(
    "source",
    [
        "classmethod=unknown\n@classmethod\ndef method():\n    pass\n",
        "class CM(classmethod):\n    pass\n@CM\ndef method():\n    pass\n",
        "@classmethod\ndef method(x=unknown):\n    pass\n",
        "@classmethod\ndef method(x: int):\n    pass\n",
        "@property\ndef method():\n    pass\n",
        "def outer():\n    cell=opaque\n    @classmethod\n    def method(cls):\n        return cell\n    return method\n",
    ],
)
def test_retained_descriptor_unproven_constructor_or_function_stays_broad(source):
    from molt.compiler_analysis.python_source_keys import PythonElementProtocol

    index = analyze_python_source_bindings(source)
    assert not any(
        element.protocol
        in {PythonElementProtocol.CLASS_METHOD, PythonElementProtocol.STATIC_METHOD}
        for element in _proven_descriptor_origins(index)
    )


def test_retained_descriptor_older_function_metadata_is_not_fresh_acquisition():
    source = (
        "def method():\n    pass\nmethod.__doc__=opaque\nwrapped=classmethod(method)\n"
    )
    from molt.compiler_analysis.python_source_keys import PythonElementProtocol

    index = analyze_python_source_bindings(source)
    assert not any(
        element.protocol == PythonElementProtocol.CLASS_METHOD
        for element in _proven_descriptor_origins(index)
    )


@pytest.mark.parametrize(
    "body,retained", [("return global_payload", True), ("return __class__", False)]
)
def test_retained_descriptor_function_lookup_obeys_function_scope(body, retained):
    from molt.compiler_analysis.python_source_keys import PythonElementProtocol

    source = (
        "global_payload=()\nclass Box:\n    @classmethod\n    def method(cls):\n        "
        + body
        + "\n"
    )
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(), callback_member_writes=0
        ),
    )
    assert (
        any(
            element.protocol is PythonElementProtocol.CLASS_METHOD
            for element in _proven_descriptor_origins(index)
        )
        is retained
    )


def test_retained_descriptor_outer_cell_remains_unproven():
    from molt.compiler_analysis.python_source_keys import PythonElementProtocol

    source = "def outer():\n    payload=()\n    @classmethod\n    def method(cls):\n        return payload\n    return method\n"
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(), callback_member_writes=0
        ),
    )
    assert not any(
        element.protocol is PythonElementProtocol.CLASS_METHOD
        for element in _proven_descriptor_origins(index)
    )


@pytest.mark.parametrize(
    "prefix,entry",
    [
        ("", int(PythonMember.BUILTINS_BUILD_CLASS)),
        ("opaque()\n", 0),
        ("import opaque_provider\n", 0),
    ],
)
def test_native_class_preparation_is_independent_of_prior_import_or_callback(
    prefix, entry
):
    from molt.compiler_analysis.python_binding_facts import PythonClassPreparation
    from molt.compiler_analysis.python_source_keys import PythonElementProtocol

    source = prefix + "class Box:\n    @classmethod\n    def method(cls): return 1\n"
    for model in PythonClassPreparation:
        index = analyze_python_source_bindings(
            source,
            policy=PythonBindingPolicy(
                class_preparation=model,
                foreign_namespace_writes=(),
                callback_member_writes=0,
                entry_invalid_members=entry,
            ),
        )
        retained = any(
            x.protocol is PythonElementProtocol.CLASS_METHOD
            for x in _proven_descriptor_origins(index)
        )
        assert retained is (entry == 0 or model is PythonClassPreparation.MOLT_NATIVE)
        assert (
            PythonBindingPolicy(class_preparation=model).flow_policy().class_preparation
            is model
        )


@pytest.mark.parametrize(
    "header", ["class Box(opaque_base):", "class Box(metaclass=opaque_meta):"]
)
def test_native_class_preparation_preserves_custom_prepare_callback(header):
    from molt.compiler_analysis.python_binding_facts import PythonClassPreparation
    from molt.compiler_analysis.python_source_keys import PythonElementProtocol

    index = analyze_python_source_bindings(
        header + "\n    @classmethod\n    def method(cls): pass\n",
        policy=PythonBindingPolicy(
            class_preparation=PythonClassPreparation.MOLT_NATIVE,
            foreign_namespace_writes=(),
            callback_member_writes=0,
        ),
    )
    assert not any(
        x.protocol is PythonElementProtocol.CLASS_METHOD
        for x in _proven_descriptor_origins(index)
    )


@pytest.mark.parametrize(
    "branch",
    [
        "opaque()",
        "if flag: opaque()",
        "try:\n        opaque()\n    except BaseException: pass",
    ],
)
def test_native_class_namespace_callbacks_after_birth_keep_unknown_mapping(branch):
    from molt.compiler_analysis.python_effects_generated import (
        EXECUTES_ARBITRARY_PYTHON,
    )
    from molt.compiler_analysis.python_binding_facts import PythonClassPreparation

    source = (
        "opaque()\nclass Box:\n    marker=()\n    " + branch + "\n    observed=marker\n"
    )
    tree = ast.parse(source)
    read = next(
        n
        for n in ast.walk(tree)
        if isinstance(n, ast.Name) and n.id == "marker" and isinstance(n.ctx, ast.Load)
    )
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            class_preparation=PythonClassPreparation.MOLT_NATIVE,
            foreign_namespace_writes=(),
            callback_member_writes=0,
        ),
    )
    assert has_unknown_shape(index.expression_result(read))
    assert index.expression_fact(read).effects & EXECUTES_ARBITRARY_PYTHON


def test_native_class_namespace_repeated_birth_does_not_inherit_old_callback_epoch():
    from molt.compiler_analysis.python_binding_facts import PythonClassPreparation

    source = "for item in (1,2):\n    opaque()\n    class Box:\n        marker=()\n        observed=marker\n"
    tree = ast.parse(source)
    read = next(
        n
        for n in ast.walk(tree)
        if isinstance(n, ast.Name) and n.id == "marker" and isinstance(n.ctx, ast.Load)
    )
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            class_preparation=PythonClassPreparation.MOLT_NATIVE,
            foreign_namespace_writes=(),
            callback_member_writes=0,
        ),
    )
    assert index.expression_result(read).kind == "tuple"
    assert index.expression_result(read).items == ()


def test_native_class_preparation_does_not_change_foreign_deferred_activation():
    from molt.compiler_analysis.python_binding_facts import PythonClassPreparation

    source = "def outer():\n    captured=()\n    class Box:\n        observed=captured\n    return Box\n"
    tree = ast.parse(source)
    read = next(
        n
        for n in ast.walk(tree)
        if isinstance(n, ast.Name)
        and n.id == "captured"
        and isinstance(n.ctx, ast.Load)
    )
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            class_preparation=PythonClassPreparation.MOLT_NATIVE
        ),
    )
    assert has_unknown_shape(index.expression_result(read))


def test_native_class_preparation_model_is_a_closed_policy_fact():
    with pytest.raises(TypeError, match="closed execution model"):
        PythonBindingPolicy(
            **__import__("json").loads('{"class_preparation":"molt_native"}')
        )


@pytest.mark.parametrize(
    "default,retained",
    [
        ("None", True),
        ("False", True),
        ("17", True),
        ("'text'", True),
        ("alias", True),
        ("unknown", False),
        ("[]", False),
        ("opaque()", False),
    ],
)
def test_retained_descriptor_defaults_use_evaluated_immutable_value_fact(
    default, retained
):
    from molt.compiler_analysis.python_binding_facts import PythonClassPreparation
    from molt.compiler_analysis.python_source_keys import PythonElementProtocol

    source = (
        "alias=None\nclass Box:\n    @classmethod\n    def method(cls,value="
        + default
        + "): pass\n"
    )
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            class_preparation=PythonClassPreparation.MOLT_NATIVE,
            foreign_namespace_writes=(),
            callback_member_writes=0,
        ),
    )
    assert (
        any(
            e.protocol is PythonElementProtocol.CLASS_METHOD
            for e in _proven_descriptor_origins(index)
        )
        is retained
    )


def test_retained_descriptor_immutable_default_does_not_erase_evaluation_callbacks():
    from molt.compiler_analysis.python_binding_facts import PythonClassPreparation
    from molt.compiler_analysis.python_source_keys import PythonElementProtocol
    from molt.compiler_analysis.python_effects_generated import (
        EXECUTES_ARBITRARY_PYTHON,
    )

    source = "class Box:\n    @classmethod\n    def method(cls,value=(opaque(),None)[1]): pass\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            class_preparation=PythonClassPreparation.MOLT_NATIVE,
            foreign_namespace_writes=(),
            callback_member_writes=0,
        ),
    )
    fact = index.statement_fact(tree.body[0].body[0])
    assert fact is not None and fact.effects & EXECUTES_ARBITRARY_PYTHON
    assert fact.effects & ALLOCATES and fact.effects & RAISES
    assert any(
        e.protocol is PythonElementProtocol.CLASS_METHOD for e in index.source_elements
    )


@pytest.mark.parametrize("provider", ["_intrinsics", "pkg._intrinsics"])
@pytest.mark.parametrize(
    "member,identity",
    [
        ("require_intrinsic", PythonIdentity.INTRINSICS_REQUIRE),
        ("_require_intrinsic", PythonIdentity.INTRINSICS_REQUIRE),
        ("load_intrinsic", PythonIdentity.INTRINSICS_LOAD),
        ("_load_intrinsic", PythonIdentity.INTRINSICS_LOAD),
        ("runtime_active", PythonIdentity.INTRINSICS_RUNTIME_ACTIVE),
    ],
)
def test_synthetic_intrinsic_from_owns_callable_despite_public_hook_mutation(
    provider, member, identity
):
    from molt.compiler_analysis.python_effects_generated import (
        EXECUTES_ARBITRARY_PYTHON,
        INVOKES_IMPORT_SYSTEM,
    )

    source = f"from {provider} import {member} as selected\nselected()\n"
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            standard_imports_are_canonical=False,
            entry_invalid_members=int(PythonMember.IMPORT_HOOKS)
            | int(PythonMember.INTRINSICS_REQUIRE)
            | int(PythonMember.INTRINSICS_LOAD),
        ),
    )
    assert index.call_fact(ast.parse(source).body[-1].value).callee_is(identity)
    statement = index.statement_fact(ast.parse(source).body[0])
    assert statement.effects & ALLOCATES and statement.effects & RAISES
    assert not statement.effects & (EXECUTES_ARBITRARY_PYTHON | INVOKES_IMPORT_SYSTEM)


def test_synthetic_intrinsic_from_keeps_immutable_reader_under_import_hooks():
    source = "from _intrinsics import require_intrinsic as take\nvalue=take('molt_os_name')()\n"
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            target_sys_platform="wasi",
            entry_invalid_members=int(PythonMember.IMPORT_HOOKS),
        ),
    )
    result = index.expression_result(ast.parse(source).body[-1].value)
    assert result.value_known and result.value == "posix" and result.evaluation_required


@pytest.mark.parametrize("molt_runtime_linked", [False, True])
def test_runtime_probe_result_depends_on_execution_model(
    molt_runtime_linked: bool,
) -> None:
    source = "from _intrinsics import runtime_active as selected\nselected()\n"
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(molt_runtime_linked=molt_runtime_linked)
    )
    call = ast.parse(source).body[-1].value
    result = index.expression_result(call)
    assert result.value_known is molt_runtime_linked
    if molt_runtime_linked:
        assert result.value is True and not result.evaluation_required


@pytest.mark.parametrize(
    "source",
    [
        "import _intrinsics as module\nmodule.require_intrinsic('molt_os_name')()\n",
        "from _intrinsics import require_intrinsic as take\ntake=replacement\ntake('molt_os_name')()\n",
        "from _intrinsics import require_intrinsic as take\ndef later():\n    return take('molt_os_name')()\ntake=replacement\n",
        "from ._intrinsics import require_intrinsic as take\ntake('molt_os_name')()\n",
    ],
)
def test_synthetic_intrinsic_from_does_not_weaken_ordinary_or_rebound_paths(source):
    tree = ast.parse(source)
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            target_sys_platform="wasi",
            entry_invalid_members=int(PythonMember.IMPORT_HOOKS),
        ),
    )
    final = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Call)
    )
    assert not index.expression_result(final).value_known


def test_synthetic_intrinsic_from_retains_per_alias_release_callbacks():
    source = (
        "class Later:\n"
        "    def __del__(self):\n        global second\n        second='second-reentered'\n"
        "class Previous:\n"
        "    def __del__(self):\n        global first, second\n        first='first-reentered'\n        second=Later()\n"
        "first=Previous()\n"
        "from _intrinsics import require_intrinsic as first, load_intrinsic as second\n"
        "seen_first=first\nseen_second=second\n"
    )
    namespace = {}
    exec(source, namespace)
    assert namespace["seen_first"] == "first-reentered"
    assert namespace["seen_second"] == "second-reentered"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    from molt.compiler_analysis.python_effects_generated import (
        RUNS_FINALIZER,
        RELEASES_REFERENCE,
    )

    fact = index.statement_fact(tree.body[-3])
    assert fact.effects & RUNS_FINALIZER and fact.effects & RELEASES_REFERENCE
    assert not identity_fact_is_exact(
        index.expression_result(tree.body[-2].value).identities,
        PythonIdentity.INTRINSICS_REQUIRE,
    )
    assert not identity_fact_is_exact(
        index.expression_result(tree.body[-1].value).identities,
        PythonIdentity.INTRINSICS_LOAD,
    )


def test_synthetic_intrinsic_from_deferred_acquisition_owns_new_local_callable():
    source = "def later():\n    from pkg._intrinsics import require_intrinsic as take\n    return take('molt_os_name')\n"
    tree = ast.parse(source)
    call = tree.body[0].body[-1].value
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            entry_invalid_members=int(PythonMember.IMPORT_HOOKS)
        ),
    )
    assert index.call_fact(call).callee_is(PythonIdentity.INTRINSICS_REQUIRE)


def test_synthetic_intrinsic_from_class_mapping_still_can_replace_read():
    source = "class C(metaclass=opaque):\n    from _intrinsics import require_intrinsic as take\n    value=take('molt_os_name')()\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(
        source, policy=PythonBindingPolicy(target_sys_platform="wasi")
    )
    assert not index.expression_result(tree.body[0].body[-1].value).value_known


def test_synthetic_intrinsic_from_allocation_failure_preserves_intermediate_aliases():
    source = (
        "from _intrinsics import runtime_active as f\n"
        "try:\n"
        "    from _intrinsics import require_intrinsic as f, load_intrinsic as f, runtime_active as f\n"
        "except MemoryError:\n    seen=f\n"
    )
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    observed = index.expression_result(
        tree.body[1].handlers[0].body[0].value
    ).identities
    # Entry and successful exit are ACTIVE. Allocation2/3 may instead leave
    # the earlier REQUIRE/LOAD publication; a final-only fold loses both.
    assert identity_fact_may_be(observed, PythonIdentity.INTRINSICS_REQUIRE)
    assert identity_fact_may_be(observed, PythonIdentity.INTRINSICS_LOAD)
    assert identity_fact_may_be(observed, PythonIdentity.INTRINSICS_RUNTIME_ACTIVE)


@pytest.mark.parametrize(
    "source,identity",
    [
        (
            "from dataclasses import dataclass as resolved\n@resolved\nclass Item: pass\n",
            PythonIdentity.DATACLASSES_DATACLASS,
        ),
        (
            "import dataclasses as provider\nresolved=provider.dataclass\n@resolved\nclass Item: pass\n",
            PythonIdentity.DATACLASSES_DATACLASS,
        ),
        (
            "from typing import overload as resolved\n@resolved\ndef function(): pass\n",
            PythonIdentity.TYPING_OVERLOAD,
        ),
        (
            "from molt.gpu import kernel as resolved\n@resolved\ndef function(): pass\n",
            PythonIdentity.GPU_KERNEL,
        ),
        (
            "from builtins import staticmethod as resolved\n@resolved\ndef function(): pass\n",
            PythonIdentity.BUILTIN_STATICMETHOD,
        ),
        (
            "from builtins import classmethod as resolved\n@resolved\ndef function(): pass\n",
            PythonIdentity.BUILTIN_CLASSMETHOD,
        ),
        (
            "from builtins import property as resolved\n@resolved\ndef function(): pass\n",
            PythonIdentity.BUILTIN_PROPERTY,
        ),
    ],
)
def test_decorator_identity_follows_resolved_alias(source, identity):
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(), callback_member_writes=0
        ),
    )
    assert facts.expression_is(tree.body[-1].decorator_list[0], identity)


@pytest.mark.parametrize(
    "provider,member,identity",
    [
        ("dataclasses", "dataclass", PythonIdentity.DATACLASSES_DATACLASS),
        ("typing", "overload", PythonIdentity.TYPING_OVERLOAD),
        ("molt.gpu", "kernel", PythonIdentity.GPU_KERNEL),
    ],
)
@pytest.mark.parametrize(
    "replacement", ["def resolved(value): return value\n", "resolved = replacement\n"]
)
def test_decorator_identity_rejects_rebinding_and_noncanonical_provider(
    provider, member, identity, replacement
):
    header = f"from {provider} import {member} as resolved\n"
    definition = "@resolved\ndef function(): pass\n"
    source = header + replacement + definition
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(), callback_member_writes=0
        ),
    )
    assert not facts.expression_is(tree.body[-1].decorator_list[0], identity)
    source = header + definition
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(),
            callback_member_writes=0,
            noncanonical_imports=(provider,),
        ),
    )
    assert not facts.expression_is(tree.body[-1].decorator_list[0], identity)


@pytest.mark.parametrize(
    "statement", ["import dataclasses", "from dataclasses import marker"]
)
def test_noncanonical_provider_import_invalidates_visible_foreign_write(
    tmp_path, statement
):
    import sys
    from tests.process_guard_common import run_guarded_test_process

    (tmp_path / "dataclasses.py").write_text(
        "import __main__\n__main__.FLAG = True\nmarker = 1\n", encoding="utf-8"
    )
    source = "FLAG = False\n" + statement + "\nprint(FLAG)\n"
    observed = run_guarded_test_process(
        [
            sys.executable,
            "-I",
            "-B",
            "-c",
            "import sys\nsys.path.insert(0, sys.argv[1])\nsys.modules.pop('dataclasses', None)\nexec(compile(sys.argv[2], '<local-provider-oracle>', 'exec'), globals())",
            str(tmp_path),
            source,
        ],
        check=True,
        capture_output=True,
        text=True,
    )
    assert observed.stdout.strip() == "True"
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=("FLAG",),
            callback_member_writes=0,
            noncanonical_imports=("dataclasses",),
        ),
    )
    result = facts.expression_result(tree.body[-1].value.args[0])
    assert result.truth is None and not result.value_known


@pytest.mark.parametrize(
    "module,member,identity",
    [
        ("dataclasses", "KW_ONLY", PythonIdentity.DATACLASSES_KW_ONLY),
        ("dataclasses", "InitVar", PythonIdentity.DATACLASSES_INITVAR),
        ("typing", "ClassVar", PythonIdentity.TYPING_CLASSVAR),
        ("dataclasses", "field", PythonIdentity.DATACLASSES_FIELD),
    ],
)
def test_dataclass_annotation_and_field_aliases_have_canonical_identity(
    module, member, identity
):
    import importlib

    source = f"from {module} import {member} as selected\nvalue = selected\n"
    namespace = {}
    exec(compile(source, "<dataclass-member-oracle>", "exec"), namespace)
    assert namespace["value"] is getattr(importlib.import_module(module), member)
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(), callback_member_writes=0
        ),
    )
    assert facts.expression_is(tree.body[-1].value, identity)
    rebound = source.replace(
        "value = selected", "selected = object()\nvalue = selected"
    )
    tree = ast.parse(rebound)
    facts = analyze_python_source_bindings(
        rebound,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(), callback_member_writes=0
        ),
    )
    assert not facts.expression_is(tree.body[-1].value, identity)


def test_closed_activation_globals_preserve_source_callable_class_and_builtin():
    source = "def target(value): return value + 1\nclass Box: pass\ndef use():\n    return target(1), Box(), len(())\nresult = use()\n"
    namespace = {}
    exec(compile(source, "<closed-activation-oracle>", "exec"), namespace)
    assert namespace["result"][0] == 2
    assert type(namespace["result"][1]) is namespace["Box"]
    assert namespace["result"][2] == 0
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(),
            callback_member_writes=0,
            opaque_activation_sources=(),
        ),
    )
    target_call, class_call, builtin_call = tree.body[2].body[0].value.elts
    assert facts.expression_is(target_call.func, PythonIdentity.USER_FUNCTION)
    assert not facts.expression_fact(target_call.func).binding_invalidated
    assert not facts.expression_fact(class_call.func).binding_invalidated
    assert facts.expression_result(class_call.func).source_origins == frozenset(
        {python_node_source_key(tree.body[1])}
    )
    assert facts.expression_is(builtin_call.func, PythonIdentity.BUILTIN_LEN)


def test_closed_activation_history_keeps_initial_and_later_definitions_distinct():
    source = "def initial(): return 'initial'\ndef replacement(): return 'replacement'\ntarget = initial\ndef use(): return target()\nbefore = use()\ntarget = replacement\nafter = use()\n"
    namespace = {}
    exec(compile(source, "<activation-history-oracle>", "exec"), namespace)
    assert (namespace["before"], namespace["after"]) == ("initial", "replacement")
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(),
            callback_member_writes=0,
            opaque_activation_sources=(),
        ),
    )
    read = tree.body[3].body[0].value.func
    assert facts.expression_result(read).source_origins == frozenset(
        {python_node_source_key(tree.body[0]), python_node_source_key(tree.body[1])}
    )


@pytest.mark.parametrize("foreign", [False, True])
def test_closed_activation_still_invalidates_actual_named_writers(foreign):
    source = "def target(): return 'initial'\ndef use(): return target()\n"
    if foreign:
        source += "callback()\nresult = use()\n"
        namespace = {}

        def callback():
            namespace["target"] = lambda: "replacement"

        namespace["callback"] = callback
        writes = ("target",)
    else:
        source += "def mutate():\n    global target\n    target = lambda: 'replacement'\nmutate()\nresult = use()\n"
        namespace = {}
        writes = ()
    exec(compile(source, "<activation-writer-oracle>", "exec"), namespace)
    assert namespace["result"] == "replacement"
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=writes,
            callback_member_writes=0,
            opaque_activation_sources=(),
        ),
    )
    assert facts.expression_fact(tree.body[1].body[0].value.func).binding_invalidated


def test_closed_activation_history_keeps_deletion_unbound():
    source = "def target(): return 1\ndef use(): return target()\nbefore = use()\ndel target\ntry:\n    use()\nexcept NameError:\n    missing = True\n"
    namespace = {}
    exec(compile(source, "<activation-deletion-oracle>", "exec"), namespace)
    assert namespace["before"] == 1 and namespace["missing"]
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(),
            callback_member_writes=0,
            opaque_activation_sources=(),
        ),
    )
    assert not facts.expression_is(
        tree.body[1].body[0].value.func, PythonIdentity.USER_FUNCTION
    )


@pytest.mark.parametrize("nested", [False, True])
def test_opaque_activation_keeps_functiontype_globals_and_enclosing_context(nested):
    from types import FunctionType

    source = "def target(): return 'lexical'\n"
    source += (
        "def outer():\n    def inner(): return target()\n    return inner\n"
        if nested
        else "def outer(): return target()\n"
    )
    namespace = {}
    exec(compile(source, "<recreated-activation-oracle>", "exec"), namespace)
    rebound = FunctionType(namespace["outer"].__code__, {"target": lambda: "foreign"})
    assert (rebound()() if nested else rebound()) == "foreign"
    tree = ast.parse(source)
    outer = tree.body[1]
    read = outer.body[0].body[0].value.func if nested else outer.body[0].value.func
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(),
            callback_member_writes=0,
            opaque_activation_sources=(python_node_source_key(outer),),
        ),
    )
    assert facts.expression_fact(read).binding_invalidated


@pytest.mark.parametrize(
    "expression,escapes", [("target()", False), ("target.__code__", True)]
)
def test_opaque_activation_delta_follows_actual_source_value_consumption(
    tmp_path, expression, escapes
):
    from molt.compiler_analysis.python_source_demands import PythonSourceDemands
    from molt.stdlib_intrinsic_policy import stdlib_module_intrinsic_facts
    from molt.target_python import TargetPythonVersion

    source = "def target(): pass\nvalue = " + expression + "\n"
    namespace = {}
    exec(compile(source, "<code-exposure-oracle>", "exec"), namespace)
    assert (namespace["value"] is namespace["target"].__code__) is escapes
    scan = stdlib_module_intrinsic_facts(
        "entry",
        tmp_path / "entry.py",
        source=source,
        target_python=TargetPythonVersion(3, 12, 0),
    ).import_evidence.source_scan
    engine = PythonSourceDemands(
        require_runtime_import_protocol=lambda module: None,
        admit_imports=lambda *args: None,
        queue_body=lambda *args: None,
    )
    engine.accept("entry", scan)
    engine.drain()
    target = python_node_source_key(ast.parse(source).body[0])
    assert engine.opaque_activation_sources("entry") == ((target,) if escapes else ())
    assert engine.drain_opaque_activation_changes() == (
        frozenset({"entry"}) if escapes else frozenset()
    )
    assert not engine.drain_opaque_activation_changes()


@pytest.mark.parametrize(
    "classinfo", ["plain", "proxy", "metaclass", "decorated", "tuple"]
)
def test_isinstance_on_a_plain_class_does_not_publish_it(
    tmp_path: Path, classinfo: str
) -> None:
    from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
    from molt.compiler_analysis.python_source_demands import PythonSourceDemands
    from molt.stdlib_intrinsic_policy import stdlib_module_intrinsic_facts
    from molt.target_python import TargetPythonVersion

    source = ""
    if classinfo in {"metaclass", "decorated"}:
        source += (
            "class Meta(type):\n"
            "    def __instancecheck__(self, subject):\n"
            "        return True\n"
        )
    if classinfo == "metaclass":
        source += "class Target(metaclass=Meta):\n    pass\n"
    else:
        if classinfo == "decorated":
            source += "def replace_class(cls): return Meta('Replacement', (), {})\n"
            source += "@replace_class\n"
        source += "class Target:\n    pass\n"
    if classinfo == "proxy":
        source += (
            "class Proxy:\n"
            "    @property\n"
            "    def __class__(self):\n"
            "        seen.append(1)\n"
            "        return Target\n"
            "subject = Proxy()\n"
        )
    else:
        source += "subject = object()\n"
    argument = "(Target,)" if classinfo == "tuple" else "Target"
    source += f"seen = []\nmatched = isinstance(subject, {argument})\n"
    namespace: dict[str, object] = {}
    exec(compile(source, "<isinstance-classinfo-oracle>", "exec"), namespace)
    assert namespace["matched"] is (classinfo in {"proxy", "metaclass", "decorated"})
    assert namespace["seen"] == ([1] if classinfo == "proxy" else [])

    scan = stdlib_module_intrinsic_facts(
        "entry",
        tmp_path / "entry.py",
        source=source,
        target_python=TargetPythonVersion(3, 12, 0),
        namespace_premise=PythonNamespacePremise((), 0, 0, ()),
    ).import_evidence.source_scan
    engine = PythonSourceDemands(
        require_runtime_import_protocol=lambda module: None,
        admit_imports=lambda *args: None,
        queue_body=lambda *args: None,
    )
    engine.accept("entry", scan)
    engine.drain()
    classes = {
        item.name: item
        for item in ast.parse(source).body
        if isinstance(item, ast.ClassDef)
    }
    target = classes["Target"]
    assert (
        python_node_source_key(target) in engine.opaque_activation_sources("entry")
    ) is (classinfo in {"metaclass", "decorated", "tuple"})
    if classinfo == "proxy":
        getter = classes["Proxy"].body[0]
        assert ("entry", python_node_source_key(getter)) in engine.body_activations


def test_closed_activation_does_not_bypass_custom_class_mapping():
    source = "class Mapping(dict):\n    def __getitem__(self, key):\n        if key == 'len': return lambda value: 99\n        return super().__getitem__(key)\nclass Meta(type):\n    @classmethod\n    def __prepare__(cls, name, bases): return Mapping()\ndef use():\n    class Box(metaclass=Meta):\n        value = len(())\n    return Box.value\nresult = use()\n"
    namespace = {}
    exec(compile(source, "<class-mapping-activation-oracle>", "exec"), namespace)
    assert namespace["result"] == 99
    tree = ast.parse(source)
    read = next(
        node.func
        for node in ast.walk(tree)
        if isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id == "len"
    )
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(),
            callback_member_writes=0,
            opaque_activation_sources=(),
        ),
    )
    assert not facts.expression_is(read, PythonIdentity.BUILTIN_LEN)


def test_closed_activation_keeps_star_import_builtin_shadow():
    import builtins
    from types import SimpleNamespace

    provider = SimpleNamespace(__all__=["len"], len=lambda value: 99)

    def import_provider(name, *args):
        assert name == "activation_provider"
        return provider

    source = (
        "from activation_provider import *\ndef use(): return len(())\nresult = use()\n"
    )
    namespace = {"__builtins__": dict(vars(builtins), __import__=import_provider)}
    exec(compile(source, "<star-activation-oracle>", "exec"), namespace)
    assert namespace["result"] == 99
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(),
            callback_member_writes=0,
            opaque_activation_sources=(),
        ),
    )
    assert not facts.expression_is(
        tree.body[1].body[0].value.func, PythonIdentity.BUILTIN_LEN
    )


def test_closed_activation_keeps_own_namespace_escape_unknown():
    source = "def target(): return 'initial'\ndef use(): return target()\nowner = globals()\nowner['target'] = lambda: 'replacement'\nresult = use()\n"
    namespace = {}
    exec(compile(source, "<namespace-escape-activation-oracle>", "exec"), namespace)
    assert namespace["result"] == "replacement"
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(),
            callback_member_writes=0,
            opaque_activation_sources=(),
        ),
    )
    assert facts.expression_fact(tree.body[1].body[0].value.func).binding_invalidated


@pytest.mark.parametrize(
    "name,identity",
    [
        ("getattr", PythonIdentity.BUILTIN_GETATTR),
        ("hasattr", PythonIdentity.BUILTIN_HASATTR),
        ("delattr", PythonIdentity.BUILTIN_DELATTR),
    ],
)
def test_attribute_builtin_identity_follows_alias_and_replacement(name, identity):
    source = f"import builtins\nselect = builtins.{name}\nselect(owner, 'member')\n"
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(source)
    assert facts.expression_is(tree.body[-1].value.func, identity)
    # The runtime oracle distinguishes the builtin from a same-spelled value.
    namespace = {"owner": ModuleType("attribute_owner")}
    namespace["owner"].member = 1
    exec(compile(source, "<attribute-builtin-alias>", "exec"), namespace)
    import builtins

    assert namespace["select"] is getattr(builtins, name)
    replaced = f"def {name}(*args): return 99\n{name}(owner, 'member')\n"
    facts = analyze_python_source_bindings(replaced)
    assert not facts.expression_is(ast.parse(replaced).body[-1].value.func, identity)


@pytest.mark.parametrize(
    ("operand", "members"),
    [
        ("'chosen'", {"chosen"}),
        ("str('chosen')", {"chosen"}),
        ("key", {"chosen", "alternate"}),
    ],
)
def test_getattr_selection_transports_callable_and_fallback_sources(
    operand: str, members: set[str]
) -> None:
    source = (
        "import provider\ndef fallback(): return None\n"
        "key = 'chosen' if input() else 'alternate'\n"
        f"value = getattr(provider, {operand}, fallback)\n"
    )
    tree = ast.parse(source)
    call = tree.body[-1].value
    facts = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(),
            callback_member_writes=0,
        ),
    )
    selected = python_source_projection_key(call, PythonSourceProjection.CALL_ATTRIBUTE)
    assert {
        name for site, name, _ in facts.source_attributes if site == selected
    } == members
    origins = facts.expression_result(call).source_origins
    assert selected in origins
    assert python_node_source_key(tree.body[1]) in origins
    # A supplied default is a retained return alternative, never a callback.
    assert not any(
        ref.source == python_node_source_key(tree.body[1])
        and ref.phase in {"call", "escape", "expose"}
        for ref in facts.expression_fact(call).deferred_execution
    )


def test_immutable_tuple_keeps_positions_while_callback_expires_mutable_descendants():
    source = (
        "def run(callback):\n"
        "    values = [1]\n"
        "    pair = (values, 'stable')\n"
        "    callback(values)\n"
        "    marker = pair[1]\n"
        "    element = pair[0][0]\n"
        "    return marker, element\n"
    )
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(source, policy=NO_FRAME_LOCALS_WRITER)
    marker = tree.body[0].body[3].value
    element = tree.body[0].body[4].value
    assert facts.static_value(marker) == "stable"
    assert not facts.expression_result(element).value_known
    namespace = {}
    exec(compile(source, "<tuple-mutation-oracle>", "exec"), namespace)
    assert namespace["run"](lambda values: values.__setitem__(0, 99)) == ("stable", 99)


@pytest.mark.parametrize("callee", ["read", "alias"])
def test_native_attribute_reader_identity_tracks_alias_and_rebinding(callee):
    source = (
        "from _intrinsics import require_intrinsic\n"
        "read = require_intrinsic('molt_dataclasses_init_globals')\n"
        "alias = read\nimport provider\n" + f"{callee}(provider)\n"
    )
    tree = ast.parse(source)
    policy = PythonBindingPolicy(
        foreign_namespace_writes=(),
        callback_member_writes=0,
        opaque_activation_sources=(),
    )
    facts = analyze_python_source_bindings(source, policy=policy)
    assert facts.expression_is(
        tree.body[-1].value.func, PythonIdentity.INTRINSIC_DATACLASSES_INIT_GLOBALS
    )
    assert any(name == "__dict__" for _, name, _ in facts.source_attributes)
    replaced = (
        source.rsplit(f"{callee}(provider)", 1)[0]
        + f"{callee} = unknown\n{callee}(provider)\n"
    )
    facts = analyze_python_source_bindings(replaced, policy=policy)
    call = ast.parse(replaced).body[-1].value
    assert not facts.expression_is(
        call.func, PythonIdentity.INTRINSIC_DATACLASSES_INIT_GLOBALS
    )
    assert not facts.source_attributes


@pytest.mark.parametrize("call", ["getattr", "hasattr", "delattr", "foreign"])
def test_unknown_attribute_selector_or_callee_keeps_module_exposure(call):
    from molt.compiler_analysis.python_source_keys import PythonElementProtocol

    source = f"import provider\nmember = selector\n{call}(provider, member)\n"
    tree = ast.parse(source)
    facts = analyze_python_source_bindings(source)
    module_source = python_node_source_key(tree.body[0].names[0])
    call_fact = facts.expression_fact(tree.body[-1].value)
    if call == "getattr":
        projection = python_source_projection_key(
            tree.body[-1].value, PythonSourceProjection.CALL_REFLECTED_BUILTINS
        )
        assert any(
            ref.source == projection and ref.phase == "read"
            for ref in call_fact.deferred_execution
        )
        assert any(
            element.owner == projection
            and element.protocol is PythonElementProtocol.REFLECTED_BUILTINS
            and module_source in element.origins
            for element in facts.source_elements
        )
        return
    assert any(
        ref.source == module_source
        and ref.phase in {"expose", "escape", "opaque_argument"}
        for ref in call_fact.deferred_execution
    )


@pytest.mark.parametrize(
    "mutation",
    [
        "victim.__code__ = replacement.__code__",
        "setattr(victim, '__code__', replacement.__code__)",
    ],
)
def test_function_attribute_mutation_invalidates_closed_source_activation(
    tmp_path, mutation
):
    from molt.compiler_analysis.python_source_demands import PythonSourceDemands
    from molt.stdlib_intrinsic_policy import stdlib_module_intrinsic_facts
    from molt.target_python import TargetPythonVersion

    source = (
        "def victim(value): return 'old'\n"
        "def replacement(value): return 'new'\n" + mutation + "\n"
    )
    namespace = {}
    exec(compile(source, "<function-mutation-oracle>", "exec"), namespace)
    assert namespace["victim"](None) == "new"
    scan = stdlib_module_intrinsic_facts(
        "entry",
        tmp_path / "entry.py",
        source=source,
        target_python=TargetPythonVersion(3, 12, 0),
    ).import_evidence.source_scan
    engine = PythonSourceDemands(
        require_runtime_import_protocol=lambda module: None,
        admit_imports=lambda *args: None,
        queue_body=lambda *args: None,
    )
    engine.accept("entry", scan)
    engine.drain()
    victim = python_node_source_key(ast.parse(source).body[0])
    assert victim in engine.opaque_activation_sources("entry")


def test_exposed_namespace_tracks_late_callable_publication(tmp_path):
    from molt.compiler_analysis.python_source_demands import (
        PythonSourceDemands,
        PythonNamespaceOwnership,
        SourceCandidate,
    )
    from molt.stdlib_intrinsic_policy import stdlib_module_intrinsic_facts
    from molt.target_python import TargetPythonVersion

    namespace = {}
    view = namespace
    source = "def callback(): return 42\n"
    exec(compile(source, "<late-namespace-oracle>", "exec"), namespace)
    assert view["callback"]() == 42
    bodies = []
    engine = PythonSourceDemands(
        require_runtime_import_protocol=lambda module: None,
        admit_imports=lambda *args: None,
        queue_body=lambda module, owner, arguments: bodies.append(owner),
    )

    def scan(text):
        return stdlib_module_intrinsic_facts(
            "api",
            tmp_path / "api.py",
            source=text,
            target_python=TargetPythonVersion(3, 12, 0),
        ).import_evidence.source_scan

    engine.accept("api", scan("pass\n"))
    engine.activate(
        SourceCandidate(
            "api",
            None,
            "namespace",
            namespace_ownership=PythonNamespaceOwnership.BORROWED,
        ),
        "expose",
    )
    engine.drain()
    assert not bodies
    engine.accept("api", scan(source))
    engine.drain()
    assert python_node_source_key(ast.parse(source).body[0]) in bodies


_HOOK_TAIL = "    raise AttributeError(f'no attribute {name!r}')\n"


@pytest.mark.parametrize(
    "body, expected",
    [
        # asyncio's PEP 562 shape: a terminal chain, then narrowed uses.
        (
            "    if name == 'log':\n        mod = 1\n"
            "    elif name in ('locks', 'queues'):\n        mod = 2\n"
            "    else:\n"
            + "    "
            + _HOOK_TAIL
            + "    globals()[name] = mod\n    return mod\n",
            frozenset({"log", "locks", "queues"}),
        ),
        ("    if 'a' != name:\n        return 0\n" + _HOOK_TAIL, frozenset({"a"})),
        (
            "    if name not in ['a', 'b']:\n"
            + "    "
            + _HOOK_TAIL
            + "    return name\n",
            None,
        ),
        ("    return 0\n", frozenset()),
        # Implicit reads and rebinding of the parameter.
        (
            "    name += '_impl'\n    if name == 'log_impl':\n        return 1\n"
            + _HOOK_TAIL,
            None,
        ),
        (
            "    if (name := name.lower()) == 'a':\n        return 1\n" + _HOOK_TAIL,
            None,
        ),
        ("    for name in ():\n        pass\n" + _HOOK_TAIL, None),
        (
            "    try:\n        pass\n    except Exception as name:\n        pass\n"
            + _HOOK_TAIL,
            None,
        ),
        ("    import name\n" + _HOOK_TAIL, None),
        ("    def name():\n        pass\n" + _HOOK_TAIL, None),
        ("    del name\n", None),
        # A pattern or guard that names the parameter is not a literal test.
        (
            "    match name:\n        case 'a':\n            return 1\n" + _HOOK_TAIL,
            None,
        ),
        ("    match 0:\n        case name:\n            return 1\n", None),
        # Nested scopes and frame readers observe the binding.
        ("    return lambda: name\n", None),
        ("    return [x for x in name]\n", None),
        ("    def inner(value=name):\n        return value\n    return inner\n", None),
        ("    if name == 'a':\n        return locals()\n" + _HOOK_TAIL, None),
        (
            "    reader = vars\n    if name == 'a':\n        return reader()\n"
            + _HOOK_TAIL,
            None,
        ),
        # Value uses outside literal tests and narrowed regions.
        ("    return name\n", None),
        ("    return len(name)\n", None),
        ("    return globals()[name]\n", None),
        ("    if name:\n        return 1\n" + _HOOK_TAIL, None),
        ("    if name < 'm':\n        return 1\n" + _HOOK_TAIL, None),
        ("    if name in 'abc':\n        return 1\n" + _HOOK_TAIL, None),
        ("    if 'a' == name == 'a':\n        return 1\n" + _HOOK_TAIL, None),
        (
            "    if name == 'a' or name == 'b':\n        return name\n" + _HOOK_TAIL,
            None,
        ),
        # Only `==` and `in` narrow, and only a terminal chain hides later code
        # from outside arguments (adversarial review, 2026-11-07: accepting
        # `!=`/`not in`, or any positive `if`, collapses a hook unsoundly).
        # A negative test observes one literal soundly; it never narrows a use.
        ("    if name != 'x':\n        return 1\n" + _HOOK_TAIL, frozenset({"x"})),
        ("    if name != 'x':\n        return name\n" + _HOOK_TAIL, None),
        ("    if name not in ('a', 'b'):\n        return name\n" + _HOOK_TAIL, None),
        ("    if name == 'x':\n        pass\n    return name\n", None),
        ("    raise AttributeError(f'{name:>10}')\n", None),
        ("    raise AttributeError('x') from name\n", None),
        ("    raise AttributeError(str(name))\n", None),
    ],
)
def test_parameter_literal_classes_admit_only_literal_observation(body, expected):
    """Each refused case is a way the binding flow could see more of the value.

    A collapsible parameter shares one body analysis for every argument outside
    its literal set (python_parameter_classes); the oracle that the shared
    analysis equals the exact one is in test_source_pure_import_requests.
    """
    source = "def hook(name):\n" + body
    index = analyze_python_source_bindings(source)
    hook = python_node_source_key(ast.parse(source).body[0])
    assert dict(index.source_activation_partitions)[hook] == (expected,)


def test_parameter_literal_classes_message_needs_typed_callee_without_source_reach():
    """A raise may hold the parameter only when no source callable receives it.

    A source class shadowing the builtin receives the message, so its call
    reaches source; the builtin's callee identity is a catalogued exception
    class (``role = "exception_class"``), never a spelled name.
    """
    builtin = "def hook(name):\n    if name == 'a':\n        return 1\n" + _HOOK_TAIL
    shadowed = "class AttributeError(Exception):\n    pass\n" + builtin
    for source, expected in ((builtin, frozenset({"a"})), (shadowed, None)):
        tree = ast.parse(source)
        hook = python_node_source_key(tree.body[-1])
        index = analyze_python_source_bindings(source)
        assert dict(index.source_activation_partitions)[hook] == (expected,)


def test_one_literal_plan_resolves_current_call_publication() -> None:
    from molt.compiler_analysis.python_parameter_classes import (
        CallEvidence,
        ParameterLiteralPlan,
    )

    (node,) = ast.parse(
        "def hook(name):\n"
        "    if name == 'a': return 1\n"
        "    raise AttributeError(f'unknown {name}')\n"
    ).body
    assert isinstance(node, ast.FunctionDef)
    plan = ParameterLiteralPlan(node)

    def builtin(_: ast.Call) -> CallEvidence:
        return CallEvidence(PythonIdentity.BUILTIN_ATTRIBUTEERROR, False)

    def source(_: ast.Call) -> CallEvidence:
        return CallEvidence(PythonIdentity.BUILTIN_ATTRIBUTEERROR, True)

    def frame(_: ast.Call) -> CallEvidence:
        return CallEvidence(PythonIdentity.BUILTIN_VARS, False)

    assert plan.resolve(lambda _: None) == (None,)
    assert plan.resolve(builtin) == (frozenset({"a"}),)
    assert plan.resolve(source) == (None,)
    assert plan.resolve(frame) == (None,)
    assert plan.resolve(builtin) == (frozenset({"a"}),)


def test_parameter_literal_classes_align_with_positional_parameters():
    source = (
        "def pick(kind, /, other, *rest, flag, **extra):\n"
        "    if kind in ('a', 'b'):\n        return other\n"
        "    raise ValueError(f'bad {kind}')\n"
    )
    index = analyze_python_source_bindings(source)
    (partition,) = index.source_activation_partitions
    (declaration,) = index.source_callable_declarations
    assert declaration.owner == partition.owner
    assert len(declaration.positional) == 2
    assert partition.classes == (frozenset({"a", "b"}), None)


@pytest.mark.parametrize(
    ("prefix", "plain"),
    [
        ("class A:\n    pass\n", True),
        ("class A:\n    pass\nclass M(A):\n    pass\n", True),
        ("class Meta(type):\n    pass\nclass A(metaclass=Meta):\n    pass\n", False),
        (
            "class A:\n    def __init_subclass__(cls):\n        pass\n",
            True,
        ),
        ("class A:\n    pass\nA = make()\n", False),
        ("from foreign import A\n", False),
        # An earlier class creation that runs Python may rebind A.
        ("class A:\n    pass\nclass M(A, flag=1):\n    pass\n", False),
    ],
)
def test_a_plain_class_base_keeps_a_plain_class_namespace(
    prefix: str, plain: bool
) -> None:
    """The metaclass determines the body mapping. An inherited subclass hook
    runs after the body has finished using that mapping."""
    source = prefix + "class B(A):\n    def m(self):\n        return 1\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    body = tree.body[-1].body[0]
    fact = index.statement_fact(body)
    assert fact is not None
    assert (not fact.effects & python_binding_flow.EXECUTES_ARBITRARY_PYTHON) is plain


@pytest.mark.parametrize(
    ("target", "writer", "invalidated"),
    [
        # Before PEP 667 no frame proxy writes a fast local.
        ((3, 12), "m:1", False),
        # From 3.13 a callback may, but only while the program holds a writer.
        ((3, 15), "m:1", True),
        ((3, 15), None, False),
    ],
)
def test_callback_exposes_locals_only_to_a_frame_locals_writer(
    target: tuple[int, int], writer: str | None, invalidated: bool
) -> None:
    source = "def run(probe):\n    x = 1\n    probe < 0\n    return x\n"
    index = analyze_python_source_bindings(
        source,
        policy=PythonBindingPolicy(target_python=target, frame_locals_writer=writer),
    )
    read = [
        node
        for node in ast.walk(ast.parse(source))
        if isinstance(node, ast.Name)
        and node.id == "x"
        and isinstance(node.ctx, ast.Load)
    ][-1]
    fact = index.expression_fact(read)
    assert fact is not None
    assert fact.binding_invalidated is invalidated
    assert (fact.static_value == 1) is not invalidated


_TYPE_TEMPORARY_SOURCE = """
class Plain:
    pass


value = Plain()
held = type(value) is Plain
temporary = type(Plain()) is Plain


def held_in_function(value):
    return type(value) is Plain
"""


def _metaclass_finalizer_events(release_while_bound: bool) -> list[str]:
    """The CPython oracle: a class lives through each instance's class edge,
    so dropping `type(value)` while `value` stays bound never releases it,
    even under a metaclass with `__del__`; a temporary operand may."""
    events: list[str] = []

    class Meta(type):
        def __del__(cls) -> None:
            events.append("class released")

    if release_while_bound:
        instance = Meta("Dying", (), {})()
        assert (type(instance) is Meta) is False
    else:
        assert (type(Meta("Dying", (), {})()) is Meta) is False
    gc.collect()
    return events


def test_type_of_a_bound_value_releases_without_running_code() -> None:
    # HF-971: the release of a `type(x)` temporary runs no code while `x`
    # stays bound (its class edge holds the class).
    assert _metaclass_finalizer_events(release_while_bound=True) == []
    tree = ast.parse(_TYPE_TEMPORARY_SOURCE)
    index = analyze_python_source_bindings(_TYPE_TEMPORARY_SOURCE)
    fact = index.statement_fact(tree.body[2])
    assert fact is not None
    assert not fact.effects & python_binding_flow.RUNS_FINALIZER


def test_type_of_a_temporary_value_may_release_its_class() -> None:
    assert _metaclass_finalizer_events(release_while_bound=False) == ["class released"]
    tree = ast.parse(_TYPE_TEMPORARY_SOURCE)
    index = analyze_python_source_bindings(_TYPE_TEMPORARY_SOURCE)
    fact = index.statement_fact(tree.body[3])
    assert fact is not None
    assert fact.effects & python_binding_flow.RUNS_FINALIZER


@pytest.mark.xfail(
    strict=True,
    reason="HF-971: an activation scope's `type` is guarded builtin | OTHER "
    "before the writer premise exists, so `type(value)` stays an unknown call",
)
def test_type_of_a_bound_value_in_a_function_runs_no_code() -> None:
    tree = ast.parse(_TYPE_TEMPORARY_SOURCE)
    index = analyze_python_source_bindings(_TYPE_TEMPORARY_SOURCE)
    fact = index.statement_fact(tree.body[4].body[0])
    assert fact is not None
    assert not fact.effects & python_binding_flow.RUNS_FINALIZER


@pytest.mark.parametrize(
    ("source", "writes", "initializer_positions"),
    [
        (
            "def run():\n    value = 'known'\n    callback()\n    return value\n",
            (),
            (0,),
        ),
        (
            "class C:\n    value = 1\ndef run():\n    local = C\n"
            "    callback()\n    return local\n",
            ("synthetic",),
            (0,),
        ),
        (
            "def render(value):\n    return repr(value)\n",
            ("repr",),
            (0,),
        ),
        (
            "def write(key):\n    globals()[key] = 1\nobserved = provider\n"
            "def run():\n    return observed\n",
            ("provider",),
            (0,),
        ),
        (
            "def write(key):\n    globals()[key] = 1\nobserved = repr(1)\n"
            "def run():\n    return observed\n",
            ("__builtins__",),
            (0, 0),
        ),
        (
            "observed = provider\ndef run():\n    return observed\n",
            ("provider",),
            (0, 0),
        ),
        (
            "import importlib\ncallback()\n"
            "value = importlib.import_module('.child', __package__)\n"
            "def run():\n    return value\n",
            ("__package__",),
            (0, 1),
        ),
        (
            "from provider import mutable\ncallback()\nraise Exception()\n",
            ("mutable",),
            (0, 0),
        ),
        (
            "def saved():\n    return result\nresult = repr(1)\nlast = saved\n",
            ("repr",),
            (0, 1),
        ),
    ],
)
def test_initializer_revision_matches_fresh_binding_facts(
    monkeypatch: pytest.MonkeyPatch,
    source: str,
    writes: tuple[str, ...],
    initializer_positions: tuple[int, ...],
) -> None:
    flow = python_binding_flow
    positions: list[int] = []
    execute = flow._Analyzer._execute_initializer

    def observe(
        analyzer: python_binding_flow._Analyzer,
        entry: int,
        continuation: python_binding_flow._InitializerContinuation | None = None,
    ) -> None:
        positions.append(0 if continuation is None else 1)
        execute(analyzer, entry, continuation)

    monkeypatch.setattr(flow._Analyzer, "_execute_initializer", observe)
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    initial = PythonBindingPolicy(
        target_python=(3, 15),
        foreign_namespace_writes=(),
        foreign_namespace_universe=frozenset((*writes, "C", "callback", "provider")),
        opaque_activation_sources=(),
        callback_member_writes=0,
        frame_locals_writer=None,
    )
    revised = replace(
        initial, frame_locals_writer="frame writer", foreign_namespace_writes=writes
    )
    with flow.python_binding_revision_scope():
        analyze_python_source_bindings(source, policy=initial)
        result = analyze_python_source_bindings(source, policy=revised)
    assert tuple(positions) == initializer_positions

    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    fresh = analyze_python_source_bindings(source, policy=revised)
    assert (
        replace(result, state_count=fresh.state_count, telemetry=fresh.telemetry)
        == fresh
    )


@pytest.mark.parametrize(
    ("expression", "isolated"),
    [
        ("[[len(item) for item in row] for row in values]", True),
        ("[(len(row), lambda: row) for row in values]", False),
    ],
)
def test_opacity_revision_preserves_comprehension_scope_ownership(
    expression: str, isolated: bool, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = (
        f"def changed(values): return {expression}\n"
        "def sibling(): return len(())\n"
        "def final(): return len([1])\n"
    )
    tree = ast.parse(source)
    changed = python_node_source_key(tree.body[0])
    policy = python_binding_flow.PythonBindingPolicy(
        foreign_namespace_writes=(),
        foreign_namespace_universe=frozenset({"len"}),
        opaque_activation_sources=(),
        callback_member_writes=0,
    )
    revised = replace(policy, opaque_activation_sources=(changed,))
    jobs = []
    analyze_job = python_binding_flow._Analyzer._analyze_function_job

    def record(
        owner: python_binding_flow._Analyzer,
        job: python_binding_flow._FunctionJob,
        outer_state: int,
    ) -> None:
        jobs.append(python_node_source_key(job.node))
        analyze_job(owner, job, outer_state)

    monkeypatch.setattr(python_binding_flow._Analyzer, "_analyze_function_job", record)
    monkeypatch.setattr(
        python_binding_flow, "_CORE_CACHE", python_binding_flow._BindingCache()
    )
    with python_binding_flow.python_binding_revision_scope():
        python_binding_flow.analyze_python_source_bindings(source, policy=policy)
        jobs.clear()
        actual = python_binding_flow.analyze_python_source_bindings(
            source, policy=revised
        )
        if isolated:
            assert jobs == [changed]
        else:
            assert python_node_source_key(tree.body[1]) in jobs
            assert any(key[-1] == "Lambda" for key in jobs)

    monkeypatch.setattr(
        python_binding_flow, "_CORE_CACHE", python_binding_flow._BindingCache()
    )
    fresh = python_binding_flow.analyze_python_source_bindings(source, policy=revised)
    assert (
        replace(actual, state_count=fresh.state_count, telemetry=fresh.telemetry)
        == fresh
    )


def test_successive_opacity_revisions_match_each_fresh_transfer(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from molt.compiler_analysis.python_source_keys import python_source_digest

    source = (
        "def first(): return helper(sibling)\n"
        "def other(): return sorted(())\n"
        "def helper(*args): return 1\n"
        "def sibling(): pass\n"
        "if False:\n    def projected_only(): pass\n"
    )
    tree = ast.parse(source)
    digest = python_source_digest(source)
    first, other, helper = map(python_node_source_key, tree.body[:3])
    base = python_binding_flow.PythonBindingPolicy(
        foreign_namespace_writes=(),
        foreign_namespace_universe=frozenset(
            {"helper", "sibling", "sorted", "projected_only"}
        ),
        opaque_activation_sources=(),
        callback_member_writes=0,
    ).flow_policy()
    inputs = ((), (first,), (first, other), (other,), ())
    policies = [replace(base, opaque_activation_sources=active) for active in inputs]
    fresh = [
        python_binding_flow._Analyzer(policy, digest).analyze(tree)
        for policy in policies
    ]
    jobs = []
    analyze_job = python_binding_flow._Analyzer._analyze_function_job

    def record(
        owner: python_binding_flow._Analyzer,
        job: python_binding_flow._FunctionJob,
        state: int,
    ) -> None:
        jobs.append(python_node_source_key(job.node))
        analyze_job(owner, job, state)

    monkeypatch.setattr(python_binding_flow._Analyzer, "_analyze_function_job", record)
    with python_binding_flow.python_binding_revision_scope():
        for index, (policy, cold) in enumerate(zip(policies, fresh, strict=True)):
            jobs.clear()
            actual = python_binding_flow._Analyzer(policy, digest).analyze(tree)
            if index in (1, 3):
                assert jobs == [first]
            if index == 2:
                assert jobs == [other]
            assert (
                replace(
                    actual,
                    facts=replace(
                        actual.facts,
                        state_count=cold.facts.state_count,
                        telemetry=cold.facts.telemetry,
                    ),
                )
                == cold
            )


@pytest.mark.parametrize(
    "body",
    [
        "if value == 'left': return len([value])\n    return len([])",
        "return [value for _ in (0,)]",
        "def read(): return value\n    return read",
        "if value == 'left':\n"
        "        def read(): return value\n"
        "        return read\n"
        "    return len([])",
    ],
    ids=["branch", "comprehension", "closure", "changed-definition"],
)
def test_successive_argument_revisions_match_each_fresh_transfer(body: str) -> None:
    from molt.compiler_analysis.python_binding_facts import PythonStringAlternatives

    flow = python_binding_flow
    source = (
        f"def first(value):\n    {body}\n"
        "def other(value): return len([value])\n"
        "def sibling(): return sorted(())\n"
    )
    tree = ast.parse(source)
    digest = python_source_digest(source)
    first, other = tree.body[:2]
    parameter = python_node_source_key(first.args.args[0])
    other_parameter = python_node_source_key(other.args.args[0])
    base = PythonBindingFlowPolicy(
        foreign_namespace_writes=(),
        foreign_namespace_universe=frozenset({"len", "sorted"}),
        opaque_activation_sources=(),
        callback_member_writes=0,
    )
    policies = [
        replace(base, activation_argument_values=arguments)
        for arguments in (
            (),
            ((parameter, "left"),),
            ((parameter, "right"),),
            ((parameter, PythonStringAlternatives(frozenset({"left", "right"}))),),
            (
                (
                    parameter,
                    PythonStringAlternatives(frozenset({"left", "right", "tail"})),
                ),
            ),
            ((parameter, "right"), (other_parameter, "sibling")),
            (),
        )
    ]
    # Fresh transfers are the semantic oracle, including branch-dependent
    # closures and definition queues that must refuse independent replay.
    expected = [flow._Analyzer(policy, digest).analyze(tree) for policy in policies]
    with flow.python_binding_revision_scope():
        for policy, cold in zip(policies, expected, strict=True):
            actual = flow._Analyzer(policy, digest).analyze(tree)
            assert (
                replace(
                    actual,
                    facts=replace(
                        actual.facts,
                        state_count=cold.facts.state_count,
                        telemetry=cold.facts.telemetry,
                    ),
                )
                == cold
            )


@pytest.mark.parametrize("frame_writer", [None, "possible frame writer"])
@pytest.mark.parametrize("replacement", ["", "    alias = 'rebound'\n"])
def test_joined_string_activation_retains_one_frame_and_existing_expiry(
    frame_writer: str | None, replacement: str
) -> None:
    from types import SimpleNamespace
    from molt.compiler_analysis.python_binding_facts import PythonStringAlternatives

    source = (
        "import sys\n"
        "def install(name, value):\n"
        "    alias = name\n" + replacement + "    sys.modules[alias] = value\n"
        "install('asyncio.base_events', None)\n"
        "install('asyncio.tasks', None)\n"
    )
    tree = ast.parse(source)
    owner = tree.body[1]
    assert isinstance(owner, ast.FunctionDef)
    source_key = python_node_source_key(owner)
    unbound = analyze_python_source_bindings(source)
    actuals = [
        call.argument_strings[0]
        for call in unbound.source_calls
        if call.callees == {source_key}
    ]
    assert len(actuals) == 2 and all(type(value) is str for value in actuals)
    domain = PythonStringAlternatives(
        frozenset(value for value in actuals if value is not None)
    )
    parameter = python_node_source_key(owner.args.args[0])
    policy = PythonBindingFlowPolicy(
        frame_locals_writer=frame_writer,
        activation_argument_values=((parameter, domain),),
    )
    analyzer = python_binding_flow._Analyzer(policy, python_source_digest(source))
    facts = analyzer.analyze(tree).facts
    assert len(analyzer.function_jobs) == 1
    target = owner.body[-1].targets[0]
    assert isinstance(target, ast.Subscript)
    selected = facts.static_value(target.slice)
    assert selected == (None if frame_writer else "rebound" if replacement else domain)
    # Execute the authored calls against an independent module-cache mapping.
    cache: dict[str, object] = {}
    namespace = {"sys": SimpleNamespace(modules=cache)}
    executable = ast.Module(body=tree.body[1:], type_ignores=[])
    exec(compile(executable, "<joined-activation-oracle>", "exec"), namespace)
    assert set(cache) == ({"rebound"} if replacement else domain.values)
    # A joined name is never a guessed singleton or an exact fresh module.
    if not replacement:
        first_read = owner.body[0].value
        result = facts.expression_result(first_read)
        assert result.kind == "str" and not result.value_known
        assert "asyncio.tasks" in domain.values  # registered loader refusal name


def test_empty_joined_activation_does_not_mean_an_unknown_actual() -> None:
    from molt.compiler_analysis.python_binding_facts import PythonStringAlternatives

    with pytest.raises(ValueError, match="nonempty exact strings"):
        PythonBindingFlowPolicy(
            activation_argument_values=(
                ((1, 0, 1, 1, "arg"), PythonStringAlternatives(frozenset())),
            )
        )


@pytest.mark.parametrize("change", ["opaque", "frame-writer"])
def test_local_literal_call_coverage_revisions_match_fresh_transfer(
    change: str,
) -> None:
    source = (
        "def outer():\n"
        "    def helper(name):\n"
        "        if name:\n            import chosen\n"
        "        else:\n            import fallback\n"
        "    helper('left')\n    helper('right')\n"
        "outer()\n"
    )
    tree = ast.parse(source)
    parent = tree.body[0]
    assert isinstance(parent, ast.FunctionDef)
    helper = parent.body[0]
    assert isinstance(helper, ast.FunctionDef)
    admission = _PythonAstDigestAdmission.for_tree(tree)
    base = PythonBindingFlowPolicy(
        opaque_activation_sources=(),
        frame_locals_writer=None,
        foreign_namespace_writes=(),
        callback_member_writes=0,
    )
    changed = (
        replace(base, opaque_activation_sources=(python_node_source_key(helper),))
        if change == "opaque"
        else replace(base, frame_locals_writer="possible writer")
    )
    policies = (base, changed, base)
    fresh = []
    for policy in policies:
        analyzer = python_binding_flow._Analyzer(policy, admission.digest)
        fresh.append(analyzer.analyze(tree, ast_digest_admission=admission).facts)
        raw = (
            python_binding_flow._Analyzer(policy, admission.digest).analyze(tree).facts
        )
        assert (
            replace(
                raw, state_count=fresh[-1].state_count, telemetry=fresh[-1].telemetry
            )
            == fresh[-1]
        )
        assert len(analyzer.function_jobs) == 2  # one parent and one joined helper
    fallback = helper.body[0]
    assert isinstance(fallback, ast.If)
    assert fresh[0].statement_fact(fallback.orelse[0]) is None
    assert fresh[1].statement_fact(fallback.orelse[0]) is not None
    with python_binding_flow.python_binding_revision_scope():
        for policy, expected in zip(policies, fresh, strict=True):
            actual = (
                python_binding_flow._Analyzer(policy, admission.digest)
                .analyze(tree, ast_digest_admission=admission)
                .facts
            )
            assert (
                replace(
                    actual,
                    state_count=expected.state_count,
                    telemetry=expected.telemetry,
                )
                == expected
            )


def test_body_selections_share_only_their_unchanged_job_prefix(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    flow = python_binding_flow
    tree = ast.parse(
        "def earlier(): return 0\n"
        "def root(value):\n"
        "    def first(): return value\n"
        "    def second(): return value + 1\n"
        "    return first\n"
    )
    earlier, root = tree.body
    assert isinstance(root, ast.FunctionDef)
    first, second = root.body[:2]
    admission = _PythonAstDigestAdmission.for_tree(tree)
    policies = [
        PythonBindingFlowPolicy(
            target_python=(3, 15),
            foreign_namespace_writes=(),
            foreign_namespace_universe=frozenset(),
            opaque_activation_sources=(),
            callback_member_writes=0,
            deferred_binding_path=frozenset(map(admission.source_key, nodes)),
        )
        for nodes in ((root, first), (root, second), (earlier, root, second))
    ]

    def analyze(
        policy: PythonBindingFlowPolicy,
    ) -> python_binding_flow.PythonBindingFacts:
        return flow.analyze_python_binding_facts(
            tree,
            source_digest=admission.digest,
            ast_digest_admission=admission,
            policy=policy,
        )

    fresh = [analyze(policy) for policy in policies]
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    jobs: list[PythonSourceKey] = []
    analyze_job = flow._Analyzer._analyze_function_job

    def observe(
        analyzer: python_binding_flow._Analyzer,
        job: python_binding_flow._FunctionJob,
        state: int,
    ) -> None:
        jobs.append(admission.source_key(job.node))
        analyze_job(analyzer, job, state)

    monkeypatch.setattr(flow._Analyzer, "_analyze_function_job", observe)
    expected_jobs = ((root, first), (second,), (earlier, root, second))
    with flow.python_binding_revision_scope():
        for policy, expected, nodes in zip(policies, fresh, expected_jobs, strict=True):
            jobs.clear()
            actual = analyze(policy)
            assert (
                replace(
                    actual,
                    state_count=expected.state_count,
                    telemetry=expected.telemetry,
                )
                == expected
            )
            assert jobs == list(map(admission.source_key, nodes))


def test_selected_bodies_share_completed_initializer_revision(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    flow = python_binding_flow
    tree = ast.parse(
        "import importlib\n"
        "callback()\n"
        "value = importlib.import_module('.child', __package__)\n"
        "def first(): return value\n"
        "def second(): return value\n"
    )
    first, second = map(python_node_source_key, tree.body[-2:])
    admission = _PythonAstDigestAdmission.for_tree(tree)
    initial = PythonBindingFlowPolicy(
        target_python=(3, 15),
        foreign_namespace_writes=(),
        foreign_namespace_universe=frozenset({"__package__", "callback"}),
        opaque_activation_sources=(),
        callback_member_writes=0,
        frame_locals_writer=None,
        deferred_binding_path=frozenset({first}),
    )
    revised = replace(
        initial,
        frame_locals_writer="frame writer",
        foreign_namespace_writes=("__package__",),
    )
    policies = (
        initial,
        revised,
        replace(revised, deferred_binding_path=frozenset({second})),
    )

    def analyze(
        policy: PythonBindingFlowPolicy,
    ) -> python_binding_flow.PythonBindingFacts:
        return flow.analyze_python_binding_facts(
            tree,
            source_digest=admission.digest,
            ast_digest_admission=admission,
            policy=policy,
        )

    fresh = [analyze(policy) for policy in policies]
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    suffixes: list[PythonBindingFlowPolicy] = []
    execute = flow._Analyzer._execute_initializer

    def observe(
        analyzer: python_binding_flow._Analyzer,
        entry: int,
        continuation: python_binding_flow._InitializerContinuation | None = None,
    ) -> None:
        if continuation is not None:
            suffixes.append(analyzer.policy)
        execute(analyzer, entry, continuation)

    monkeypatch.setattr(flow._Analyzer, "_execute_initializer", observe)
    with flow.python_binding_revision_scope():
        for policy, expected in zip(policies, fresh, strict=True):
            actual = analyze(policy)
            assert (
                replace(
                    actual,
                    state_count=expected.state_count,
                    telemetry=expected.telemetry,
                )
                == expected
            )
    assert suffixes == [revised]


def test_selected_bodies_reuse_initializer_with_open_namespace(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    flow = python_binding_flow
    tree = ast.parse(
        "fallback = sorted\n"
        "def first(value): return fallback(value)\n"
        "def second(value): return len(value)\n"
    )
    first, second = map(python_node_source_key, tree.body[1:])
    admission = _PythonAstDigestAdmission.for_tree(tree)
    base = PythonBindingFlowPolicy(
        target_python=(3, 13),
        opaque_activation_sources=(),
        frame_locals_writer=None,
        foreign_namespace_writes=None,
        deferred_binding_path=frozenset(),
    )
    policies = (
        base,
        replace(base, deferred_binding_path=frozenset({first})),
        replace(
            base,
            deferred_binding_path=frozenset({second}),
            opaque_activation_sources=(second,),
        ),
        replace(base, frame_locals_writer="possible frame writer"),
        replace(base, foreign_namespace_writes=("fallback",)),
    )

    def analyze(
        policy: PythonBindingFlowPolicy,
    ) -> python_binding_flow.PythonBindingFacts:
        return flow.analyze_python_binding_facts(
            tree,
            source_digest=admission.digest,
            ast_digest_admission=admission,
            policy=policy,
        )

    fresh = [analyze(policy) for policy in policies]
    monkeypatch.setattr(flow, "_CORE_CACHE", flow._BindingCache())
    calls: list[PythonBindingFlowPolicy] = []
    original = flow._Analyzer._execute_initializer
    indexed_histories: list[tuple[int, ...]] = []
    build_history = flow._HistorySummary.build

    def record(
        analyzer: python_binding_flow._Analyzer,
        entry: int,
        continuation: python_binding_flow._InitializerContinuation | None = None,
    ) -> None:
        calls.append(analyzer.policy)
        original(analyzer, entry, continuation)

    def record_history(
        cls: type[python_binding_flow._HistorySummary],
        pool: python_binding_flow._StatePool,
        states: Sequence[int],
    ) -> python_binding_flow._HistorySummary:
        if isinstance(states, tuple):
            indexed_histories.append(states)
        return build_history(pool, states)

    monkeypatch.setattr(flow._Analyzer, "_execute_initializer", record)
    monkeypatch.setattr(flow._HistorySummary, "build", classmethod(record_history))
    with flow.python_binding_revision_scope():
        for policy, expected in zip(policies, fresh, strict=True):
            actual = analyze(policy)
            assert (
                replace(
                    actual,
                    state_count=expected.state_count,
                    telemetry=expected.telemetry,
                )
                == expected
            )
    assert calls == [policies[0], policies[3], policies[4]]
    assert len(indexed_histories) == 1
