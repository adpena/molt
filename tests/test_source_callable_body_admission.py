"""Whole source-body publication at the ordinary Python declaration boundary."""

from __future__ import annotations

import ast
import copy

import msgspec
import pytest

from molt.compat import CompatibilityError
from molt.compiler_analysis.native_support_slice import ModuleBodySelection
from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.compiler_analysis.python_source_keys import python_node_source_key
from molt.frontend import SimpleTIRGenerator
from molt.frontend._types import SimpleIROp, SourceCallableDecision
from molt.source_callable_bodies import SourceCallableBodies, SourceCallableBody


pytestmark = pytest.mark.usefixtures("host_syntax_facts")

_ECHO = """def echo(x):
    return x
class Box:
    def echo(x):
        return x
pick = lambda x: x
"""


class _NoBodyVisit(SimpleTIRGenerator):
    def visit(self, node: ast.AST) -> object:
        assert "source_callable_body" not in self.funcs_map[self.current_func_name]
        return super().visit(node)


@pytest.mark.parametrize("minor", [12, 13, 14, 15])
def test_owned_def_method_and_lambda_skip_visit_and_publish_exact_locations(
    minor: int,
) -> None:
    actual = _NoBodyVisit(target_python=(3, minor))
    tree = actual.prepare_source(_ECHO)
    actual.visit(tree)
    owners = sorted(
        python_node_source_key(node)
        for node in ast.walk(tree)
        if isinstance(node, (ast.FunctionDef, ast.Lambda))
    )
    assert actual.source_callable_decisions == {SourceCallableDecision.ACCEPTED: owners}
    returns = []
    for name, entry in actual.funcs_map.items():
        body = entry.get("source_callable_body")
        if body is not None:
            assert entry["ops"] == []
            returns.extend(
                (op["source_line"], op["col_offset"])
                for op in body.materialize_ops(name)
                if op["kind"] == "ret"
            )
    assert sorted(returns) == [(2, 4), (5, 8), (6, 17)]


def test_invalidated_frame_read_requires_a_live_home() -> None:
    source = "def f(x):\n if x: return None\n return x"
    tree = ast.parse(source)
    node = tree.body[0]
    assert isinstance(node, ast.FunctionDef)
    reads = tuple(
        python_node_source_key(n)
        for n in ast.walk(node)
        if isinstance(n, ast.Name) and n.id == "x"
    )
    receipt = SourceCallableBody(
        ("x",),
        reads,
        msgspec.Raw(b"\xc0"),
    )
    premise = PythonNamespacePremise(None, 0, 0, (), (), frame_locals_writer="writer")
    actual = _NoBodyVisit(
        "ignore",
        target_python=(3, 15),
        namespace_premise=premise,
        source_callable_bodies=SourceCallableBodies(
            {python_node_source_key(node): receipt}
        ),
    )
    with pytest.raises(CompatibilityError, match="requires stable frame locals"):
        actual.visit(tree)


def test_selected_body_owns_only_its_source_declaration() -> None:
    selection = ModuleBodySelection("native_support", roots=("echo",))
    actual = _NoBodyVisit(target_python=(3, 15), module_body_selection=selection)
    tree = actual.prepare_source(_ECHO)
    actual.visit(tree)
    assert actual.source_callable_decisions == {
        SourceCallableDecision.ACCEPTED: [python_node_source_key(tree.body[0])]
    }

    class Generated(_NoBodyVisit):
        def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
            return super().visit_FunctionDef(copy.copy(node))

    generated = Generated(
        target_python=(3, 15),
        module_body_selection=selection,
    )
    with pytest.raises(CompatibilityError, match="no compiler-issued source body"):
        generated.visit(generated.prepare_source(_ECHO))


def test_capture_relocations_bind_only_the_observable_lexical_reads() -> None:
    from molt.source_callable_bodies import SourceCapture

    ops = [
        {"kind": "trace_enter_slot", "value": 2},
        {"kind": "binding_alias", "args": ["left"], "out": "v2"},
        {"kind": "binding_alias", "args": ["right"], "out": "v3"},
        {"kind": "eq", "args": ["v2", "v3"], "out": "v4"},
    ]
    tree = ast.parse("left == right", mode="eval")
    left, right = (
        python_node_source_key(node)
        for node in ast.walk(tree)
        if isinstance(node, ast.Name)
    )
    body = SourceCallableBody(
        ("left", "right"),
        (left, right),
        msgspec.Raw(msgspec.msgpack.encode(ops)),
        captures=(
            SourceCapture(left, 1, ((3, 0),)),
            SourceCapture(right, 2, ((3, 1),)),
        ),
    )
    both = body.bind_captures({left, right}).materialize_ops("f")
    assert both[1:] == ops[1:]
    left_only = body.bind_captures({left}).materialize_ops("g")
    assert left_only[1:-1] == ops[1:2]
    assert left_only[-1]["args"] == ["v2", "right"]
    neither = body.bind_captures(set()).materialize_ops("f")
    assert len(neither) == 2
    assert neither[-1]["args"] == ["left", "right"]


def test_shared_code_owner_rebinds_rust_frame_indices_and_sibling_table() -> None:
    from molt.frontend.lowering.frame_locations import publish_frame_locations
    from molt.source_callable_bodies import SourceFrameTemplate

    symbol = "py.fixture.f"
    at_five = dict(source_line=5, source_end_line=5, col_offset=4, end_col_offset=8)
    original: list[SimpleIROp] = [
        {"kind": "trace_enter_slot", "value": 0},
        {"kind": "get_attr_generic_obj", "s_value": "attr", **at_five},
        {"kind": "trace_exit"},
        {"kind": "ret_void"},
    ]
    # A borrowed activation adds an earlier location to the same code object.
    declarations = [
        {"kind": "const", "value": 1, "out": "line"},
        {"kind": "code_new", "args": ["file", "name", "line", "none"], "out": "code"},
        {"kind": "code_slot_set", "s_value": symbol, "args": ["code"]},
    ]
    borrowed = [
        {"kind": "trace_enter_slot", "s_value": symbol, "value": 0},
        {
            "kind": "bool",
            "source_line": 3,
            "source_end_line": 3,
            "col_offset": 3,
            "end_col_offset": 5,
        },
    ]
    # This frame's own table would place its observation in slot one.
    tail = [
        {
            "kind": "frame_set_location",
            "value": 1,
            "source_line": 5,
            "col_offset": 4,
            "end_col_offset": 8,
        },
        {k: v for k, v in original[1].items() if k != "source_end_line"},
        *original[2:],
    ]
    empty = msgspec.Raw(msgspec.msgpack.encode([]))
    frame = SourceFrameTemplate(
        0,
        ((5, 5, 4, 8),),
        frozenset(op["kind"] for op in original),
        ((2, "get_attr_generic_obj", 5, "attr"),),
        len(tail),
        msgspec.Raw(msgspec.msgpack.encode(tail)),
        empty,
        (),
    )
    body = SourceCallableBody((), (), None, frame_without_optional_captures=frame)
    source: list[dict[str, object]] = [
        {"name": "initializer", "ops": declarations},
        {"name": symbol, "ops": [{**original[0], "s_value": symbol}, *original[1:]]},
        {"name": "borrowed", "ops": borrowed},
    ]
    control, direct = copy.deepcopy(source), copy.deepcopy(source)
    direct[1]["ops"] = frame.bind(symbol)
    publish_frame_locations(control)
    publish_frame_locations(direct, source_frames={symbol: (body, frame)})
    assert direct == control
    published = direct[1]["ops"]
    tables = direct[0]["ops"]
    assert isinstance(published, list) and isinstance(tables, list)
    assert [op["value"] for op in published if op["kind"] == "frame_set_location"] == [
        2
    ]
    assert next(op for op in tables if op["kind"] == "const_bytes")["bytes"]
