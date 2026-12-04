"""Unit tests for the frontend Bind/Sema phase (doc 44 §F2b).

These exercise the sema/ free functions in ISOLATION on bare ASTs — the
testability-in-isolation win doc 44 §5.5 names: no SimpleTIRGenerator (150
fields) need be constructed to test the static class graph, const environment,
or function metadata.

They also pin the F2b additive-shim contract: that _populate_sema_state fills
the existing god-object dicts from SemaResult so the walk stays byte-identical.
"""

from __future__ import annotations

from molt.compiler_analysis.python_function_kind import FunctionKind

import ast

from molt.frontend.sema.funcmeta import local_function_declarations
from tests.source_declaration_support import module_function
from molt.compiler_analysis.python_lexical_scope import function_contains_yield
import pytest

from molt.frontend import SimpleTIRGenerator
from molt.frontend.sema import (
    SemaResult,
    analyze_module,
    build_class_facts,
    c3_merge,
    class_body_needs_block_exec,
    collect_module_class_names,
)
from molt.frontend.sema.constenv import collect_module_const_dicts


# ---------------------------------------------------------------------------
# class graph
# ---------------------------------------------------------------------------


def test_class_body_needs_block_exec_tracks_non_straight_line_bodies() -> None:
    mod = ast.parse(
        "class Simple:\n"
        "    x = 1\n"
        "    def f(self): pass\n"
        "class Looped:\n"
        "    for i in range(2):\n"
        "        x = i\n"
        "class Destructured:\n"
        "    a, b = pair\n"
    )
    simple, looped, destructured = mod.body
    assert isinstance(simple, ast.ClassDef)
    assert isinstance(looped, ast.ClassDef)
    assert isinstance(destructured, ast.ClassDef)
    assert not class_body_needs_block_exec(simple.body)
    assert class_body_needs_block_exec(looped.body)
    assert class_body_needs_block_exec(destructured.body)
    facts = build_class_facts(mod)
    assert facts.block_exec_class_nodes == frozenset({id(looped), id(destructured)})


def test_c3_merge_computes_diamond_linearization_tail() -> None:
    assert c3_merge(
        [
            ["Left", "Base", "object"],
            ["Right", "Base", "object"],
            ["Left", "Right"],
        ]
    ) == ["Left", "Right", "Base", "object"]


def test_const_dicts_string_keyed_constant_values() -> None:
    src = 'SLOTS = {"slots": True, "frozen": False, "n": 3, "x": None}\n'
    assert collect_module_const_dicts(ast.parse(src)) == {
        "SLOTS": {"slots": True, "frozen": False, "n": 3, "x": None}
    }


def test_const_dicts_rejects_nonstring_key() -> None:
    assert collect_module_const_dicts(ast.parse("D = {1: 2}\n")) == {}


def test_const_dicts_rejects_nonconst_value() -> None:
    assert collect_module_const_dicts(ast.parse('D = {"k": f()}\n')) == {}


def test_const_dicts_scans_version_gated_if_blocks() -> None:
    src = (
        "import sys\n"
        "if sys.version_info >= (3, 10):\n"
        '    SLOTS = {"slots": True}\n'
        "else:\n"
        '    SLOTS = {"slots": False}\n'
    )
    # both branches are scanned; else overwrites then-branch (source order)
    assert collect_module_const_dicts(ast.parse(src)) == {"SLOTS": {"slots": False}}


def test_const_dicts_rejects_multi_target_assign() -> None:
    assert collect_module_const_dicts(ast.parse('A = B = {"k": 1}\n')) == {}


# ---------------------------------------------------------------------------
# function metadata
# ---------------------------------------------------------------------------


def test_func_kinds_sync_async_gen() -> None:
    src = (
        "def s(): return 1\n"
        "async def a(): pass\n"
        "async def ag():\n    yield 1\n"
        "def g():\n    yield 1\n"
        "def gf():\n    yield from range(3)\n"
    )
    declarations = local_function_declarations(ast.parse(src))
    assert {name: info.kind for name, info in declarations.items()} == {
        "s": "sync",
        "a": "async",
        "g": "gen",
        "gf": "gen",
        "ag": "asyncgen",
    }


def test_func_contains_yield_does_not_descend_into_nested_def() -> None:
    # a yield inside a NESTED function does not make the outer a generator
    src = "def outer():\n    def inner():\n        yield 1\n    return inner\n"
    fn = ast.parse(src).body[0]
    assert function_contains_yield(fn) is False


def test_func_contains_yield_ignores_lambda_body() -> None:
    src = "def outer():\n    f = lambda: (yield)\n    return 1\n"
    fn = ast.parse(src).body[0]
    # CPython parses (yield) in a lambda as the lambda's own generator; the
    # scanner skips Lambda bodies, so outer is NOT a generator.
    assert function_contains_yield(fn) is False


def test_class_names_top_level_only() -> None:
    src = "class A: pass\nclass B: pass\ndef f():\n    class Local: pass\n"
    assert collect_module_class_names(ast.parse(src)) == {"A", "B"}


def test_local_fallback_keeps_parameter_order_and_variadic_shape() -> None:
    tree = ast.parse(
        "def f(a, b=1, /, c=2, *, d=3): return a\ndef g(*args, **kwargs): pass\n"
    )
    declarations = local_function_declarations(tree)
    f = declarations["f"]
    assert (f.parameter_count, f.positional_only, f.keyword_only) == (4, 2, 1)
    assert not f.variadic and declarations["g"].variadic


def test_func_defaults_symbol_base_follows_definer_reservation() -> None:
    # A caller in another module links to the definer's symbol base. Compiled
    # symbols have their own namespace, so `main` needs no reserved spelling;
    # a redefined name publishes no base.
    src = "def main(): return 1\ndef g(): return 1\ndef g(): return 2\n"
    out = local_function_declarations(ast.parse(src))
    assert out["main"].unambiguous_symbol
    assert not out["g"].unambiguous_symbol


def test_func_declaration_does_not_capture_live_defaults() -> None:
    src = "def f(a=[]): return a\n"
    out = local_function_declarations(ast.parse(src))
    assert out["f"].parameter_count == 1
    assert not hasattr(out["f"], "defaults")


def test_func_defaults_carry_kind_and_decorator_shape() -> None:
    src = (
        "import contextlib\n"
        "@contextlib.contextmanager\n"
        "def cm(label, /, *, marker=True):\n"
        "    def inner():\n"
        "        return marker\n"
        "    yield label\n"
        "async def agen(value):\n"
        "    yield value\n"
    )
    out = local_function_declarations(ast.parse(src))
    assert out["cm"].kind == "gen"
    assert out["cm"].decorated is True
    assert out["cm"].parameter_count == 2
    assert out["cm"].positional_only == out["cm"].keyword_only == 1
    assert "inner" not in out
    assert out["agen"].kind == "asyncgen"
    assert out["agen"].decorated is False


# ---------------------------------------------------------------------------
# SemaResult aggregate + immutability
# ---------------------------------------------------------------------------


def test_analyze_module_aggregates_all_families() -> None:
    src = (
        'SLOTS = {"slots": True}\n'
        "def f(a, b=1): return a\n"
        "async def g(): pass\n"
        "class A(B):\n    def m(self): pass\n    k = 1\n"
    )
    r = analyze_module(ast.parse(src))
    assert isinstance(r, SemaResult)
    assert r.const_dicts == {"SLOTS": {"slots": True}}
    assert {name: row.kind for name, row in r.function_meta.functions.items()} == {
        "f": "sync",
        "g": "async",
    }
    assert r.function_meta.declared_classes == {"A"}
    assert r.class_facts.block_exec_class_nodes == frozenset()
    assert r.function_meta.functions["f"].parameter_count == 2


def test_sema_result_is_frozen() -> None:
    import dataclasses

    import pytest

    r = analyze_module(ast.parse("x = 1\n"))
    with pytest.raises(dataclasses.FrozenInstanceError):
        r.const_dicts = {}  # type: ignore[misc]
    with pytest.raises(dataclasses.FrozenInstanceError):
        r.class_facts.block_exec_class_nodes = frozenset()  # type: ignore[misc]
    with pytest.raises(dataclasses.FrozenInstanceError):
        r.function_meta.functions = {}  # type: ignore[misc]


# ---------------------------------------------------------------------------
# populate-shim contract (the F2b additive-shim invariant)
# ---------------------------------------------------------------------------


def test_populate_sema_state_fills_god_object_dicts_from_result() -> None:
    src = (
        'SLOTS = {"slots": True}\n'
        "def f(a, b=2): return a\n"
        "def g():\n    yield 1\n"
        "class A(B):\n    def m(self): pass\n"
    )
    mod = ast.parse(src)
    gen = SimpleTIRGenerator()
    sema = gen._populate_sema_state(mod)

    # the shim aliases remaining walk-time compatibility dicts into existing state
    assert gen.module_const_dicts == {"SLOTS": {"slots": True}}
    assert gen.module_const_dicts is sema.const_dicts
    assert {name: row.kind for name, row in gen.source_module_functions.items()} == {
        "f": "sync",
        "g": "gen",
    }
    assert gen.source_module_functions is sema.function_meta.functions
    assert gen.module_declared_classes == {"A"}
    assert gen.module_declared_classes is sema.function_meta.declared_classes
    assert not hasattr(sema, "class_graph")
    assert not hasattr(gen, "module_class_bases")
    assert not hasattr(gen, "module_subclassed_names")
    assert gen._block_exec_class_nodes is sema.class_facts.block_exec_class_nodes
    assert gen.source_module_functions["f"].parameter_count == 2
    assert gen._module_import_names is sema.import_names


def test_populate_sema_state_reads_the_issued_rows_without_an_ast_walk(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import molt.frontend.sema as sema

    def forbidden(_node: ast.Module) -> None:
        raise AssertionError("admitted declarations must bypass the local AST fallback")

    monkeypatch.setattr(sema, "local_function_declarations", forbidden)
    rows = {
        "f": module_function("f", parameter_count=2, positional_only=1),
        "stream": module_function(
            "stream", kind=FunctionKind.GENERATOR, decorated=True, keyword_only=1
        ),
    }
    gen = SimpleTIRGenerator(module_name="mymod", module_functions={"mymod": rows})
    gen._populate_sema_state(ast.parse("def f(a, /, b=1): return a\n"))
    assert gen.source_module_functions is rows
    assert gen._known_function_kind("mymod", "stream") == "gen"


def test_collect_assigned_names_includes_walrus_targets() -> None:
    # Regression: walrus (:=) targets bind in the ENCLOSING scope. The set-valued
    # _collect_assigned_names dropped them (unlike _collect_assigned_names_ordered),
    # so the local was mis-seen as global/free, corrupting unbound-checks,
    # closure-cell boxing, and free-var classification.
    gen = SimpleTIRGenerator()

    names = gen._collect_assigned_names(
        ast.parse("if (x := len([1, 2, 3])) > 2:\n    y = x\n").body
    )
    assert "x" in names and "y" in names

    # Walrus in an assignment's value expression is also a binding.
    names2 = gen._collect_assigned_names(ast.parse("y = (a := 5) + 1\n").body)
    assert "a" in names2

    # A walrus inside a NESTED function is that function's local, not the outer
    # scope's — it must NOT leak (the collector stops at FunctionDef/Lambda).
    names3 = gen._collect_assigned_names(
        ast.parse("def g():\n    if (z := 1):\n        pass\ny = 2\n").body
    )
    assert "z" not in names3
    assert {"g", "y"} <= names3


def test_free_var_analysis_memoizes_nested_subtrees() -> None:
    mod = ast.parse(
        """
module_value = 1
def outer():
    outer_value = 2
    def mid():
        def leaf():
            return module_value + outer_value
        helper = lambda: module_value + outer_value
        return leaf, helper
    def sibling():
        return mid
    return mid, sibling
"""
    )
    outer = mod.body[1]
    assert isinstance(outer, ast.FunctionDef)
    mid = outer.body[1]
    assert isinstance(mid, ast.FunctionDef)
    leaf = mid.body[0]
    assert isinstance(leaf, ast.FunctionDef)
    helper_assign = mid.body[1]
    assert isinstance(helper_assign, ast.Assign)
    helper = helper_assign.value
    assert isinstance(helper, ast.Lambda)
    sibling = outer.body[2]
    assert isinstance(sibling, ast.FunctionDef)

    gen = SimpleTIRGenerator()
    authority = gen._lexical_dependencies()
    assert gen._collect_free_vars_raw(outer) == {"module_value"}
    assert set(authority.summaries) == {outer, mid, leaf, helper, sibling}
    assert authority.declaration_scans == 5
    visits = authority.node_visits

    gen.locals = {"module_value": object(), "outer_value": object()}
    assert gen._collect_free_vars(mid) == ["module_value", "outer_value"]
    assert gen._collect_free_vars_expr(helper) == ["module_value", "outer_value"]
    assert gen._collect_free_vars_raw(leaf) == {"module_value", "outer_value"}

    assert authority.declaration_scans == 5
    assert authority.node_visits == visits


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        ("lambda: external", {"external"}),
        ("lambda arg=default: arg + external", {"default", "external"}),
        ("lambda shadow: (lambda: shadow + external)", {"external"}),
        (
            "[external for shadow in inputs if predicate(shadow)]",
            {"external", "inputs", "predicate"},
        ),
        ("[(lambda: shadow + external) for shadow in inputs]", {"external", "inputs"}),
    ],
)
def test_annotation_dependency_transport_is_transitive_and_scope_correct(
    source: str, expected: set[str]
) -> None:
    from molt.compiler_analysis.python_lexical_scope import PythonDependencyAuthority

    authority = PythonDependencyAuthority(
        eager_annotations=False, future_annotations=False
    )
    expression = ast.parse(source, mode="eval").body
    projection = authority.project((expression,), implicit_class_cell=True)
    assert set(projection.lexical) == expected


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize(
    "body",
    [
        "def inner(default=(lambda: value)):\n    pass",
        "class Inner:\n    value = 0\n    type Alias = lambda: value",
        "type Alias = lambda: value",
        "return [(lambda: value) for value in inputs], value",
    ],
)
def test_lexical_dependency_and_storage_planning_share_authority(
    target: tuple[int, int], body: str
) -> None:
    gen = SimpleTIRGenerator(target_python=target)
    nested = ast.parse(
        "def middle():\n" + "\n".join("    " + line for line in body.splitlines())
    )
    middle = nested.body[0]
    assert isinstance(middle, ast.FunctionDef)
    # A comprehension target must not suppress the independent outer value.
    assert "value" in gen._collect_free_vars_raw(middle)
    if not body.startswith("return"):
        assert "value" in gen._collect_scope_cell_vars(middle.body, {"value"}).enclosing


@pytest.mark.parametrize(
    "body",
    [
        "try:\n    pass\nexcept Error as bound:\n    return lambda: bound",
        "match subject:\n    case {'key': bound}:\n        return lambda: bound",
        "match subject:\n    case [*bound]:\n        return lambda: bound",
        "match subject:\n    case {**bound}:\n        return lambda: bound",
        "match subject:\n    case _ as bound:\n        return lambda: bound",
    ],
)
def test_string_field_declarations_are_not_outer_closure_dependencies(
    body: str,
) -> None:
    node = ast.parse(
        "def function():\n" + "\n".join("    " + line for line in body.splitlines())
    ).body[0]
    assert isinstance(node, ast.FunctionDef)
    gen = SimpleTIRGenerator()
    authority = gen._lexical_dependencies()
    assert "bound" in authority.declarations(node).bound
    assert "bound" not in gen._collect_free_vars_raw(node)
    captures = gen._collect_scope_cell_vars(node.body, {"bound"})
    assert captures.enclosing == {"bound"}
    assert captures.inlined == frozenset()


def test_free_var_cache_keeps_nested_super_classcell_projection() -> None:
    mod = ast.parse(
        """
class Child:
    def method(self):
        def inner():
            return super().label()
        return inner
"""
    )
    cls = mod.body[0]
    assert isinstance(cls, ast.ClassDef)
    method = cls.body[0]
    assert isinstance(method, ast.FunctionDef)

    gen = SimpleTIRGenerator()
    gen.locals = {"__class__": object()}
    gen.boxed_locals = {"__class__": object()}

    assert gen._collect_free_vars_raw(method) == {"__class__", "super"}
    assert gen._collect_free_vars(method) == ["__class__"]
