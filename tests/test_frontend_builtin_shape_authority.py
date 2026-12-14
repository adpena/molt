from __future__ import annotations

import ast

import pytest

from molt.compiler_analysis.python_binding_flow import analyze_python_source_bindings
from molt.frontend import (
    BoundMethodHint,
    MoltOp,
    MoltValue,
    SimpleTIRGenerator,
    compile_to_tir,
)
from molt.frontend._types import BUILTIN_TYPE_TAGS
from molt.frontend.diagnostics import FrontendRejection
from tests.source_declaration_support import assert_shared_tuple

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


def _raw_ops(source: str) -> list[MoltOp]:
    generator = SimpleTIRGenerator()
    generator.visit(generator.prepare_source(source))
    return generator.funcs_map["molt_main"]["ops"]


def _live_method_call(ops: list[MoltOp], method: str) -> MoltOp:
    """The one call whose callable is the method-form load of ``method``.

    CPython loads ``receiver.method`` as a pair before the arguments and calls
    that live callable; nothing else may stand in for the lookup.
    """
    (load,) = [op for op in ops if op.kind == "LOAD_METHOD" and op.args[1] == method]
    (call,) = [op for op in ops if op.args and op.args[0] is load.result]
    return call


@pytest.mark.parametrize("alias", [False, True])
@pytest.mark.parametrize(
    ("name", "arguments", "opcode"),
    [
        ("bool", "", "CONST_BOOL"),
        ("int", "", "CONST"),
        ("float", "", "CONST_FLOAT"),
        ("complex", "", "COMPLEX_FROM_OBJ"),
        ("str", "", "CONST_STR"),
        ("bytes", "", "CONST_BYTES"),
        ("bytearray", "", "BYTEARRAY_FROM_OBJ"),
        ("list", "", "LIST_NEW"),
        ("tuple", "", "TUPLE_NEW"),
        ("dict", "", "DICT_NEW"),
        ("set", "", "SET_NEW"),
        ("frozenset", "", "FROZENSET_NEW"),
        ("range", "4", "RANGE_NEW"),
        ("len", "b'abc'", "CONST"),
    ],
)
def test_shape_specialization_uses_captured_identity(
    alias: bool, name: str, arguments: str, opcode: str
) -> None:
    source = f"ctor = {name}\n" if alias else ""
    source += f"value = {'ctor' if alias else name}({arguments})\n"
    ops = _raw_ops(source)
    assert any(op.kind == opcode for op in ops)
    assert not any(
        op.kind in {"CALL_FUNC", "CALL_INDIRECT", "CALL_KEYWORDS"} for op in ops
    )


@pytest.mark.parametrize(
    "name", ["len", "list", "tuple", "range", "int", "str", "open"]
)
def test_shape_call_captures_live_callee_before_argument_callback(name: str) -> None:
    ops = _raw_ops(f"value = {name}(argument())\n")
    constants = {op.result.name: op.args[0] for op in ops if op.kind == "CONST_STR"}
    tags = {op.result.name: op.args[0] for op in ops if op.kind == "CONST"}
    # The callee is the live read, or the canonical type the binding flow
    # proves that read selects (HF-226). Either is captured before the
    # argument callback and is the object the call invokes.
    callee_loads = [
        (position, op.result)
        for position, op in enumerate(ops)
        if op.kind == "MODULE_GET_GLOBAL"
        and constants.get(op.args[1].name) == name
        or op.kind == "BUILTIN_TYPE"
        and name in BUILTIN_TYPE_TAGS
        and tags.get(op.args[0].name) == BUILTIN_TYPE_TAGS[name]
    ]
    assert len(callee_loads) == 1
    load_position, callee = callee_loads[0]
    invocation = next(
        position
        for position, op in enumerate(ops)
        if op.kind == "CALL_FUNC" and op.args[0] is callee
    )
    assert any(op.kind == "CALL_FUNC" for op in ops[load_position + 1 : invocation]), (
        "argument callback must occur between callable capture and invocation"
    )


@pytest.mark.parametrize("name", ["len", "range", "list", "tuple", "int"])
def test_shadowed_shape_name_is_not_specialization_authority(name: str) -> None:
    ops = _raw_ops(f"{name} = replacement\nvalue = {name}(3)\n")
    assert any(op.kind == "CALL_FUNC" for op in ops)
    assert not any(op.kind in {"LEN", "RANGE_NEW", "LIST_FROM_RANGE"} for op in ops)


@pytest.mark.parametrize("call", ["len()", "len(1, 2)", "range()", "list(1, 2)"])
def test_invalid_shape_arity_keeps_runtime_binding(call: str) -> None:
    ops = _raw_ops(f"value = {call}\n")
    assert any(op.kind == "CALL_FUNC" for op in ops)


@pytest.mark.parametrize(
    "body",
    [
        "for item in range(3):\n    pass\n",
        "value = [item for item in range(3)]\n",
        "value = ['x' for item in range(3)]\n",
        "value = list(range(3))\n",
    ],
)
def test_range_fusion_obeys_same_identity_authority(body: str) -> None:
    ir = compile_to_tir("range = replacement\n" + body)
    ops = [op for fn in ir["functions"] for op in fn["ops"]]
    assert any(op["kind"] == "call_func" for op in ops)
    assert not any(
        op["kind"] in {"range_new", "list_from_range", "loop_index_start"} for op in ops
    )


@pytest.mark.parametrize(
    ("name", "arguments"),
    [
        ("bool", ""),
        ("int", ""),
        ("float", ""),
        ("complex", ""),
        ("str", ""),
        ("bytes", ""),
        ("bytearray", ""),
        ("tuple", ""),
        ("list", ""),
        ("set", ""),
        ("frozenset", ""),
        ("dict", ""),
        ("range", "3"),
        ("len", "()"),
        ("open", "'sample.txt'"),
    ],
)
def test_callable_body_uses_its_activation_builtin_namespace(
    name: str,
    arguments: str,
) -> None:
    generator = SimpleTIRGenerator()
    generator.visit(
        generator.prepare_source(f"def value():\n    return {name}({arguments})\n")
    )
    ops = next(
        fn["ops"]
        for fn in generator.to_json()["functions"]
        if fn["name"] == "py.__main__.value"
    )
    constants = {op["out"]: op["s_value"] for op in ops if op["kind"] == "const_str"}
    (callee,) = [
        op["out"]
        for op in ops
        if op["kind"] == "module_get_global" and constants.get(op["args"][1]) == name
    ]
    (call,) = [
        op for op in ops if op["kind"] == "call_func" and op["args"][0] == callee
    ]
    assert call.get("type_hint", "Any") == "Any"


@pytest.mark.parametrize(
    ("source", "method"),
    [
        ("alias = float\ndef value():\n    return alias(1)\n", None),
        (
            "from builtins import float as alias\ndef value():\n    return alias(1)\n",
            None,
        ),
        ("import builtins as core\ndef value():\n    return core.float(1)\n", "float"),
        (
            "def value():\n    from builtins import float as alias\n    return alias(1)\n",
            None,
        ),
    ],
)
def test_rebound_global_or_import_alias_cannot_bypass_live_dispatch(
    source: str, method: str | None
) -> None:
    generator = SimpleTIRGenerator()
    generator.visit(generator.prepare_source(source))
    ops = next(
        fn["ops"]
        for fn in generator.to_json()["functions"]
        if fn["name"] == "py.__main__.value"
    )
    assert not any(op["kind"] == "float_from_obj" for op in ops)
    if method is None:
        assert any(op["kind"] == "call_func" for op in ops)
    else:
        (load,) = [
            op for op in ops if op["kind"] == "load_method" and op["s_value"] == method
        ]
        (call,) = [op for op in ops if op["kind"] == "call_loaded_method"]
        assert call["args"][:2] == [load["var"], load["out"]]


def test_alias_acquisition_reads_live_builtin_object() -> None:
    ops = _raw_ops("alias = len\n")
    assert any(op.kind == "MODULE_GET_GLOBAL" for op in ops)
    assert not any(op.kind == "BUILTIN_FUNC" for op in ops)


@pytest.mark.parametrize(
    "source",
    [
        # Every alias of the module mapping pops through the mapping.
        "value = globals().pop('key', None)\n",
        "namespace = globals()\nnamespace.pop('key', None)\n",
        "def owner(): pass\nowner.__globals__.pop('key', None)\n",
    ],
)
def test_bootstrap_namespace_aliases_share_exact_receiver_authority(
    source: str,
) -> None:
    assert any(op.kind == "DICT_POP" for op in _raw_ops(source))


def test_deferred_namespace_receiver_keeps_subclass_method_dispatch() -> None:
    ir = compile_to_tir("def owner():\n    return globals().pop('key', None)\n")
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "py.__main__.owner")
    assert not any(op["kind"] == "dict_pop" for op in ops)
    # The live lookup is CPython's method-form load: the callable in `var`.
    (load,) = [
        op for op in ops if op["kind"] == "load_method" and op.get("s_value") == "pop"
    ]
    assert any(
        op["kind"] == "call_loaded_method" and op["args"][0] == load["var"]
        for op in ops
    )


def test_immediate_import_alias_with_inert_operand_specializes() -> None:
    ir = compile_to_tir("from builtins import float as make\nvalue = make(1)\n")
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "molt_main")
    conversion_ops = [op for op in ops if op.get("source_line") == 2]
    assert any(op["kind"] == "float_from_obj" for op in conversion_ops)
    # Import protocol calls belong to line 1, not this constructor invocation.
    assert not any(op["kind"] == "call_func" for op in conversion_ops)


def test_exact_result_projection_never_recovers_unknown_from_frontend_hints() -> None:
    generator = SimpleTIRGenerator()
    generator.locals["value"] = MoltValue("value", type_hint="list")
    generator.boxed_local_hints["value"] = "list"
    assert generator._builtin_exact_type_from_expr(ast.Name(id="value")) is None
    assert generator._builtin_exact_type_from_expr(ast.Constant(value=1j)) == "complex"


@pytest.mark.parametrize(
    ("hint", "method", "arguments", "specialized"),
    [
        ("list", "append", "1", "LIST_APPEND"),
        ("dict", "get", "1", "DICT_GET"),
        ("set", "add", "1", "SET_ADD"),
        ("tuple", "count", "1", "TUPLE_COUNT"),
        ("str", "split", "'x'", "STRING_SPLIT"),
        ("bytes", "split", "b'x'", "BYTES_SPLIT"),
        ("bytearray", "split", "b'x'", "BYTEARRAY_SPLIT"),
    ],
)
def test_stale_receiver_hints_cannot_authorize_any_builtin_method_family(
    hint: str,
    method: str,
    arguments: str,
    specialized: str,
) -> None:
    # The flow sees `value` bound; the lowering's hint for it is stale.
    source = f"value = make()\nvalue.{method}({arguments})\n"
    generator = SimpleTIRGenerator()
    generator.python_binding_index = analyze_python_source_bindings(source)
    # Call lowering reads the module's call-form facts from sema.
    tree = ast.parse(source)
    generator._populate_sema_state(tree)
    generator.locals["value"] = MoltValue("value", type_hint=hint)
    statement = tree.body[1]
    assert isinstance(statement, ast.Expr)
    generator.visit(statement.value)
    ops = generator.funcs_map["molt_main"]["ops"]
    if method == "split":
        # Stale hints admit only an exact runtime guard, never direct lowering.
        assert any(op.kind == "CALL_FUNC" for op in ops)
        assert any(op.kind == specialized for op in ops)
        assert sum(op.kind == "IS" for op in ops) == 3
        assert any(op.kind == "GETATTR_GENERIC_OBJ" for op in ops)
        assert next(op for op in ops if op.kind == "TYPE_OF").args[0].type_hint == "Any"
    else:
        assert not any(op.kind == specialized for op in ops)
        # The hinted local stays the receiver of CPython's generic method call.
        call = _live_method_call(ops, method)
        assert call.kind == "CALL_LOADED_METHOD"
        load = next(op for op in ops if op.result is call.args[0])
        assert load.args[0].name == "value"

    reference_source = f"value = make()\nvalue.{method}\n"
    reference = SimpleTIRGenerator()
    reference.python_binding_index = analyze_python_source_bindings(reference_source)
    reference.locals["value"] = MoltValue("value", type_hint=hint)
    reference_statement = ast.parse(reference_source).body[1]
    assert isinstance(reference_statement, ast.Expr)
    result = reference.visit(reference_statement.value)
    assert not isinstance(result.type_hint, BoundMethodHint)


@pytest.mark.parametrize("policy", ["ignore", "check"])
def test_python_method_annotation_does_not_certify_its_return_lane(policy: str) -> None:
    generator = SimpleTIRGenerator(type_hint_policy=policy)
    generator.visit(
        generator.prepare_source(
            "class Owner:\n"
            "    def value(self) -> list:\n"
            "        if self:\n"
            "            return 17\n"
            "        return 23\n"
            "owner = Owner()\n"
            "result = owner.value()\n"
            "result.append(1)\n"
        )
    )
    ops = generator.funcs_map["molt_main"]["ops"]
    assert not any(op.kind == "LIST_APPEND" for op in ops)
    assert not any(op.kind == "CALL" and op.result.type_hint == "list" for op in ops)


def test_known_constructor_result_survives_callbackful_invocation() -> None:
    ops = _raw_ops("value = list(source)\n")
    call = next(op for op in ops if op.kind == "CALL_FUNC")
    assert call.result.type_hint == "list"


@pytest.mark.parametrize("callee", ["list", "constructor"])
def test_proven_list_constructor_uses_original_operand_extension(callee: str) -> None:
    prefix = "constructor = list\n" if callee == "constructor" else ""
    generator = SimpleTIRGenerator()
    program = prefix + f"result = {callee}((1, 2))\n"
    generator.visit(generator.prepare_source(program))
    ops = generator.funcs_map["molt_main"]["ops"]
    extension = next(op for op in ops if op.kind == "LIST_EXTEND")
    wire = next(
        fn["ops"]
        for fn in generator.to_json()["functions"]
        if fn["name"] == "molt_main"
    )
    (published,) = [op for op in wire if op["kind"] == "list_extend"]
    assert_shared_tuple(generator, program, wire, published["args"][1], (1, 2))
    assert any(op.kind == "LIST_NEW" and op.result is extension.args[0] for op in ops)
    assert extension.args[0].type_hint == "list"
    assert generator.global_elem_hints[extension.args[0].name] == "int"
    assert not any(op.kind in {"ITER_NEW", "ITER_NEXT", "LIST_APPEND"} for op in ops)


@pytest.mark.parametrize(
    ("expression", "kind"),
    [("dict(item=1)", "dict"), ("int('10', base=2)", "int"), ("list(*args)", "list")],
)
def test_generic_binding_preserves_independent_normal_result_kind(
    expression: str, kind: str
) -> None:
    ops = _raw_ops(f"value = {expression}\n")
    call = next(op for op in ops if op.kind in {"CALL_INDIRECT", "CALL_KEYWORDS"})
    assert call.result.type_hint == kind


@pytest.mark.parametrize(
    ("prefix", "callee"),
    [
        ("", "open"),
        ("acquire = open\n", "acquire"),
        ("from builtins import open as acquire\n", "acquire"),
        ("import builtins\n", "builtins.open"),
    ],
)
@pytest.mark.parametrize(
    ("arguments", "kind"),
    [
        ("'sample.txt'", "file_text"),
        ("'sample.bin', 'rb'", "file_bytes"),
        ("file='sample.bin', mode='rb'", "file_bytes"),
        ("path(), mode='r'", "file_text"),
        ("'sample', mode=mode", "Any"),
        ("*arguments", "Any"),
    ],
)
def test_open_aliases_transport_only_canonical_normal_result(
    prefix: str, callee: str, arguments: str, kind: str
) -> None:
    ops = _raw_ops(f"{prefix}stream = {callee}({arguments})\n")
    calls = [
        op for op in ops if op.kind in {"CALL_FUNC", "CALL_INDIRECT", "CALL_KEYWORDS"}
    ]
    assert calls
    assert calls[-1].result.type_hint == kind
    # Import transactions may publish __import__; they must not manufacture
    # a replacement for the particular callable captured by this source.
    assert not any(
        op.kind == "BUILTIN_FUNC" and op.args[0] == "molt_open_builtin" for op in ops
    )


def test_open_mode_alias_uses_evaluated_mode_fact() -> None:
    ops = _raw_ops("mode = 'rb'\nstream = open('sample.bin', mode)\n")
    call = next(op for op in ops if op.kind == "CALL_FUNC")
    assert call.result.type_hint == "file_bytes"


@pytest.mark.parametrize("mode", ["'r'", "'rb'"])
def test_open_result_does_not_restore_destination_after_previous_owner_release(
    mode: str,
) -> None:
    # The call result remains exact. STORE then releases the previous owner,
    # whose finalizer may replace this module slot before its next load.
    source = f"stream = previous\nstream = open('sample', {mode})\nvalue = stream\n"
    tree = ast.parse(source)
    index = analyze_python_source_bindings(source)
    call = tree.body[1].value
    reload = tree.body[2].value
    assert index.expression_result(call).kind in {"file_text", "file_bytes"}
    assert index.expression_result(reload).kind == "unknown"
    generator = SimpleTIRGenerator()
    generator.python_binding_index = index
    assert generator._builtin_exact_type_from_expr(reload) is None


@pytest.mark.parametrize("name", ["nullcontext", "closing"])
@pytest.mark.parametrize(
    ("prefix", "callee"),
    [
        ("", "{name}"),
        ("", "contextlib.{name}"),
        ("contextlib = replacement\n", "contextlib.{name}"),
        ("import contextlib\n", "contextlib.{name}"),
        ("from contextlib import {name} as acquire\n", "acquire"),
    ],
)
def test_context_constructor_spelling_never_manufactures_a_context(
    name: str,
    prefix: str,
    callee: str,
) -> None:
    source = prefix.format(name=name)
    source += f"manager = {callee.format(name=name)}(argument(), custom=1)\n"
    ops = _raw_ops(source)
    assert not any(op.kind in {"CONTEXT_NULL", "CONTEXT_CLOSING"} for op in ops)
    # The runtime binds the keyword against the live callable.
    if callee.startswith("contextlib."):
        assert _live_method_call(ops, name).kind == "CALL_LOADED_METHOD"
    else:
        assert any(op.kind == "CALL_KEYWORDS" for op in ops)


@pytest.mark.parametrize("prefix", ["", "math = replacement\n"])
def test_math_spelling_does_not_authorize_truncation(prefix: str) -> None:
    ops = _raw_ops(f"{prefix}value = math.trunc(argument(), custom=1)\n")
    assert not any(op.kind == "TRUNC" for op in ops)
    # The runtime binds the keyword against the live method-form load.
    assert _live_method_call(ops, "trunc").kind == "CALL_LOADED_METHOD"


@pytest.mark.parametrize("is_call", [False, True])
def test_failed_attribute_receiver_lowering_does_not_invent_an_operand(
    monkeypatch: pytest.MonkeyPatch,
    is_call: bool,
) -> None:
    generator = SimpleTIRGenerator()
    monkeypatch.setattr(generator, "visit", lambda node: None)
    call = ast.parse("receiver.method()").body[0].value
    with pytest.raises(FrontendRejection, match="Unsupported attribute.*receiver"):
        if is_call:
            generator._try_emit_attribute_receiver_call(call)
        else:
            generator.visit_Attribute(call.func)


@pytest.mark.parametrize("method", ["read", "write", "close", "flush"])
@pytest.mark.parametrize("rebound", [False, True])
def test_file_result_kind_does_not_authorize_method_substitution(
    method: str, rebound: bool
) -> None:
    source = "stream = open('sample.txt')\n"
    if rebound:
        source += f"stream.{method} = replacement\n"
    source += f"value = stream.{method}(custom=1)\n"
    ops = _raw_ops(source)
    assert not any(
        op.kind in {"FILE_READ", "FILE_WRITE", "FILE_CLOSE", "FILE_FLUSH"} for op in ops
    )
    # The runtime binds the keyword against the live method, whatever it is.
    call = _live_method_call(ops, method)
    assert call.kind == "CALL_LOADED_METHOD"
    assert (call.metadata or {})["keyword_names"] == ["custom"]
    assert call.result.type_hint == "Any"


@pytest.mark.parametrize(
    ("expression", "separator", "split_kind"),
    [
        ("open('sample.txt', encoding='user-codec')", "'|'", "STRING_SPLIT"),
        ("open('sample.bin', 'rb')", "b'|'", "BYTES_SPLIT"),
    ],
)
def test_file_iteration_does_not_restore_callback_visible_names(
    expression: str, separator: str, split_kind: str
) -> None:
    ops = _raw_ops(
        "items = []\n"
        f"with {expression} as stream:\n"
        "    for item in stream:\n"
        f"        parts = item.split({separator})\n"
        "        items.append(1)\n"
    )
    # A module target can be rebound by the old value's finalizer after STORE.
    # The iterator's returned value alone does not certify this later load.
    assert any(op.kind == split_kind for op in ops)
    assert any(op.kind == "TYPE_OF" for op in ops)
    assert sum(op.kind == "IS" for op in ops) >= 3
    assert any(op.kind == "GETATTR_GENERIC_OBJ" and op.args[1] == "split" for op in ops)
    assert not any(op.kind == "LIST_APPEND" for op in ops)


@pytest.mark.parametrize("name", ["str", "bytes"])
def test_protocol_constructor_result_is_not_assumed_exact(name: str) -> None:
    # CPython accepts a strict subclass returned by __str__/__bytes__. Such a
    # result can override subsequent operations and have observable cleanup.
    ops = _raw_ops(f"value = {name}(source)\n")
    call = next(op for op in ops if op.kind == "CALL_FUNC")
    assert call.result.type_hint == "Any"


@pytest.mark.parametrize(
    ("expression", "kind"),
    [
        ("str(source)", "STR_FROM_OBJ"),
        ("repr(source)", "REPR_FROM_OBJ"),
        ('f"{source!a}"', "ASCII_FROM_OBJ"),
        ('f"{source}"', "STRING_FORMAT"),
    ],
)
def test_proven_builtin_binding_does_not_prove_exact_protocol_result(
    expression: str, kind: str
) -> None:
    # PyObject_Str, PyObject_Repr and PyObject_Format accept str subclasses.
    # Proving the callee's identity cannot prove the user's hook result exact.
    generator = SimpleTIRGenerator()
    generator.visit(
        generator.prepare_source(f"def convert(source):\n    return {expression}\n")
    )
    ops = next(
        fn["ops"]
        for fn in generator.to_json()["functions"]
        if fn["name"].endswith(".convert")
    )
    conversions = [op for op in ops if op["kind"] == kind.lower()]
    assert conversions
    assert all(op.get("type_hint", "Any") == "Any" for op in conversions)


@pytest.mark.parametrize("expression", ['str("EXACT")', "str(123)", "str(True)"])
def test_proven_builtin_string_constructor_keeps_exact_result(expression: str) -> None:
    generator = SimpleTIRGenerator()
    generator.visit(
        generator.prepare_source(f"def convert():\n    return {expression}\n")
    )
    ops = next(
        fn["ops"]
        for fn in generator.to_json()["functions"]
        if fn["name"].endswith(".convert")
    )
    conversions = [op for op in ops if op["kind"] == "str_from_obj"]
    assert conversions
    assert all(op.get("type_hint", "Any") == "str" for op in conversions)


def test_inner_string_conversion_precedes_later_base_evaluation() -> None:
    ops = _raw_ops("value = int(str(1.5), base())\n")
    assert not any(op.kind == "INT_FROM_STR_OF_OBJ" for op in ops)
    conversion = next(
        position for position, op in enumerate(ops) if op.kind == "STR_FROM_OBJ"
    )
    assert any(op.kind == "CALL_FUNC" for op in ops[conversion + 1 :])


def test_constant_list_length_keeps_container_evaluation() -> None:
    ops = _raw_ops("value = len([1, 2])\n")
    assert any(op.kind == "LIST_NEW" for op in ops)
    assert any(op.kind == "LEN" for op in ops)


@pytest.mark.parametrize(
    ("literal", "kind"), [("[]", "list"), ("{}", "dict"), ("()", "tuple")]
)
@pytest.mark.parametrize("callback", [False, True])
def test_receiver_exactness_comes_only_from_source_point_result(
    literal: str, kind: str, callback: bool
) -> None:
    source = f"x = {literal}\n" + ("mutate()\n" if callback else "") + "value = x\n"
    tree = ast.parse(source)
    generator = SimpleTIRGenerator()
    generator.python_binding_index = analyze_python_source_bindings(source)
    receiver = tree.body[-1].value
    assert (generator._builtin_exact_type_from_expr(receiver) == kind) is not callback


def test_frontend_iteration_hint_projects_canonical_clause_fact() -> None:
    source = "for item in ['value']:\n    pass\n"
    tree = ast.parse(source)
    loop = tree.body[0]
    assert isinstance(loop, ast.For)
    generator = SimpleTIRGenerator()
    generator.python_binding_index = analyze_python_source_bindings(source)
    iterable = MoltValue("stale", type_hint="bytes")

    assert generator._iteration_element_hint(loop, iterable) == "str"


def test_unknown_canonical_iteration_fact_does_not_fall_back_to_frontend_hint() -> None:
    source = "for item in source:\n    pass\n"
    tree = ast.parse(source)
    loop = tree.body[0]
    assert isinstance(loop, ast.For)
    generator = SimpleTIRGenerator()
    generator.python_binding_index = analyze_python_source_bindings(source)
    iterable = MoltValue("source", type_hint="list")
    generator.container_elem_hints[iterable.name] = "int"

    assert generator._iteration_element_hint(loop, iterable) is None


@pytest.mark.parametrize("kind", ["file_text", "file_bytes"])
def test_file_mode_hint_alone_never_certifies_an_iteration_item(kind: str) -> None:
    generator = SimpleTIRGenerator()
    assert generator._iterable_element_hint(MoltValue("file", type_hint=kind)) is None
