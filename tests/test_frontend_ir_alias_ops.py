from __future__ import annotations

import ast
from dataclasses import replace
from typing import Any
import sys

import pytest

from tests.namespace_summary_test_support import rust_own_namespace_writes

from molt.compiler_analysis.python_imports import ModuleSourceRole
from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.frontend import MoltOp, MoltValue, SimpleTIRGenerator, compile_to_tir
from molt.frontend.class_model import GuardedInitializerCandidate


# The module is the whole closed program, so no code holds a PEP 667
# frame-locals writer (HF-901) and callbacks leave its locals in SSA.
WHOLE_PROGRAM = PythonNamespacePremise((), 0, 0, ())


def _compile_whole_program(source: str) -> dict[str, Any]:
    """Lower ``source`` as the whole closed program (``compile_to_tir``'s
    defaults with the ``WHOLE_PROGRAM`` premise)."""
    generator = SimpleTIRGenerator(
        type_hint_policy="ignore",
        namespace_premise=WHOLE_PROGRAM,
    )
    generator.namespace_own_writes = rust_own_namespace_writes(source)
    generator.visit(ast.parse(source))
    return generator.to_json()


def _map_single(op: MoltOp) -> dict:
    gen = SimpleTIRGenerator()
    return gen.map_ops_to_json([op])[0]


def test_call_indirect_lowers_to_call_indirect_lane() -> None:
    op = MoltOp(
        kind="CALL_INDIRECT",
        args=[MoltValue("callee"), MoltValue("callargs")],
        result=MoltValue("out"),
    )
    lowered = _map_single(op)
    assert lowered == {
        "kind": "call_indirect",
        "args": ["callee", "callargs"],
        "out": "out",
    }


def test_call_bind_lowers_finalizer_fact() -> None:
    op = MoltOp(
        kind="CALL_BIND",
        args=[MoltValue("callee"), MoltValue("callargs")],
        result=MoltValue("out", type_hint="FinalizerClass"),
        metadata={"defines_del": True},
    )
    lowered = _map_single(op)
    assert lowered == {
        "kind": "call_bind",
        "args": ["callee", "callargs"],
        "out": "out",
        "type_hint": "FinalizerClass",
        "defines_del": True,
    }


def test_guarded_class_call_lowers_finalizer_fact() -> None:
    op = MoltOp(
        kind="CALL_FUNC",
        args=[MoltValue("callee"), MoltValue("arg")],
        result=MoltValue("out"),
        metadata={
            "argument_custody": ["transferred", "transferred"],
            "defines_del": True,
            "initializer_candidate": GuardedInitializerCandidate("class_def", "init"),
        },
    )
    assert _map_single(op) == {
        "kind": "call_class_candidate",
        "args": ["callee", "arg"],
        "out": "out",
        "argument_custody": ["transferred", "transferred"],
        "defines_del": True,
        "s_value": "init",
        "class_definition": "class_def",
    }


def test_binding_alias_lowers_to_owned_alias_lane() -> None:
    op = MoltOp(
        kind="BINDING_ALIAS", args=[MoltValue("value")], result=MoltValue("owned")
    )
    lowered = _map_single(op)
    assert lowered == {"kind": "binding_alias", "args": ["value"], "out": "owned"}


def test_plain_local_alias_assignment_emits_owned_binding_alias() -> None:
    raw_ops = _raw_ops("def f(x):\n    y = x\n    return y\n")
    assert any(op.kind == "BINDING_ALIAS" for op in raw_ops)

    lowered_ops = _lowered_ops("def f(x):\n    y = x\n    return y\n")
    assert any(op["kind"] == "binding_alias" for op in lowered_ops)


def _rebinding_store(ops: list[MoltOp], slot: int) -> int:
    """The first store to `slot`'s home after the prologue's parameter store:
    the write that releases the binding it displaces."""
    stores = [
        i
        for i, op in enumerate(ops)
        if op.kind == "FRAME_HOME_STORE" and op.metadata["slot"] == slot
    ]
    return stores[1]


@pytest.mark.parametrize(
    "expression",
    [
        "(value, (value := replacement))",
        "consume(value, (value := replacement))",
        "value + (value := replacement)",
    ],
)
def test_expression_capture_precedes_binding_release(expression: str) -> None:
    ops = _raw_ops(f"def f(value, replacement, consume):\n    return {expression}\n")
    capture = next(i for i, op in enumerate(ops) if op.kind == "BINDING_ALIAS")
    # `value` is the first code slot; its home releases the displaced binding.
    release = _rebinding_store(ops, 0)
    assert capture < release
    assert any(
        op.kind not in {"FRAME_HOME_STORE", "STORE_VAR"}
        and any(
            isinstance(arg, MoltValue) and arg.name == ops[capture].result.name
            for arg in op.args
        )
        for op in ops[release + 1 :]
    ), "the consumer must use the independently captured value"


@pytest.mark.parametrize(
    "expression",
    ["value", "value if condition else replacement", "value or replacement"],
)
def test_return_capture_precedes_finally_rebind(expression: str) -> None:
    ops = _raw_ops(
        "def f(value, replacement, condition):\n"
        "    try:\n"
        f"        return {expression}\n"
        "    finally:\n"
        "        value = replacement\n"
    )
    returned = next(op for op in ops if op.kind == "ret" and op.args)
    result = returned.args[0]
    capture = next(
        i
        for i, op in enumerate(ops)
        if op.kind == "BINDING_ALIAS" and op.result.name == result.name
    )
    assert capture < _rebinding_store(ops, 0)


def test_ordinary_expression_reads_do_not_acquire_blanket_owners() -> None:
    ops = _raw_ops("def f(value, other):\n    return (value, other)\n")
    assert not any(op.kind == "BINDING_ALIAS" for op in ops)


def test_assignment_expression_result_has_an_independent_owner() -> None:
    ops = _raw_function_ops(
        "def f(make):\n    return ((value := make()), (value := make()))\n",
        namespace_premise=WHOLE_PROGRAM,
    )
    captures = [op for op in ops if op.kind == "BINDING_ALIAS"]
    assert len(captures) == 2
    returned = next(op for op in ops if op.kind == "ret" and op.args)
    aggregate = next(op for op in ops if op.result.name == returned.args[0].name)
    assert aggregate.kind == "TUPLE_NEW"
    assert [arg.name for arg in aggregate.args] == [op.result.name for op in captures]
    stores = []
    for capture in captures:
        publications = [
            op
            for op in ops
            if op.kind == "FRAME_HOME_STORE" and op.args[0].name == capture.args[0].name
        ]
        assert len(publications) == 1
        store = publications[0]
        assert ops.index(capture) < ops.index(store) < ops.index(aggregate)
        assert store.result.borrows_binding
        assert store.result.name not in {arg.name for arg in aggregate.args}
        stores.append(store)
    assert stores[0].metadata["slot"] == stores[1].metadata["slot"]
    assert ops.index(stores[0]) < ops.index(captures[1])


def test_lambda_return_captures_a_borrowed_parameter() -> None:
    ops = _raw_ops("f = lambda value: value\n")
    returned = next(op for op in ops if op.kind == "ret" and op.args)
    assert any(
        op.kind == "BINDING_ALIAS" and op.result.name == returned.args[0].name
        for op in ops
    )


def test_class_control_flow_type_alias_publishes_through_class_namespace() -> None:
    ops = _raw_ops(
        "class AliasOwner:\n"
        "    ClassValue = int\n"
        "    if True:\n"
        "        type Member[T] = tuple[ClassValue, T]\n",
        module_name="type_alias_class_scope",
    )
    member_keys = {
        op.result.name
        for op in ops
        if op.kind == "CONST_STR" and op.args == ["Member"] and op.result is not None
    }

    assert member_keys
    assert any(
        op.kind == "STORE_INDEX"
        and len(op.args) >= 2
        and isinstance(op.args[1], MoltValue)
        and op.args[1].name in member_keys
        for op in ops
    )


def test_dec_ref_lowers_to_explicit_ownership_lane() -> None:
    dec = _map_single(
        MoltOp(kind="DEC_REF", args=[MoltValue("value")], result=MoltValue("released"))
    )
    assert dec == {"kind": "dec_ref", "args": ["value"], "out": "released"}


@pytest.mark.parametrize(
    "kind", ["INC_REF", "BORROW", "RELEASE", "BOX", "UNBOX", "CAST", "WIDEN"]
)
def test_retired_frontend_kinds_are_refused(kind: str) -> None:
    # No frontend code produces these: drop insertion owns reference counts,
    # and representation conversions are TIR facts. A retired kind is refused
    # at validation, not half-registered without a producer or serializer.
    with pytest.raises(ValueError):
        _map_single(MoltOp(kind=kind, args=[MoltValue("value")], result=MoltValue("x")))


def _raw_kinds(source: str, **kwargs: object) -> set[str]:
    gen = SimpleTIRGenerator(**kwargs)
    gen.namespace_own_writes = rust_own_namespace_writes(source)
    gen.visit(ast.parse(source))
    return {op.kind for data in gen.funcs_map.values() for op in data["ops"]}


def _raw_ops(source: str, **kwargs: object) -> list[MoltOp]:
    gen = SimpleTIRGenerator(**kwargs)
    gen.namespace_own_writes = rust_own_namespace_writes(source)
    gen.visit(ast.parse(source))
    return [op for data in gen.funcs_map.values() for op in data["ops"]]


def _raw_function_ops(source: str, **kwargs: object) -> list[MoltOp]:
    gen = SimpleTIRGenerator(module_name="__main__", **kwargs)
    gen.namespace_own_writes = rust_own_namespace_writes(source)
    gen.visit(ast.parse(source))
    return gen.funcs_map["py.__main__.f"]["ops"]


def _raw_attribute_loads(ops: list[MoltOp], name: str) -> list[MoltOp]:
    """Attribute loads of ``name``, the method form before a call included."""
    constants = {op.result.name: op.args[0] for op in ops if op.kind == "CONST_STR"}
    return [
        op
        for op in ops
        if (op.kind in {"GETATTR_GENERIC_OBJ", "LOAD_METHOD"} and op.args[1] == name)
        or (op.kind == "MODULE_GET_ATTR" and constants.get(op.args[1].name) == name)
    ]


def _lowered_kinds(source: str, **kwargs: object) -> set[str]:
    ir = compile_to_tir(source, **kwargs)
    return {op["kind"] for fn in ir["functions"] for op in fn["ops"]}


def _lowered_ops(source: str, **kwargs: object) -> list[dict]:
    gen = SimpleTIRGenerator(**kwargs)
    gen.namespace_own_writes = rust_own_namespace_writes(source)
    gen.visit(ast.parse(source))
    ir = gen.to_json()
    return [op for fn in ir["functions"] for op in fn["ops"]]


def _assert_loaded_method_call(
    ops: list[dict], name: str, *, positional_count: int
) -> tuple[dict, dict]:
    """The call adopts the exact loaded pair, with no second receiver lookup."""
    (load,) = [
        op for op in ops if op["kind"] == "load_method" and op.get("s_value") == name
    ]
    (call,) = [
        op
        for op in ops
        if op["kind"] == "call_loaded_method"
        and op["args"][:2] == [load["var"], load["out"]]
    ]
    assert call["args"][:2] == [load["var"], load["out"]]
    assert len(call["args"]) == positional_count + 2
    assert call["argument_custody"] == ["transferred"] * (positional_count + 2)
    assert [op for op in ops if load["out"] in op.get("args", ())] == [call]
    assert ops.index(load) < ops.index(call)
    return load, call


def _assert_dotted_native_method_dispatch(ir: dict, imported_name: str) -> None:
    """Export metadata neither replaces live attributes nor imports a child."""
    from tests.test_frontend_builtin_call_lowering import (
        _binding_reads,
        _import_transaction_details,
        _local_reads,
    )

    (function,) = [fn for fn in ir["functions"] if fn["name"] == "py.__main__.f"]
    ops = function["ops"]
    load, call = _assert_loaded_method_call(
        ops, "distance_transform_edt", positional_count=1
    )
    (name,) = [
        op for op in ops if op["kind"] == "const_str" and op.get("s_value") == "ndimage"
    ]
    (child,) = [
        op
        for op in ops
        if op["kind"] == "module_get_attr" and op["args"][1] == name["out"]
    ]
    assert load["args"] == [child["out"]]
    assert ops.index(child) < ops.index(load) < ops.index(call)
    assert call["args"][2] in _local_reads(ops[: ops.index(call)], "data")
    assert set(call["args"]) <= (
        _defined_before(ops, ops.index(call)) | set(function["params"])
    )
    (imported,) = [
        op
        for op in ops
        if op["kind"] == "import_name" and op.get("import_form") == "dunder"
    ]
    assert _import_transaction_details(ops) == [(imported_name, (), 0)]
    assert child["args"][0] in _binding_reads(
        ops[: ops.index(child)], {imported["out"]}
    )
    assert ops.index(imported) < ops.index(child)
    assert not any(
        op["kind"] == "invoke_ffi" for fn in ir["functions"] for op in fn["ops"]
    )


def test_dead_static_module_branch_preserves_names_without_executing_import() -> None:
    source = (
        "from __future__ import annotations\n"
        "if False:\n"
        "    from typing import Callable\n"
        "    molt_msgpack_parse_scalar_obj: Callable[[object], object]\n"
        "print('live')\n"
    )
    ops = _raw_ops(
        source,
        module_name="dead_module_metadata_probe",
        target_python=sys.version_info[:2],
    )
    constants = {op.result.name: op.args[0] for op in ops if op.kind == "CONST_STR"}
    producers = {op.result.name: op for op in ops}
    code = next(
        op
        for op in ops
        if op.kind == "CODE_NEW" and constants.get(op.args[1].name) == "<module>"
    )
    names_tuple = producers[code.args[5].name]
    assert names_tuple.kind == "TUPLE_NEW"
    names = tuple(constants[arg.name] for arg in names_tuple.args)
    # co_names follows compiler visitation, before dead-code removal. Use an
    # independent CPython oracle rather than the frontend's own collector.
    reference = compile(source, "<dead-module-metadata>", "exec", dont_inherit=True)
    assert names == reference.co_names
    assert "Callable" in names
    assert "molt_msgpack_parse_scalar_obj" not in constants.values()
    assert "live" in constants.values()
    for dead_name in ("typing", "Callable"):
        values = {value for value, name in constants.items() if name == dead_name}
        assert values
        consumers = [
            op
            for op in ops
            if any(isinstance(arg, MoltValue) and arg.name in values for arg in op.args)
        ]
        assert consumers == [names_tuple], (
            "dead imports may occur only in code metadata"
        )


def test_raw_dict_increment_uses_runtime_admission_for_bound_operands() -> None:
    ops = _raw_function_ops(
        "def f(d, key, step):\n    d[key] = d.get(key, 0) + step\n",
    )
    increments = [op for op in ops if op.kind == "DICT_STR_INT_INC"]
    assert len(increments) == 1
    increment = increments[0]
    assert len(increment.args) == 3
    assert all(isinstance(arg, MoltValue) for arg in increment.args)
    assert increment.result.type_hint == "bool"


def test_raw_dict_increment_decline_runs_the_original_statement() -> None:
    ops = _raw_function_ops(
        "def f(d, key, step):\n    d[key] = d.get(key, 0) + step\n",
    )
    increment = next(op for op in ops if op.kind == "DICT_STR_INT_INC")
    declined = next(
        op for op in ops if op.kind == "NOT" and op.args == [increment.result]
    )
    branch = next(op for op in ops if op.kind == "IF" and op.args == [declined.result])
    start = ops.index(branch)
    depth = 1
    for end in range(start + 1, len(ops)):
        depth += (ops[end].kind == "IF") - (ops[end].kind == "END_IF")
        if depth == 0:
            break
    assert depth == 0
    fallback = ops[start + 1 : end]
    gets = _raw_attribute_loads(fallback, "get")
    assert len(gets) == 1
    call = next(
        op
        for op in fallback
        if op.kind in {"CALL_FUNC", "CALL_LOADED_METHOD"}
        and op.args[0].name == gets[0].result.name
    )
    addition = next(
        op
        for op in fallback
        if op.kind == "ADD" and op.args[0].name == call.result.name
    )
    store = next(
        op
        for op in fallback
        if op.kind == "STORE_INDEX" and op.args[2].name == addition.result.name
    )
    assert ops.index(increment) < ops.index(declined) < start
    assert (
        fallback.index(gets[0])
        < fallback.index(call)
        < fallback.index(addition)
        < fallback.index(store)
    )
    assert not any(op.kind == "DICT_STR_INT_INC" for op in fallback)


@pytest.mark.parametrize(
    "arguments,expected",
    [
        ("1", "CALL_LOADED_METHOD"),
        ("value=1", "CALL_LOADED_METHOD"),
        ('*(1,), **{"value": 2}', "CALL_INDIRECT"),
    ],
)
def test_raw_generic_attr_call_uses_matching_argument_protocol(
    arguments, expected
) -> None:
    ops = _raw_ops(
        f"import discovered_mod\ndiscovered_mod.foo({arguments})\n",
        known_modules={"discovered_mod"},
    )
    assert expected in {op.kind for op in ops}
    if expected == "CALL_LOADED_METHOD":
        (load,) = [op for op in ops if op.kind == "LOAD_METHOD" and op.args[1] == "foo"]
        (call,) = [op for op in ops if op.kind == "CALL_LOADED_METHOD"]
        assert call.args[0] == load.result
        assert len(call.args) == 2
        assert call.metadata["self_or_null"] == load.metadata["self_or_null"]
        assert call.metadata["argument_custody"] == ["transferred"] * 3
        (argument,) = [op for op in ops if op.result.name == call.args[1].name]
        assert argument.kind == "CONST" and argument.args == [1]
        assert ops.index(load) < ops.index(argument) < ops.index(call)


@pytest.mark.parametrize(
    "arguments,expected",
    [
        ("1", "call_loaded_method"),
        ("value=1", "call_loaded_method"),
        ('*(1,), **{"value": 2}', "call_indirect"),
    ],
)
def test_lowered_generic_attr_call_uses_matching_argument_protocol(
    arguments, expected
) -> None:
    ops = _lowered_ops(
        f"import discovered_mod\ndiscovered_mod.foo({arguments})\n",
        known_modules={"discovered_mod"},
    )
    assert expected in {op["kind"] for op in ops}
    if expected == "call_loaded_method":
        load, call = _assert_loaded_method_call(ops, "foo", positional_count=1)
        (argument,) = [op for op in ops if op.get("out") == call["args"][2]]
        assert argument["kind"] == "const" and argument["value"] == 1
        # Lowering may hoist this pure literal; both operands must precede use.
        assert ops.index(argument) < ops.index(call)


def test_lowered_dynamic_noncallable_attr_uses_runtime_callable_check() -> None:
    ops = _lowered_ops(
        "import types\nns = types.SimpleNamespace()\nns.fn = 7\nns.fn()\n"
    )
    # A method-form lookup does not establish callability: the nullable pair
    # retains the dynamic value for the runtime's ordinary binder to reject.
    # call_indirect_noncallable_deopt.py independently checks the TypeError.
    load, call = _assert_loaded_method_call(ops, "fn", positional_count=0)
    assert len(load["args"]) == 1
    (store,) = [
        op
        for op in ops
        if op["kind"] == "set_attr_generic_obj" and op.get("s_value") == "fn"
    ]
    (value,) = [op for op in ops if op.get("out") == store["args"][1]]
    assert value["kind"] == "const" and value["value"] == 7
    assert ops.index(value) < ops.index(store) < ops.index(load)
    assert not any(op["kind"] == "invoke_ffi" for op in ops)
    assert ops.index(load) < ops.index(call)


def test_annotation_hints_leave_the_function_body_unchecked() -> None:
    annotated = _raw_function_ops(
        "def f(x: int):\n    return x\n", type_hint_policy="check"
    )
    plain = _raw_function_ops("def f(x):\n    return x\n", type_hint_policy="check")
    assert [op.kind for op in annotated] == [op.kind for op in plain]


def test_raw_module_call_uses_the_captured_callable_object() -> None:
    ops = _raw_function_ops(
        "def f():\n    import os\n    return os.getcwd()\n",
        namespace_premise=WHOLE_PROGRAM,
    )
    loads = _raw_attribute_loads(ops, "getcwd")
    assert len(loads) == 1
    calls = [
        op
        for op in ops
        if op.kind == "CALL_FUNC" and op.args[0].name == loads[0].result.name
    ]
    assert len(calls) == 1
    assert calls[0].args == [loads[0].result]
    assert ops.index(loads[0]) < ops.index(calls[0])


def test_lowered_module_call_preserves_the_captured_callable_operand() -> None:
    ir = _compile_whole_program("def f():\n    import os\n    return os.getcwd()\n")
    ops = [op for fn in ir["functions"] for op in fn["ops"]]
    constants = _const_str_map(ops)
    loads = [
        op
        for op in ops
        if (op["kind"] == "get_attr_generic_obj" and op.get("s_value") == "getcwd")
        or (
            op["kind"] == "module_get_attr" and constants.get(op["args"][1]) == "getcwd"
        )
    ]
    assert len(loads) == 1
    calls = [
        op
        for op in ops
        if op["kind"] == "call_func" and op["args"] == [loads[0]["out"]]
    ]
    assert len(calls) == 1
    assert ops.index(loads[0]) < ops.index(calls[0])
    assert not any(op["kind"] == "invoke_ffi" for op in ops)


@pytest.mark.parametrize("keyword", [False, True])
def test_module_call_captures_before_argument_effects_and_preserves_binding(
    keyword: bool,
) -> None:
    arguments = "path=effect()" if keyword else "effect()"
    ops = _raw_function_ops(
        f"def f(effect):\n    import os\n    return os.getcwd({arguments})\n",
        namespace_premise=WHOLE_PROGRAM,
    )
    loads = _raw_attribute_loads(ops, "getcwd")
    assert len(loads) == 1
    # A keyword stack call is one call_keywords whose keyword value follows
    # the positional values (HF-670); either form captures the callee first.
    expected = "CALL_KEYWORDS" if keyword else "CALL_FUNC"
    calls = [
        op
        for op in ops
        if op.kind == expected and op.args[0].name == loads[0].result.name
    ]
    assert len(calls) == 1
    call = calls[0]
    effects = [
        op
        for op in ops[ops.index(loads[0]) + 1 : ops.index(call)]
        if op.kind == "CALL_FUNC" and len(op.args) == 1
    ]
    assert len(effects) == 1
    assert call.args[1].name == effects[0].result.name
    if keyword:
        assert (call.metadata or {})["keyword_names"] == ["path"]


def test_native_callable_export_calls_the_live_callable_object() -> None:
    sources = (
        "def f(data):\n    import nativepkg.ndimage as ndi\n"
        "    return ndi.distance_transform_edt(data)\n",
        "def f(data):\n    from nativepkg.ndimage import distance_transform_edt\n"
        "    return distance_transform_edt(data)\n",
    )
    exports = {
        "nativepkg.ndimage.distance_transform_edt": {
            "module": "nativepkg.ndimage",
            "name": "distance_transform_edt",
            "binding": "direct_symbol",
            "abi": "molt.forward_f32_v1",
            "symbol": "molt_nativepkg_ndimage_distance_transform_edt",
        }
    }
    for source in sources:
        gen = SimpleTIRGenerator(
            known_modules={"nativepkg", "nativepkg.ndimage"},
            direct_call_modules={"__main__"},
            native_callable_exports=exports,
            namespace_premise=WHOLE_PROGRAM,
        )
        gen.namespace_own_writes = rust_own_namespace_writes(source)
        gen.visit(ast.parse(source))
        ir = gen.to_json()
        ops = [op for fn in ir["functions"] for op in fn["ops"]]
        assert not any(op["kind"] == "invoke_ffi" for op in ops)
        assert any(
            op["kind"]
            in {
                "call_bind",
                "call_func",
                "call_indirect",
                "call_keywords",
                "call_guarded",
            }
            for op in ops
        )


@pytest.mark.parametrize("condition", ["flag is not None", "flag"])
def test_conditional_native_callable_import_calls_live_global(
    condition: str,
) -> None:
    gen = SimpleTIRGenerator(
        known_modules={"nativepkg", "nativepkg.ndimage"},
        direct_call_modules={"__main__"},
        native_callable_exports={
            "nativepkg.ndimage.distance_transform_edt": {
                "module": "nativepkg.ndimage",
                "name": "distance_transform_edt",
                "binding": "direct_symbol",
                "abi": "molt.forward_f32_v1",
                "symbol": "molt_nativepkg_ndimage_distance_transform_edt",
            }
        },
    )
    gen.visit(
        ast.parse(
            f"if {condition}:\n"
            "    from nativepkg.ndimage import distance_transform_edt\n"
            "value = distance_transform_edt(data)\n"
        )
    )
    ops = next(
        fn["ops"] for fn in gen.to_json()["functions"] if fn["name"] == "molt_main"
    )

    # __bool__ can replace the name on the bypass path; even the identity-test
    # condition cannot prevent import STORE release callbacks on the taken path.
    assert not any(op["kind"] == "invoke_ffi" for op in ops)
    _assert_live_global_call(ops, "distance_transform_edt", argument="data")


def test_rebound_native_callable_import_still_uses_module_global_call() -> None:
    gen = SimpleTIRGenerator(
        known_modules={"nativepkg", "nativepkg.ndimage"},
        direct_call_modules={"__main__"},
        native_callable_exports={
            "nativepkg.ndimage.distance_transform_edt": {
                "module": "nativepkg.ndimage",
                "name": "distance_transform_edt",
                "binding": "direct_symbol",
                "abi": "molt.forward_f32_v1",
                "symbol": "molt_nativepkg_ndimage_distance_transform_edt",
            }
        },
    )
    gen.visit(
        ast.parse(
            "from nativepkg.ndimage import distance_transform_edt\n"
            "distance_transform_edt = other\n"
            "value = distance_transform_edt(data)\n"
        )
    )
    ops = next(
        fn["ops"] for fn in gen.to_json()["functions"] if fn["name"] == "molt_main"
    )

    assert [op for op in ops if op["kind"] == "invoke_ffi"] == []
    _assert_live_global_call(ops, "distance_transform_edt", argument="data")


def test_native_callable_export_rejects_unknown_abi_before_invoke_ffi() -> None:
    with pytest.raises(ValueError, match="abi must be one of"):
        SimpleTIRGenerator(
            known_modules={"nativepkg", "nativepkg.ndimage"},
            direct_call_modules={"__main__"},
            native_callable_exports={
                "nativepkg.ndimage.distance_transform_edt": {
                    "module": "nativepkg.ndimage",
                    "name": "distance_transform_edt",
                    "binding": "direct_symbol",
                    "abi": "molt.forward_f33_v1",
                    "symbol": "molt_nativepkg_ndimage_distance_transform_edt",
                }
            },
        )


def test_native_callable_fixed_arity_is_enforced_by_the_published_wrapper() -> None:
    gen = SimpleTIRGenerator(
        known_modules={"nativepkg", "nativepkg.ndimage"},
        direct_call_modules={"__main__"},
        native_callable_exports={
            "nativepkg.ndimage.distance_transform_edt": {
                "module": "nativepkg.ndimage",
                "name": "distance_transform_edt",
                "binding": "direct_symbol",
                "abi": "molt.forward_f32_v1",
                "symbol": "molt_nativepkg_ndimage_distance_transform_edt",
            }
        },
        namespace_premise=WHOLE_PROGRAM,
    )

    gen.namespace_own_writes = rust_own_namespace_writes(
        (
            "def f(data, sampling):\n    import nativepkg.ndimage as ndi\n"
            "    return ndi.distance_transform_edt(data, sampling)\n"
        )
    )
    gen.visit(
        ast.parse(
            "def f(data, sampling):\n    import nativepkg.ndimage as ndi\n"
            "    return ndi.distance_transform_edt(data, sampling)\n"
        )
    )
    ops = [op for fn in gen.to_json()["functions"] for op in fn["ops"]]
    assert not any(op["kind"] == "invoke_ffi" for op in ops)
    assert any(
        op["kind"]
        in {"call_bind", "call_func", "call_indirect", "call_keywords", "call_guarded"}
        for op in ops
    )


def test_native_callable_module_attr_export_uses_normal_dispatch() -> None:
    gen = SimpleTIRGenerator(
        known_modules={"nativepkg", "nativepkg.ndimage"},
        direct_call_modules={"__main__"},
        native_callable_exports={
            "nativepkg.ndimage.distance_transform_edt": {
                "module": "nativepkg.ndimage",
                "name": "distance_transform_edt",
                "binding": "module_attr",
                "abi": "molt.object_call_v1",
            }
        },
        namespace_premise=WHOLE_PROGRAM,
    )

    gen.namespace_own_writes = rust_own_namespace_writes(
        (
            "def f(data):\n    import nativepkg.ndimage as ndi\n"
            "    return ndi.distance_transform_edt(data)\n"
        )
    )
    gen.visit(
        ast.parse(
            "def f(data):\n    import nativepkg.ndimage as ndi\n"
            "    return ndi.distance_transform_edt(data)\n"
        )
    )
    ir = gen.to_json()
    ops = [op for fn in ir["functions"] for op in fn["ops"]]
    assert not any(op["kind"] == "invoke_ffi" for op in ops)
    assert any(
        op["kind"]
        in {"call_bind", "call_func", "call_indirect", "call_keywords", "call_guarded"}
        for op in ops
    )


def test_native_callable_dotted_import_export_uses_normal_dispatch() -> None:
    gen = SimpleTIRGenerator(
        known_modules={"nativepkg", "nativepkg.ndimage"},
        direct_call_modules={"__main__"},
        native_callable_exports={
            "nativepkg.ndimage.distance_transform_edt": {
                "module": "nativepkg.ndimage",
                "name": "distance_transform_edt",
                "binding": "module_attr",
                "abi": "molt.object_call_v1",
            }
        },
        namespace_premise=WHOLE_PROGRAM,
    )

    gen.namespace_own_writes = rust_own_namespace_writes(
        (
            "def f(data):\n    import nativepkg.ndimage\n"
            "    return nativepkg.ndimage.distance_transform_edt(data)\n"
        )
    )
    gen.visit(
        ast.parse(
            "def f(data):\n    import nativepkg.ndimage\n"
            "    return nativepkg.ndimage.distance_transform_edt(data)\n"
        )
    )
    ir = gen.to_json()
    _assert_dotted_native_method_dispatch(ir, "nativepkg.ndimage")


def test_native_callable_dotted_chain_requires_imported_child_module() -> None:
    gen = SimpleTIRGenerator(
        known_modules={"nativepkg", "nativepkg.ndimage"},
        direct_call_modules={"__main__"},
        native_callable_exports={
            "nativepkg.ndimage.distance_transform_edt": {
                "module": "nativepkg.ndimage",
                "name": "distance_transform_edt",
                "binding": "module_attr",
                "abi": "molt.object_call_v1",
            }
        },
        namespace_premise=WHOLE_PROGRAM,
    )

    gen.namespace_own_writes = rust_own_namespace_writes(
        (
            "def f(data):\n    import nativepkg\n"
            "    return nativepkg.ndimage.distance_transform_edt(data)\n"
        )
    )
    gen.visit(
        ast.parse(
            "def f(data):\n    import nativepkg\n"
            "    return nativepkg.ndimage.distance_transform_edt(data)\n"
        )
    )
    ir = gen.to_json()
    _assert_dotted_native_method_dispatch(ir, "nativepkg")


def test_native_callable_module_attr_from_import_uses_captured_callable() -> None:
    gen = SimpleTIRGenerator(
        known_modules={"scipy", "scipy.ndimage"},
        direct_call_modules={"__main__"},
        native_callable_exports={
            "scipy.ndimage.distance_transform_edt": {
                "module": "scipy.ndimage",
                "name": "distance_transform_edt",
                "binding": "module_attr",
                "abi": "molt.object_call_v1",
            }
        },
    )

    gen.visit(
        ast.parse(
            "def f(inside):\n    from scipy.ndimage import distance_transform_edt\n"
            "    return distance_transform_edt(inside)\n"
        )
    )
    ir = gen.to_json()
    ops = [op for fn in ir["functions"] for op in fn["ops"]]
    assert not any(op["kind"] == "invoke_ffi" for op in ops)
    assert any(
        op["kind"]
        in {"call_bind", "call_func", "call_indirect", "call_keywords", "call_guarded"}
        for op in ops
    )


def _molt_main_ops(src: str) -> list[dict]:
    ir = compile_to_tir(src)
    main = next(fn for fn in ir["functions"] if fn.get("name") == "molt_main")
    return main["ops"]


def _const_str_map(ops: list[dict]) -> dict[str, str]:
    return {
        op["out"]: op["s_value"]
        for op in ops
        if op.get("kind") == "const_str" and "out" in op
    }


def _assert_live_global_call(
    ops: list[dict],
    name: str,
    *,
    attributes: tuple[str, ...] = (),
    argument: str | None = None,
) -> None:
    """Prove live callee and positional value custody after import callbacks."""
    consts = _const_str_map(ops)
    reads = [
        op
        for op in ops
        if op.get("kind") == "module_get_global"
        and consts.get((op.get("args") or [None, None])[1]) == name
    ]
    assert reads, f"missing live global read for {name}"
    chain = reads
    values = {op["out"] for op in reads}
    for position, attribute in enumerate(attributes):
        # The called attribute is CPython's method-form load: its callable is
        # the op's `var`, and the call adopts that (callable, self_or_null).
        called = position == len(attributes) - 1
        loads = [
            op
            for op in ops
            if (
                op.get("kind") == "get_attr_generic_obj"
                or (called and op.get("kind") == "load_method")
            )
            and op.get("s_value") == attribute
            and (op.get("args") or [None])[0] in values
        ]
        assert loads, f"{attribute} must be loaded from the live receiver"
        chain.extend(loads)
        values = {
            op["var"] if op["kind"] == "load_method" else op["out"] for op in loads
        }
    calls = [
        op
        for op in ops
        if op.get("kind") in {"call_func", "call_loaded_method"}
        and (op.get("args") or [None])[0] in values
    ]
    assert len(calls) == 1
    call = calls[0]
    # call_loaded_method carries the loaded self_or_null before the arguments.
    leading = 2 if call["kind"] == "call_loaded_method" else 1
    assert len(call["args"]) == (leading if argument is None else leading + 1)
    if argument is not None:
        argument_reads = {
            op["out"]
            for op in ops
            if op.get("kind") == "module_get_global"
            and consts.get((op.get("args") or [None, None])[1]) == argument
        }
        assert call["args"][leading] in argument_reads
    for consumer in [*chain, call]:
        assert set(consumer.get("args", ())) <= _defined_before(
            ops, ops.index(consumer)
        ), "branch-local SSA escaped into live dispatch"


@pytest.mark.parametrize(
    ("source", "name", "attributes"),
    [
        ("import os\nos.getcwd()\n", "os", ("getcwd",)),
        ("from os import getcwd\ngetcwd()\n", "getcwd", ()),
    ],
)
def test_module_import_store_callbacks_require_live_generic_callee(
    source: str, name: str, attributes: tuple[str, ...]
) -> None:
    ops = _lowered_ops(source)
    assert not any(op["kind"] == "invoke_ffi" for op in ops)
    _assert_live_global_call(ops, name, attributes=attributes)


@pytest.mark.parametrize("binding", ["direct_symbol", "module_attr"])
@pytest.mark.parametrize(
    ("source", "name", "attributes"),
    [
        (
            "import nativepkg.ndimage as ndi\nndi.distance_transform_edt(data)\n",
            "ndi",
            ("distance_transform_edt",),
        ),
        (
            "from nativepkg.ndimage import distance_transform_edt\n"
            "distance_transform_edt(data)\n",
            "distance_transform_edt",
            (),
        ),
        (
            "import nativepkg.ndimage\n"
            "nativepkg.ndimage.distance_transform_edt(data)\n",
            "nativepkg",
            ("ndimage", "distance_transform_edt"),
        ),
    ],
)
def test_native_export_metadata_does_not_override_callback_exposed_binding(
    binding: str, source: str, name: str, attributes: tuple[str, ...]
) -> None:
    ops = _lowered_ops(
        source,
        known_modules={"nativepkg", "nativepkg.ndimage"},
        direct_call_modules={"__main__"},
        native_callable_exports={
            "nativepkg.ndimage.distance_transform_edt": {
                "module": "nativepkg.ndimage",
                "name": "distance_transform_edt",
                "binding": binding,
                "abi": "molt.forward_f32_v1"
                if binding == "direct_symbol"
                else "molt.object_call_v1",
                **(
                    {"symbol": "molt_nativepkg_ndimage_distance_transform_edt"}
                    if binding == "direct_symbol"
                    else {}
                ),
            }
        },
    )
    assert not any(op["kind"] == "invoke_ffi" for op in ops)
    _assert_live_global_call(ops, name, attributes=attributes, argument="data")


def _defined_before(ops: list[dict], target_index: int) -> set[str]:
    """SSA values defined by ops strictly before target_index that are NOT
    produced inside an if/end_if region (i.e. defined on the fall-through
    path)."""
    defined: set[str] = set()
    depth = 0
    for op in ops[:target_index]:
        kind = op.get("kind")
        if kind == "if":
            depth += 1
        elif kind == "end_if":
            depth = max(0, depth - 1)
        # A method load also defines its callable, the op's second result.
        results = [op.get("out"), op.get("var") if kind == "load_method" else None]
        for result in results:
            if depth == 0 and isinstance(result, str) and result != "none":
                defined.add(result)
    return defined


def test_conditional_reimport_reads_global_not_branch_local() -> None:
    # A name imported unconditionally, then conditionally re-imported, then
    # read AFTER the branch must be read through MODULE_GET_GLOBAL, never
    # through the SSA value produced by the branch-local import, which is
    # undefined on the fall-through path (an uninitialised NaN-box sentinel
    # that reads as None and, when iterated, spins forever). This was the
    # numpy `_core/__init__.py` witness wedge: `import sys` in the except
    # handler, a conditional re-import, then `major, minor, *_ =
    # sys.version_info`.
    ops = _molt_main_ops(
        "import sys\n"
        "if len(sys.argv) > 100000:\n"
        "    import sys\n"
        "print(type(sys).__name__)\n"
    )
    consts = _const_str_map(ops)
    end_if_index = next(i for i, op in enumerate(ops) if op.get("kind") == "end_if")
    post = ops[end_if_index + 1 :]

    # The post-branch read of `sys` is a module_get_global for 'sys'.
    global_reads = [
        op
        for op in post
        if op.get("kind") == "module_get_global"
        and consts.get((op.get("args") or [None, None])[1]) == "sys"
    ]
    assert global_reads, (
        "post-branch sys read must route through module_get_global; "
        f"post ops: {[op.get('kind') for op in post]}"
    )

    # The condition can execute callbacks, so the type binding itself is a
    # live namespace read. Prove its real dynamic consumer and argument custody,
    # rather than requiring a name-only TYPE_OF specialization after effects.
    type_reads = [
        op
        for op in post
        if op.get("kind") == "module_get_global"
        and consts.get((op.get("args") or [None, None])[1]) == "type"
    ]
    assert type_reads
    type_values = {op["out"] for op in type_reads}
    calls = [
        op
        for op in post
        if op.get("kind") == "call_func"
        and (op.get("args") or [None])[0] in type_values
    ]
    assert calls
    sys_values = {op["out"] for op in global_reads}
    assert len(calls) == 1
    assert len(calls[0]["args"]) == 2
    assert calls[0]["args"][1] in sys_values
    for consumer in calls:
        available = _defined_before(ops, ops.index(consumer))
        assert set(consumer["args"]) <= available, (
            "branch-local SSA escaped into a call"
        )


def test_collect_assigned_names_includes_import_bindings() -> None:
    # Root-cause unit check: the binding collector must treat imports as
    # scope bindings exactly like CPython's symbol table, so visit_If's
    # module-scope flush/evict reconciles a conditionally (re)imported name.
    gen = SimpleTIRGenerator()
    body = ast.parse(
        "import sys\n"
        "import a.b.c\n"
        "import d.e as f\n"
        "from g import h, i as j\n"
        "from k import *\n"
    ).body
    assigned = gen._collect_assigned_names(body)
    assert {"sys", "a", "f", "h", "j"} <= assigned
    # `*` binds no specific name; the dotted `a.b.c` binds only the head.
    assert "b" not in assigned and "c" not in assigned and "*" not in assigned
    ordered = gen._collect_assigned_names_ordered(body)
    assert set(ordered) >= {"sys", "a", "f", "h", "j"}


@pytest.mark.parametrize(
    "name",
    [
        "array",
        "len",
        "list",
        "ValueError",
        "TYPE_CHECKING",
        "NotImplemented",
        "Ellipsis",
    ],
)
def test_import_star_dynamic_binding_precedes_bare_name_fallback(name: str) -> None:
    ops = _molt_main_ops(f"from ext import *\nresult = {name}\n")
    consts = _const_str_map(ops)
    assert any(
        op.get("kind") == "module_get_global"
        and consts.get((op.get("args") or [None, None])[1]) == name
        for op in ops
    ), "source-ordered dynamic bindings must be read from the live module namespace"
    assert not any(
        op.get("kind") == "import_name" and op.get("s_value") == name for op in ops
    )


def test_import_star_dynamic_binding_precedes_stdlib_bare_name_fallback() -> None:
    ops = _molt_main_ops("from ext import *\narray.__module__ = 'pkg'\n")
    consts = _const_str_map(ops)
    assert any(
        op.get("kind") == "module_get_global"
        and consts.get((op.get("args") or [None, None])[1]) == "array"
        for op in ops
    )
    assert not any(
        op.get("kind") == "import_name" and op.get("s_value") == "array" for op in ops
    )


@pytest.mark.parametrize(
    ("prefix", "expression", "name"),
    [
        ("array = 1\n", "array", "array"),
        ("", "abs(-1)", "abs"),
        ("", "len([])", "len"),
        ("from builtins import abs as original\n", "original(-1)", "original"),
        ("import math\n", "math.sqrt(4)", "math"),
        ("def original():\n    return 1\n", "original()", "original"),
        ("", "__name__", "__name__"),
    ],
)
def test_invalidated_bindings_precede_cached_values_and_direct_call_shortcuts(
    prefix: str, expression: str, name: str
) -> None:
    ops = _molt_main_ops(f"{prefix}from ext import *\nresult = {expression}\n")
    consts = _const_str_map(ops)
    assert any(
        op.get("kind") == "module_get_global"
        and consts.get((op.get("args") or [None, None])[1]) == name
        for op in ops
    ), "callee/value resolution must observe the live namespace after import-star"


def test_clean_builtin_read_retains_static_lowering() -> None:
    ops = _molt_main_ops("result = Ellipsis\n")
    assert any(op.get("kind") == "const_ellipsis" for op in ops)
    consts = _const_str_map(ops)
    assert not any(
        op.get("kind") == "module_get_global"
        and consts.get((op.get("args") or [None, None])[1]) == "Ellipsis"
        for op in ops
    )


def test_import_star_does_not_replace_lexical_parameter() -> None:
    ir = compile_to_tir("from ext import *\ndef f(array):\n    return array\n")
    functions = [fn for fn in ir["functions"] if fn.get("name") != "molt_main"]
    assert functions
    ops = [op for fn in functions for op in fn["ops"]]
    consts = _const_str_map(ops)
    assert not any(
        op.get("kind") == "module_get_global"
        and consts.get((op.get("args") or [None, None])[1]) == "array"
        for op in ops
    )


@pytest.mark.parametrize(
    "source",
    [
        "def f(abs):\n    return abs(-1)\n",
        "def replacement(value):\n    return value\nabs = replacement\nresult = abs(-1)\n",
        "def f(abs):\n    def g():\n        return abs(-1)\n    return g\n",
    ],
)
def test_bound_builtin_calls_do_not_use_name_only_specialization(source: str) -> None:
    ir = compile_to_tir(source)
    assert not any(
        op.get("kind") == "abs" for fn in ir["functions"] for op in fn["ops"]
    )


@pytest.mark.parametrize(
    "condition", ["[print('condition-effect')]", "[missing_condition]"]
)
def test_known_truth_retains_condition_ir_but_not_dead_successor(condition: str):
    source = f"if {condition}:\n    print('live-successor')\nelse:\n    print('dead-successor')\n"
    ops = _molt_main_ops(source)
    strings = set(_const_str_map(ops).values())
    assert "live-successor" in strings
    assert "dead-successor" not in strings
    if "print" in condition:
        assert "condition-effect" in strings
    else:
        assert "missing_condition" in strings
        assert any(op.get("kind") == "module_get_global" for op in ops)


def test_bare_type_checking_name_has_runtime_nameerror_lookup():
    ops = _molt_main_ops("print(TYPE_CHECKING)\n")
    consts = _const_str_map(ops)
    assert any(
        op.get("kind") == "module_get_global"
        and consts.get((op.get("args") or [None, None])[1]) == "TYPE_CHECKING"
        for op in ops
    )


def test_static_false_member_retains_walrus_owner_store():
    ops = _molt_main_ops(
        "import typing\nif (owner_alias := typing).TYPE_CHECKING:\n"
        "    print('dead-successor')\n"
    )
    consts = _const_str_map(ops)
    assert "dead-successor" not in consts.values()
    assert any(
        op.get("kind") == "module_set_attr"
        and consts.get((op.get("args") or [None, None])[1]) == "owner_alias"
        for op in ops
    )


def test_frontend_semantic_token_cannot_escape_after_serializer_rewrites(monkeypatch):
    import pytest

    generator = SimpleTIRGenerator()
    monkeypatch.setattr(
        generator,
        "_fuse_string_split_field_consumers_json",
        lambda ops: [{"kind": "CONST_NOT_IMPLEMENTED", "out": "sentinel"}],
    )
    assert generator.map_ops_to_json([]) == []
    split = MoltOp(
        kind="STRING_SPLIT",
        args=[MoltValue("input"), MoltValue("sep")],
        result=MoltValue("split"),
    )
    with pytest.raises(ValueError, match="escaped serialization"):
        generator.map_ops_to_json([split])


@pytest.mark.parametrize(
    ("declaration", "expression", "prefix", "form"),
    [
        ("def", "obj.m(effect())", False, "stack"),
        ("def", "obj.m(k=effect())", False, "stack"),
        ("async def", "obj.m(await effect())", True, "stack"),
        ("async def", "obj.m(k=await effect())", True, "stack"),
        ("def", "obj.m(*effect())", False, "expanded"),
        ("def", "obj.m(**effect())", False, "expanded"),
        ("async def", "obj.m(*(await effect()))", False, "expanded"),
        ("async def", "obj.m(**(await effect()))", False, "expanded"),
        ("def", "obj.m(" + ",".join("1" for _ in range(31)) + ")", False, "expanded"),
    ],
)
def test_method_receiver_prefix_is_consumed_before_source_arguments(
    declaration: str, expression: str, prefix: bool, form: str
) -> None:
    """CPython CALL retains a raw receiver; CALL_FUNCTION_EX binds a value.

    The nullable result must never become a Python object in a suspension frame.
    These exact transport and custody facts distinguish a plausible bound-method
    fallback, a duplicate receiver push, and loss of source form on scratch reload.
    Runtime diagnostics/effects remain independently differential-tested.
    """
    source = f"{declaration} f(obj, effect):\n    return {expression}\n"
    ir = compile_to_tir(source)
    (ops,) = [
        function["ops"]
        for function in ir["functions"]
        if any(
            op["kind"] in {"load_method", "get_attr_generic_obj"}
            and op.get("s_value") == "m"
            for op in function["ops"]
        )
    ]
    loads = [
        op for op in ops if op["kind"] == "load_method" and op.get("s_value") == "m"
    ]
    prefixes = [op for op in ops if op["kind"] == "callargs_push_method_receiver"]
    if form == "expanded":
        assert not loads and not prefixes
        (attribute,) = [
            op
            for op in ops
            if op["kind"] == "get_attr_generic_obj" and op.get("s_value") == "m"
        ]
        (call,) = [
            op
            for op in ops
            if op["kind"] in {"call_bind", "call_indirect", "call_keywords"}
        ]
        assert call["argument_custody"] == ["borrowed", "transferred"]
        (builder,) = [op for op in ops if op["kind"] == "callargs_new"]
        assert builder["s_value"] == "expanded"
        assert ops.index(attribute) < ops.index(builder) < ops.index(call)
        return
    (load,) = loads
    if not prefix:
        assert not prefixes
        _assert_loaded_method_call(ops, "m", positional_count=1)
        return
    (pushed,) = prefixes
    (builder,) = [op for op in ops if op["kind"] == "callargs_new"]
    (call,) = [op for op in ops if op["kind"] == "call_bind"]
    assert pushed["args"] == [builder["out"], load["out"]]
    assert "out" not in pushed
    assert call["argument_custody"] == ["transferred", "transferred"]
    assert not any(op["kind"] == "call_loaded_method" for op in ops)
    uses = [op for op in ops if load["out"] in op.get("args", ())]
    assert uses == [pushed], (
        "nullable words must be consumed once, without frame/cell storage"
    )
    effects = [
        op for op in ops if op["kind"] in {"call_func", "call_guarded", "state_yield"}
    ]
    assert effects and all(ops.index(pushed) < ops.index(effect) for effect in effects)
    assert ops.index(load) < ops.index(builder) < ops.index(pushed) < ops.index(call)


def test_nullable_method_receiver_serializes_only_as_prefix_operand() -> None:
    assert _map_single(
        MoltOp(
            kind="CALLARGS_PUSH_METHOD_RECEIVER",
            args=[MoltValue("builder")],
            result=MoltValue("none"),
            metadata={"self_or_null": "nullable"},
        )
    ) == {"kind": "callargs_push_method_receiver", "args": ["builder", "nullable"]}


@pytest.mark.parametrize("scope", ["local", "global"])
def test_super_bound_to_another_builtin_is_an_ordinary_call(scope: str) -> None:
    # A proof that ``super`` holds *a* builtin is not a proof that it holds
    # ``super``: ``super = len`` makes ``super().m()`` call ``len()``, which
    # raises TypeError in CPython. No super method load may be emitted.
    binding = "    super = len\n" if scope == "global" else ""
    local = "        super = len\n" if scope == "local" else ""
    ops = _lowered_ops(
        binding.replace("    ", "", 1) + "class Base:\n    def m(self): return 1\n"
        "class Child(Base):\n    def f(self):\n"
        + local
        + "        return super().m()\n",
        namespace_premise=replace(
            PythonNamespacePremise((), 0, 0, ()), opaque_activation_sources=()
        ),
    )
    assert not any(op["kind"] == "load_super_method" for op in ops)


@pytest.mark.parametrize(
    "declaration,argument", [("def", "k=effect()"), ("async def", "k=await effect()")]
)
def test_super_method_prefix_consumes_nullable_before_keyword_or_suspension(
    declaration: str, argument: str
) -> None:
    ir = compile_to_tir(
        "class Base:\n    def m(self, **kwargs): return kwargs\n"
        f"class Child(Base):\n    {declaration} f(self, effect):\n        return super().m({argument})\n"
    )
    # The builtin-super identity guard may duplicate a flat call's two arms.
    # An await cannot be duplicated into two resume states: it uses the real
    # super object, whose method load still consumes its nullable word here.
    load_kind = "load_method" if declaration == "async def" else "load_super_method"
    (ops,) = [
        function["ops"]
        for function in ir["functions"]
        if any(
            op["kind"] == load_kind and op.get("s_value") == "m"
            for op in function["ops"]
        )
    ]
    (load,) = [op for op in ops if op["kind"] == load_kind and op.get("s_value") == "m"]
    if declaration == "def":
        # No suspension: the loaded pair and the keyword's value cross as one
        # keyword call that consumes the nullable word once (HF-670).
        (call,) = [op for op in ops if load["out"] in op.get("args", ())]
        assert call["kind"] == "call_loaded_method"
        assert call["args"][:2] == [load["var"], load["out"]]
        assert call["keyword_names"] == ["k"]
        assert call["argument_custody"] == ["transferred"] * 3
        assert not any(op["kind"] == "callargs_push_method_receiver" for op in ops)
        return
    (prefix,) = [
        op
        for op in ops
        if op["kind"] == "callargs_push_method_receiver"
        and op["args"][1] == load["out"]
    ]
    assert prefix["args"][1] == load["out"]
    assert [op for op in ops if load["out"] in op.get("args", ())] == [prefix]
    call = next(op for op in ops[ops.index(prefix) :] if op["kind"] == "call_bind")
    assert call["argument_custody"] == ["transferred", "transferred"]
    effects = [
        op
        for op in ops[ops.index(load) : ops.index(call)]
        if op["kind"] in {"call_func", "call_guarded", "state_yield"}
    ]
    assert effects and all(ops.index(prefix) < ops.index(op) for op in effects)


@pytest.mark.parametrize(
    ("module_name", "role", "native"),
    [
        # CPython implements sys in C: Molt's sys is C glue.
        ("sys", "stdlib", True),
        # CPython ships os as Python source: Molt's os is Python code.
        ("os", "stdlib", False),
        # A user module named like a C module is user code.
        ("sys", "user", False),
        # A dotted child has a distinct source provider.
        ("sys.helper", "stdlib", False),
    ],
)
def test_c_glue_functions_carry_the_native_execution_kind(
    module_name: str, role: ModuleSourceRole, native: bool
) -> None:
    # HF-1035: SourceOwner.C_GLUE from CPYTHON_C_MODULES and the source role.
    gen = SimpleTIRGenerator(
        module_name=module_name,
        module_source_role=role,
        target_python=(3, 15),
    )
    gen.visit(ast.parse("def f():\n    return 1\n"))
    kinds = {
        func.get("execution_kind")
        for func in gen.to_json()["functions"]
        if func.get("module") == module_name
    }
    assert kinds == ({"native"} if native else {None})
