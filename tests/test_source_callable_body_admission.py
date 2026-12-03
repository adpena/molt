"""Whole source-body publication at the ordinary Python declaration boundary."""

from __future__ import annotations

import ast
import copy

import msgspec
import pytest

from molt.compiler_analysis.native_support_slice import ModuleBodySelection
from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.compiler_analysis.python_source_keys import python_node_source_key
from molt.frontend import SimpleTIRGenerator
from molt.frontend._types import SourceCallableDecision
from molt.source_callable_bodies import SourceCallableBodies, SourceCallableBody
from molt.type_facts import TypeHintPolicy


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


def _echo_body(node: ast.FunctionDef | ast.Lambda, minor: int) -> SourceCallableBody:
    # Sparse Rust producer vector for returning one parameter. The lambda
    # has no statement line marker. A def's unwind inherits its active line.
    site = node.body if isinstance(node, ast.Lambda) else node.body[0]
    read = site.value if isinstance(site, ast.Return) else site
    assert isinstance(read, ast.Name)
    loc = dict(
        source_line=site.lineno,
        source_end_line=site.end_lineno,
        col_offset=site.col_offset,
        end_col_offset=site.end_col_offset,
    )
    tail = {} if isinstance(node, ast.Lambda) else {"source_line": site.lineno}
    ops: list[dict[str, object]] = [
        {"kind": "trace_enter_slot", "value": 1 | ((minor >= 14) << 32)},
        {"kind": "check_exception", "value": 2, "exception_edge": "origin"},
        {"kind": "frame_home_store", "args": ["x"], "value": 0, "out": "v0"},
    ]
    if tail:
        ops.append({"kind": "line", "value": site.lineno, **loc})
    ops.extend(
        [
            {"kind": "binding_alias", "args": ["v0"], "out": "v1", **loc},
            {"kind": "trace_exit", **loc},
            {"kind": "ret", "args": ["v1"], **loc},
            {"kind": "label", "value": 1, "exception_source": "unwind", **tail},
            {"kind": "trace_exit", **tail},
            {"kind": "ret_void", "unwind": True, **tail},
            {"kind": "label", "value": 2, "exception_source": "unwind", **tail},
            {"kind": "trace_exit", "exception_source": "unwind", **tail},
            {"kind": "ret_void", "exception_source": "unwind", "unwind": True, **tail},
        ]
    )
    return SourceCallableBody(
        ("x",),
        (python_node_source_key(read),),
        (),
        0,
        msgspec.Raw(msgspec.msgpack.encode(ops)),
    )


@pytest.mark.parametrize("minor", [12, 13, 14, 15])
def test_owned_def_method_and_lambda_skip_visit_and_publish_exact_locations(
    minor: int,
) -> None:
    tree = ast.parse(_ECHO)
    bodies = SourceCallableBodies(
        {
            python_node_source_key(node): _echo_body(node, minor)
            for node in ast.walk(tree)
            if isinstance(node, (ast.FunctionDef, ast.Lambda))
        }
    )
    baseline = SimpleTIRGenerator(target_python=(3, minor))
    baseline.visit(ast.parse(_ECHO))
    actual = _NoBodyVisit(target_python=(3, minor), source_callable_bodies=bodies)
    actual.visit(tree)
    assert actual.source_callable_decisions == {SourceCallableDecision.ACCEPTED: 3}
    assert (
        len(
            [
                entry
                for entry in actual.funcs_map.values()
                if entry.get("source_callable_body") and entry["ops"] == []
            ]
        )
        == 3
    )
    assert actual.to_json() == baseline.to_json()
    assert actual.to_json(scope="module") == baseline.to_json(scope="module")


@pytest.mark.parametrize(
    ("source", "writer", "policy", "receiver", "reason"),
    [
        (
            "def f(x): return x.f()",
            "writer",
            "ignore",
            (0,),
            SourceCallableDecision.CAPTURE,
        ),
        (
            "def f(x):\n if x: return None\n return x",
            "writer",
            "ignore",
            (0,),
            SourceCallableDecision.FRAME_WRITER,
        ),
        (
            "def f(x: str): return x.upper()",
            None,
            "trust",
            (0,),
            SourceCallableDecision.DISPATCH,
        ),
        (
            "def f(x): return x\nv0 = 0",
            None,
            "ignore",
            (),
            SourceCallableDecision.TEMPORARY_NAMES,
        ),
        (
            "def f(x): return x." + "method(" + ",".join(["1"] * 31) + ")",
            None,
            "ignore",
            (0,),
            SourceCallableDecision.CALL_FORM,
        ),
    ],
)
def test_incompatible_whole_body_is_never_materialized(
    source: str,
    writer: str | None,
    policy: TypeHintPolicy,
    receiver: tuple[int, ...],
    reason: SourceCallableDecision,
) -> None:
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
        receiver,
        31 if reason == SourceCallableDecision.CALL_FORM else 0,
        msgspec.Raw(b"\xc0"),
    )
    premise = PythonNamespacePremise(None, 0, 0, (), (), frame_locals_writer=writer)
    baseline = SimpleTIRGenerator(
        policy, target_python=(3, 15), namespace_premise=premise
    )
    actual = _NoBodyVisit(
        policy,
        target_python=(3, 15),
        namespace_premise=premise,
        source_callable_bodies=SourceCallableBodies(
            {python_node_source_key(node): receipt}
        ),
    )
    baseline.visit(ast.parse(source))
    actual.visit(tree)
    assert actual.source_callable_decisions == {reason: 1}
    assert actual.to_json() == baseline.to_json()


def test_selected_body_owns_only_its_source_declaration() -> None:
    tree = ast.parse(_ECHO)
    node = tree.body[0]
    assert isinstance(node, ast.FunctionDef)
    bodies = SourceCallableBodies({python_node_source_key(node): _echo_body(node, 15)})
    selection = ModuleBodySelection("native_support", roots=("echo",))
    baseline = SimpleTIRGenerator(
        target_python=(3, 15), module_body_selection=selection
    )
    baseline.visit(ast.parse(_ECHO))
    actual = _NoBodyVisit(
        target_python=(3, 15),
        module_body_selection=selection,
        source_callable_bodies=bodies,
    )
    actual.visit(tree)
    assert actual.source_callable_decisions == {SourceCallableDecision.ACCEPTED: 1}
    assert actual.to_json(scope="module") == baseline.to_json(scope="module")

    class Generated(_NoBodyVisit):
        def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
            return super().visit_FunctionDef(copy.copy(node))

    generated = Generated(
        target_python=(3, 15),
        module_body_selection=selection,
        source_callable_bodies=bodies,
    )
    generated.visit(ast.parse(_ECHO))
    assert generated.source_callable_decisions == {
        SourceCallableDecision.SOURCE_UNSUPPORTED: 1
    }
    assert generated.to_json(scope="module") == baseline.to_json(scope="module")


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
        (),
        0,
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
    original = [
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
    body = SourceCallableBody(
        (), (), (), 0, None, frame_without_optional_captures=frame
    )
    source = [
        {"name": "initializer", "ops": declarations},
        {"name": symbol, "ops": [{**original[0], "s_value": symbol}, *original[1:]]},
        {"name": "borrowed", "ops": borrowed},
    ]
    control, direct = copy.deepcopy(source), copy.deepcopy(source)
    direct[1]["ops"] = frame.bind(symbol)
    publish_frame_locations(control)
    publish_frame_locations(direct, source_frames={symbol: (body, frame)})
    assert direct == control
    assert [
        op["value"] for op in direct[1]["ops"] if op["kind"] == "frame_set_location"
    ] == [2]
    assert next(op for op in direct[0]["ops"] if op["kind"] == "const_bytes")["bytes"]
