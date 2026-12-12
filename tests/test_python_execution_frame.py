"""Source-frame argument zero and PEP 709 storage ownership."""

import ast
from types import CodeType
from typing import Literal, get_args

import pytest

from tests.host_tool_fixtures import host_ir_verifier as host_ir_verifier

from molt.frontend import MoltOp, MoltValue, SimpleTIRGenerator
from molt.frontend._types import (
    BUILTIN_TYPE_TAGS,
    FRAME_ENTRY_STATEFUL,
    CodeSlotDeclaration,
    SimpleIROp,
)
from molt.frontend.lowering.function_lifecycle import FunctionLifecycleMixin
from tests.compiled_declaration_support import compiled_declaration
from tools.check_ir_structure import verify_frontend_tir

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


def test_location_encoding_is_decoded_by_cpython_without_source_inference():
    from molt.frontend.lowering.frame_locations import SourcePosition, encode_locations

    positions = [
        SourcePosition(7, 7, -1, -1),
        SourcePosition(13, 15, 4, 19),
        SourcePosition(9, 9, 2, 8),
        SourcePosition(1000, 1001, 200, 250),
    ]
    # CPython's own code-table reader is independent of Molt's encoder/decoder.
    code = compile("pass", "<location-oracle>", "exec").replace(
        co_firstlineno=7, co_linetable=encode_locations(7, positions)
    )
    assert list(code.co_positions()) == [
        (7, 7, None, None),
        (13, 15, 4, 19),
        (9, 9, 2, 8),
        (1000, 1001, 200, 250),
    ]


@pytest.mark.usefixtures("host_ir_verifier")
def test_class_code_locations_and_first_line_follow_the_cpython_code_owner():

    source = "@decorate\nclass Subject:\n    raise RuntimeError('class body')\n"
    oracle = next(
        code
        for code in compile(source, "<oracle>", "exec").co_consts
        if isinstance(code, CodeType)
    )
    _, ir = compile_source(source, (3, 12))
    main = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "molt_main")
    definitions = {op["out"]: op for op in main if op.get("out")}
    enter = next(op for op in main if op.get("s_value") == "molt_class_frame_enter")
    code = definitions[enter["args"][0]]
    assert code["kind"] == "namespace_code_compiled"
    declaration = compiled_declaration(bytes(definitions[code["args"][0]]["bytes"]))
    assert declaration.name == oracle.co_name
    assert declaration.qualname == oracle.co_qualname
    assert declaration.first_line == oracle.co_firstlineno
    table = bytes(definitions[code["args"][1]]["bytes"])
    positions = list(oracle.replace(co_linetable=table).co_positions())
    published = [
        positions[definitions[op["args"][0]]["value"]]
        for op in main
        if op.get("s_value") == "molt_class_frame_set_location"
    ]
    assert any(position[:2] == (3, 3) for position in published)
    assert not any("class_frame" in op for op in main)


@pytest.mark.usefixtures("host_ir_verifier")
def test_class_location_survives_synthetic_exception_checks() -> None:
    source = "class Subject:\n    def method(self, value=(first(), second())):\n        return value\n"
    _, ir = compile_source(source, (3, 15))
    main = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "molt_main")
    definitions = {op["out"]: op for op in main if op.get("out")}
    location_indices = [
        definitions[op["args"][0]]["value"]
        for op in main
        if op.get("s_value") == "molt_class_frame_set_location"
    ]
    assert len(location_indices) >= 2
    # The enclosing default resumes at its original position after each call.
    # Only a repeated publication with no intervening site is redundant.
    assert all(a != b for a, b in zip(location_indices, location_indices[1:]))
    assert sum(op["kind"] == "check_exception" for op in main) > len(location_indices)


def _function_positions(
    ops: list[SimpleIROp], symbol: str, code_object: CodeType
) -> list[tuple[int | None, int | None, int | None, int | None]]:
    definitions = {op["out"]: op for op in ops if op.get("out")}
    constructor = next(
        op for op in ops if op["kind"] == "code_slot_set" and op["s_value"] == symbol
    )
    code = definitions[constructor["args"][0]]
    assert code["kind"] == "function_init_compiled"
    locations = definitions[code["args"][5]]
    assert locations["kind"] == "const_bytes"
    table = bytes(locations["bytes"])
    return list(code_object.replace(co_linetable=table).co_positions())


@pytest.mark.usefixtures("host_ir_verifier")
def test_multiline_frame_reads_publish_the_expression_position() -> None:
    source = "def sample(frame):\n    return (\n        frame.f_lineno,\n        frame.f_lasti,\n    )\n"
    _, ir = compile_source(source, (3, 12))
    function = next(f for f in ir["functions"] if f["name"].endswith(".sample"))
    code = next(
        item
        for item in compile(source, "<oracle>", "exec").co_consts
        if isinstance(item, CodeType)
    )
    positions = _function_positions(
        next(f["ops"] for f in ir["functions"] if f["name"] == "molt_main"),
        function["name"],
        code,
    )
    published = [
        positions[op["value"]]
        for op in function["ops"]
        if op["kind"] == "frame_set_location"
    ]
    assert (3, 3, 8, 22) in published
    assert (4, 4, 8, 21) in published
    assert (2, 5, 4, 5) in published, "a pure return still publishes its terminal range"


def test_multiline_method_lookup_and_call_keep_their_own_ranges() -> None:
    import dis

    source = "def example(receiver, value):\n    return receiver.pick(\n        value\n    )\n"
    code = next(
        item
        for item in compile(source, "<oracle>", "exec").co_consts
        if isinstance(item, CodeType)
    )
    instructions = list(dis.get_instructions(code))
    lookup = next(item.positions for item in instructions if item.argval == "pick")
    call = next(item.positions for item in instructions if item.opname == "CALL")
    gen = SimpleTIRGenerator(module_name="position")
    gen.visit(gen.prepare_source(source))
    symbol = "py.position.example"
    functions = gen.to_json()["functions"]
    ops = next(fn["ops"] for fn in functions if fn["name"] == symbol)
    positions = _function_positions(
        next(f["ops"] for f in functions if f["name"] == "molt_main"), symbol, code
    )
    current = None
    observed = {}
    for op in ops:
        if op["kind"] == "frame_set_location":
            current = positions[op["value"]]
        elif op["kind"] in {"load_method", "call_loaded_method"}:
            observed[op["kind"]] = current
    assert observed == {"load_method": lookup, "call_loaded_method": call}


@pytest.mark.usefixtures("host_ir_verifier")
def test_location_tables_do_not_replace_shared_none_metadata():
    _, ir = compile_source(
        "def sample(value: int) -> tuple:\n    return (value,)\n", (3, 12)
    )
    checked = 0
    for function in ir["functions"]:
        definitions = {op["out"]: op for op in function["ops"] if op.get("out")}
        for op in function["ops"]:
            if op["kind"] != "function_init_compiled":
                continue
            # Defaults are runtime operands independent of both static tables.
            for index in (2, 3):
                assert definitions[op["args"][index]]["kind"] == "const_none"
            assert op["args"][4] != op["args"][5]
            for index in (4, 5):
                assert definitions[op["args"][index]]["kind"] == "const_bytes"
            checked += 1
    assert checked > 0


@pytest.mark.usefixtures("host_ir_verifier")
def test_counted_range_loop_index_machinery_emits_no_exception_check():
    # range() bounds are exact ints (operator.index results since CPython 3.10),
    # so the counted loop's index start, bound compare, simple-name binding and
    # increment cannot raise and own no Origin event. Each exceptional check
    # there would be a pending read per iteration (call_anatomy.md, "Location
    # publication cost", M3). The authored body keeps its own checks.
    # The counted-loop producer still serves closures. A direct source
    # callable emits an ordinary iterator for the TIR solver.
    source = (
        "def outer(marker):\n"
        "    def run(n):\n"
        "        total = 0\n"
        "        for i in range(n):\n"
        "            total += i\n"
        "        return total, marker\n"
        "    return run\n"
    )
    _, ir = compile_source(source, (3, 12))
    (ops,) = [
        f["ops"]
        for f in ir["functions"]
        if any(op["kind"] == "loop_index_start" for op in f["ops"])
    ]
    start = next(i for i, op in enumerate(ops) if op["kind"] == "loop_index_start")
    body = next(i for i in range(start, len(ops)) if ops[i]["kind"] == "line")
    step = next(i for i in range(body, len(ops)) if ops[i]["kind"] == "loop_index_next")
    latch = next(
        i for i in range(step, body, -1) if ops[i].get("out") == ops[step]["args"][0]
    )
    end = next(i for i in range(step, len(ops)) if ops[i]["kind"] == "loop_continue")
    machinery = ops[start:body] + ops[latch : end + 1]
    assert {op["kind"] for op in machinery} >= {"lt", "frame_home_store", "add"}
    assert [op for op in machinery if op["kind"] == "check_exception"] == []
    authored = ops[body:latch]
    assert any(
        op["kind"] == "check_exception" and op["exception_edge"] == "origin"
        for op in authored
    ), "the body's own operations keep their Origin checks"


def compile_source(source, target=(3, 14)):
    generator = SimpleTIRGenerator(target_python=target)
    generator.visit(generator.prepare_source(source))
    ir = generator.to_json()
    verification = verify_frontend_tir(ir)
    assert verification.ok, verification.errors
    return generator, ir


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize(
    "expression",
    ["super(int, 1)", "super(*(int, 1))", "super(type=int, object=1)", "super(**{})"],
)
@pytest.mark.usefixtures("host_ir_verifier")
def test_explicit_super_uses_ordinary_call_dispatch(expression, target):
    # Exercise module and function scope through their real semantic analysis.
    # Expanded calls require the module's argument plan before lowering.
    for source, symbol in (
        (expression, "molt_main"),
        (f"def probe(): return {expression}\n", "py.__main__.probe"),
    ):
        _, ir = compile_source(source, target)
        ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == symbol)
        assert_explicit_super_arguments(ops, expression)
        assert not any(op.get("s_value") == "molt_super_from_frame" for op in ops)


def runtime_calls(ops: list[MoltOp], symbol: str) -> list[int]:
    return [
        index
        for index, op in enumerate(ops)
        if op.kind == "CALL" and op.args and op.args[0] == symbol
    ]


def names_callable(producers: dict[str, MoltOp], value: MoltValue, name: str) -> bool:
    """Match the actual callable operand, never an unrelated nearby name load."""
    callee = producers.get(value.name)
    if callee is None:
        return False
    if callee.kind == "MODULE_GET_GLOBAL":
        name_op = producers[callee.args[1].name]
        return name_op.kind == "CONST_STR" and name_op.args == [name]
    if callee.kind == "BUILTIN_TYPE" and name in BUILTIN_TYPE_TAGS:
        tag = producers[callee.args[0].name]
        return tag.kind == "CONST" and tag.args == [BUILTIN_TYPE_TAGS[name]]
    return False


def builtin_calls(ops: list[MoltOp], name: str = "super") -> list[int]:
    """Resolve retained callable operands or the admitted frame-super primitive."""
    producers: dict[str, MoltOp] = {}
    calls = []
    for index, op in enumerate(ops):
        if (
            name == "super"
            and op.kind == "CALL"
            and op.args == ["molt_super_from_frame"]
        ):
            calls.append(index)
        elif op.kind in {"CALL_FUNC", "CALL_BIND", "CALL_INDIRECT", "CALL_KEYWORDS"}:
            assert op.args and isinstance(op.args[0], MoltValue)
            if names_callable(producers, op.args[0], name):
                calls.append(index)
        producers[op.result.name] = op
    return calls


def _callee_values(ops: list[SimpleIROp], name: str) -> set[str]:
    from tests.test_frontend_builtin_call_lowering import (
        _binding_reads,
        _module_attr_accesses,
    )

    values = set(_module_attr_accesses(ops, "module_get_global", name))
    if name in BUILTIN_TYPE_TAGS:
        tags = {
            op["out"]
            for op in ops
            if op["kind"] == "const" and op.get("value") == BUILTIN_TYPE_TAGS[name]
        }
        values.update(
            op["out"]
            for op in ops
            if op["kind"] == "builtin_type" and op["args"][0] in tags
        )
    return _binding_reads(ops, values)


def _super_call(ops: list[SimpleIROp]) -> SimpleIROp:
    values = _callee_values(ops, "super")
    (call,) = [
        op
        for op in ops
        if op["kind"] in {"call_func", "call_keywords", "call_bind", "call_indirect"}
        and op["args"][0] in values
    ]
    return call


def assert_explicit_super_arguments(ops: list[SimpleIROp], expression: str) -> None:
    call = _super_call(ops)
    before = ops[: ops.index(call)]
    producers = {op["out"]: op for op in before if "out" in op}

    def assert_pair(values: list[str]) -> None:
        cls, value = values
        assert cls in _callee_values(before, "int")
        assert producers[value]["kind"] == "const" and producers[value]["value"] == 1

    if expression == "super(int, 1)":
        assert call["kind"] == "call_func"
        assert_pair(call["args"][1:])
        return
    if expression == "super(type=int, object=1)":
        assert call["kind"] == "call_keywords"
        assert call["keyword_names"] == ["type", "object"]
        assert_pair(call["args"][1:])
        return
    assert call["kind"] in {"call_bind", "call_indirect"}
    _, builder = call["args"]
    assert producers[builder]["kind"] == "callargs_new"
    (expand,) = [
        op
        for op in before
        if op["kind"].startswith("callargs_")
        and op.get("args")
        and op["args"][0] == builder
    ]
    value = producers[expand["args"][1]]
    if expression == "super(*(int, 1))":
        assert expand["kind"] == "callargs_expand_star"
        assert value["kind"] == "call_func"
        constructor, items = value["args"]
        assert constructor in _callee_values(before, "tuple")
        assert producers[items]["kind"] == "tuple_new"
        assert_pair(producers[items]["args"])
    else:
        assert expression == "super(**{})"
        assert expand["kind"] == "callargs_expand_kwstar"
        assert value["kind"] == "dict_new" and not value.get("args")


@pytest.mark.parametrize("kind", ["CALL_FUNC", "CALL_BIND", "CALL_INDIRECT"])
def test_builtin_consumer_requires_the_actual_preceding_callee_definition(kind):
    key = MoltValue("key", type_hint="str")
    named = MoltValue("named")
    unrelated = MoltValue("unrelated")
    builder = MoltValue("builder", type_hint="callargs")
    prefix = [
        MoltOp(kind="CONST_STR", args=["super"], result=key),
        MoltOp(kind="CALLARGS_NEW", args=[], result=builder),
    ]
    lookup = MoltOp(
        kind="MODULE_GET_GLOBAL", args=[MoltValue("module"), key], result=named
    )
    tail = [] if kind == "CALL_FUNC" else [builder]
    wrong_call = MoltOp(kind=kind, args=[unrelated, *tail], result=MoltValue("wrong"))
    call = MoltOp(kind=kind, args=[named, *tail], result=MoltValue("result"))
    assert builtin_calls([*prefix, lookup, wrong_call]) == []
    assert builtin_calls([*prefix, call, lookup]) == []
    assert builtin_calls([*prefix, lookup, call]) == [len(prefix) + 1]


def home_stores(
    ops: list[MoltOp], slot: int, kind: str = "FRAME_HOME_STORE"
) -> list[int]:
    return [
        index
        for index, op in enumerate(ops)
        if op.kind == kind and op.metadata == {"slot": slot}
    ]


def synchronous_entry(ops: list[MoltOp]) -> int:
    """The index of a synchronous frame's entry. Such a frame publishes no
    context: super() reads its code's argument count, code slot 0 and the home
    of its ``__class__`` free variable when it runs. Its entry carries the
    home count that lets compiled code push the frame record inline."""
    assert not any(op.kind == "FRAME_CONTEXT_SET" for op in ops)
    ((index, entry),) = [
        (index, op) for index, op in enumerate(ops) if op.kind == "TRACE_ENTER_SLOT"
    ]
    assert len(entry.args) == 2 and entry.args[1] >= 0
    for op in ops:
        if op.kind.startswith("FRAME_HOME_"):
            assert op.metadata is not None
            assert op.metadata["slot"] < entry.args[1] & 0xFFFF_FFFF
    return index


def stateful_entry(ops: list[MoltOp]) -> int:
    """The index of a stateful activation's entry. Such a frame publishes no
    context either: super() reads its code's argument count, its task
    payload's first parameter slot and its closure's ``__class__`` cell when it
    runs, so no resume republishes anything. Its entry names the persistent
    record compiled code links inline."""
    assert not any(op.kind == "FRAME_CONTEXT_SET" for op in ops)
    ((index, entry),) = [
        (index, op) for index, op in enumerate(ops) if op.kind == "TRACE_ENTER_SLOT"
    ]
    assert entry.args[1:] == [FRAME_ENTRY_STATEFUL]
    return index


def code_argcount(generator: SimpleTIRGenerator, symbol: str) -> int:
    """``co_argcount`` of the code object published for ``symbol``."""
    for function in generator.funcs_map.values():
        ops = function["ops"]
        definitions = {op.result.name: op for op in ops}
        for op in ops:
            if op.kind == "CODE_SLOT_SET" and op.metadata == {"code_symbol": symbol}:
                code = definitions[op.args[0].name]
                assert code.kind == "FUNCTION_INIT_COMPILED"
                declaration = definitions[code.args[4].name]
                assert declaration.kind == "CONST_BYTES"
                return compiled_declaration(declaration.args[0]).positional_count
    raise AssertionError(f"no code object published for {symbol}")


def closure_cell_read(op: MoltOp) -> tuple[MoltValue, MoltValue] | None:
    """The (closure tuple, slot) a free-variable cell read takes: the
    ``molt_closure_cell`` call that reads the tuple's physical storage
    (HF-995)."""
    if (
        op.kind == "CALL"
        and len(op.args) == 3
        and op.args[0] == "molt_closure_cell"
        and isinstance(op.args[1], MoltValue)
        and isinstance(op.args[2], MoltValue)
    ):
        return op.args[1], op.args[2]
    return None


def class_cell_home(ops: list[MoltOp]) -> MoltOp | None:
    """The home store of the frame's ``__class__`` free variable: the closure
    tuple's own cell, in one of the code's trailing free slots."""
    definitions = {op.result.name: op for op in ops}
    stores = [
        op
        for op in ops
        if op.kind == "FRAME_HOME_CELL"
        and (read := closure_cell_read(definitions[op.args[0].name])) is not None
        and read[0].name == "__molt_closure__"
    ]
    return stores[-1] if stores else None


def super_consumer_ops(
    generator: SimpleTIRGenerator, *, generator_frame: bool = False
) -> list[MoltOp]:
    matches = [
        function["ops"]
        for name, function in generator.funcs_map.items()
        if ("genexpr_" in name) == generator_frame and builtin_calls(function["ops"])
    ]
    assert len(matches) == 1
    return matches[0]


def storage_owner(ops: list[MoltOp], value: MoltValue) -> tuple[object, ...]:
    """Compare actual slot/cell transport, not incidental SSA extraction names."""
    producer = next((op for op in ops if op.result.name == value.name), None)
    if producer is None:
        return ("parameter", value.name)
    if producer.kind in {"BINDING_ALIAS", "IDENTITY_ALIAS"}:
        return storage_owner(ops, producer.args[0])
    if producer.kind == "LOAD_VAR":
        assert producer.metadata is not None
        return ("local", producer.metadata["var"])
    if producer.kind in {"FRAME_HOME_STORE", "FRAME_HOME_LOAD"}:
        assert producer.metadata is not None
        return ("frame-home", producer.metadata["slot"])
    if producer.kind == "LOAD_CLOSURE":
        return ("task", producer.args[0], producer.args[1])
    return ("value", value.name)


@pytest.mark.parametrize(
    ("signature", "expected"),
    [
        ("receiver, /, value", "receiver"),
        ("receiver, value=1", "receiver"),
        ("*args", None),
        ("*, receiver", None),
        ("**kwargs", None),
        ("", None),
    ],
)
@pytest.mark.usefixtures("host_ir_verifier")
def test_argzero_is_source_positional_not_transport_or_keyword(signature, expected):
    node = ast.parse(f"def function({signature}): pass").body[0]
    assert isinstance(node, ast.FunctionDef)
    assert FunctionLifecycleMixin._python_first_positional_arg(node.args) == expected
    source = f"def function({signature}): return super()\n"
    generator, ir = compile_source(source)
    symbol = "py.__main__.function"
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == symbol)
    assert ops[0]["kind"] == "trace_enter_slot"
    assert len(_super_call(ops)["args"]) == 1
    # "No arguments" is the code's own fact, as in CPython.
    code = next(
        const
        for const in compile(source, "<argzero>", "exec").co_consts
        if hasattr(const, "co_varnames")
    )
    assert code_argcount(generator, symbol) == code.co_argcount
    assert (code.co_argcount == 0) == (expected is None)
    if expected is not None:
        # Code slot 0, CPython's localsplus[0], is the positional parameter.
        assert code.co_varnames[0] == expected
        store = next(
            op for op in ops if op["kind"] == "frame_home_store" and op["value"] == 0
        )
        assert store["args"] == [expected]


def test_source_frame_argument_is_reset_and_restored():
    generator = SimpleTIRGenerator()
    generator.start_function(
        "outer",
        params=["receiver"],
        python_first_arg="receiver",
        code_slots=CodeSlotDeclaration(("receiver",), ("receiver",), (), ()),
    )
    generator.python_frame_context_active = True
    saved = generator._capture_function_state()
    generator.start_function(
        "poll",
        params=["self"],
        compiler_params={"self"},
        code_slots=CodeSlotDeclaration((), (), (), ()),
    )
    assert generator.current_python_first_arg is None
    assert not generator.python_frame_context_active
    generator._restore_function_state(saved)
    assert generator.current_python_first_arg == "receiver"
    assert generator.python_frame_context_active


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize(
    "expression",
    [
        "[super() for item in values]",
        "{super() for item in values}",
        "{item: super() for item in values}",
        "[super() for item in values for inner in values]",
        "[[super() for inner in values] for item in values]",
        "[super() for (item, *rest) in values]",
    ],
)
@pytest.mark.usefixtures("host_ir_verifier")
def test_materialized_shapes_never_manufacture_generator_frames(expression, target):
    _, ir = compile_source(
        "class Subject:\n"
        "    def method(receiver, values):\n"
        f"        return {expression}\n",
        target,
    )
    assert not any("genexpr_" in fn["name"] for fn in ir["functions"])


@pytest.mark.usefixtures("host_ir_verifier")
def test_pep709_super_reads_shadowed_slot_and_restores_owner():
    generator, _ = compile_source(
        "class Subject:\n"
        "    def method(receiver):\n"
        "        values = [super() for receiver in (0,)]\n"
        "        return super()\n"
    )
    ops = super_consumer_ops(generator)
    inner_call, outer_call = builtin_calls(ops)
    # Argument zero is code slot 0, which the comprehension's binding takes
    # over and then gives back, so no scope publishes anything.
    entry = synchronous_entry(ops)
    (take,) = home_stores(ops, 0, "FRAME_HOME_TAKE")
    restores = [
        index for index in home_stores(ops, 0) if ops[index].args == [ops[take].result]
    ]
    assert len(restores) == 2, "normal and exceptional exits both give it back"
    shadow = next(
        index for index in home_stores(ops, 0) if take < index and index not in restores
    )
    assert entry < take < shadow < inner_call < min(restores)
    assert max(restores) < outer_call


@pytest.mark.usefixtures("host_ir_verifier")
def test_real_generator_super_reads_hidden_iterator_not_enclosing_self():
    generator, ir = compile_source(
        "class Subject:\n"
        "    def method(receiver):\n"
        "        return (super() for item in (1,))\n"
    )
    assert any("genexpr_" in fn["name"] for fn in ir["functions"])
    ops = super_consumer_ops(generator, generator_frame=True)
    # Argument zero is the genexpr's own first parameter, its hidden iterator,
    # which super() reads from the task payload; nothing is published.
    stateful_entry(ops)
    # The loop advances the payload's hidden iterator itself; the coroutine
    # frame split, not a frontend slot copy, carries it across each yield.
    iterator = next(op for op in ops if op.kind == "ITER_NEXT")
    owner = storage_owner(ops, iterator.args[0])
    assert owner[0] == "task", "the hidden iterator lives in the payload"
    assert owner[1] == "self", "the payload is the poll's transport"


@pytest.mark.parametrize("reducer", ["sum", "any", "all"])
@pytest.mark.usefixtures("host_ir_verifier")
def test_frame_observing_generator_reductions_retain_real_frame(reducer):
    _, ir = compile_source(
        "class Subject:\n"
        "    def method(receiver):\n"
        f"        return {reducer}(super() for item in range(2))\n"
    )
    assert any("genexpr_" in fn["name"] for fn in ir["functions"])


@pytest.mark.usefixtures("host_ir_verifier")
def test_deferred_arithmetic_reduction_retains_live_callable_and_generator():
    from tests.test_frontend_builtin_call_lowering import _positional_call

    _, ir = compile_source(
        "def total(values): return sum(item * item for item in values)\n"
    )
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "py.__main__.total")
    call = _positional_call(ops, _callee_values(ops, "sum"), 1)
    producers = {op["out"]: op for op in ops[: ops.index(call)] if "out" in op}
    task = producers[call["args"][1]]
    assert task["kind"] == "alloc_task"
    constructor = producers[task["args"][0]]
    assert constructor["kind"] in {"func_new", "func_new_closure"}
    assert task["s_value"] == constructor["s_value"]
    assert any(fn["name"] == task["s_value"] for fn in ir["functions"])


@pytest.mark.parametrize(
    "expression",
    [
        "[lambda: item for item in values for inner in values]",
        "[[lambda: item for inner in values] for item in values]",
        "[lambda: item async for item in values]",
    ],
)
@pytest.mark.usefixtures("host_ir_verifier")
def test_scoped_capture_storage_and_async_transport_verify(expression):
    prefix = "async " if "async for" in expression else ""
    generator, ir = compile_source(
        f"{prefix}def make(values):\n    return {expression}\n"
    )
    assert any("lambda" in fn["name"] for fn in ir["functions"])
    assert not any("genexpr_" in fn["name"] for fn in ir["functions"])
    assert generator.comprehension_bindings == {}


@pytest.mark.usefixtures("host_ir_verifier")
def test_async_materialized_super_retains_method_frame():
    generator, ir = compile_source(
        "class Subject:\n"
        "    async def method(receiver, values):\n"
        "        return [super() async for item in values]\n"
    )
    ops = super_consumer_ops(generator)
    # The comprehension runs in the method's own stateful frame, which
    # publishes nothing across its awaits.
    stateful_entry(ops)
    assert not any("genexpr_" in fn["name"] for fn in ir["functions"])


def test_projection_mask_restores_only_its_source_names():
    from molt.frontend.lowering.local_bindings import _mask_binding_projection

    projection = {"target": "outer", "unrelated": "before"}
    restore = _mask_binding_projection(projection, {"target", "new_target"})
    assert projection == {"unrelated": "before"}
    projection.update(target="inner", new_target="inner", unrelated="after")
    restore()
    assert projection == {"target": "outer", "unrelated": "after"}


@pytest.mark.parametrize("outer_super", [False, True])
@pytest.mark.usefixtures("host_ir_verifier")
def test_class_name_target_does_not_replace_frame_cell(outer_super):
    prefix = "        before = super()\n" if outer_super else ""
    _, ir = compile_source(
        "class Subject:\n"
        "    def method(receiver):\n"
        + prefix
        + "        return [super() for __class__ in (int,)]\n"
    )
    assert not any("genexpr_" in fn["name"] for fn in ir["functions"])


@pytest.mark.usefixtures("host_ir_verifier")
def test_argument_replacement_and_deletion_write_only_the_home():
    _, ir = compile_source(
        "def frame(receiver, replacement):\n"
        "    receiver = replacement\n"
        "    del receiver\n"
        "    return super()\n"
    )
    from tests.test_frontend_builtin_call_lowering import _local_reads

    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "py.__main__.frame")
    assert ops[0]["kind"] == "trace_enter_slot"
    parameter, replacement = [
        op for op in ops if op["kind"] == "frame_home_store" and op["value"] == 0
    ]
    (clear,) = [
        op for op in ops if op["kind"] == "frame_home_clear" and op["value"] == 0
    ]
    assert (
        ops.index(parameter)
        < ops.index(replacement)
        < ops.index(clear)
        < ops.index(_super_call(ops))
    )
    assert parameter["args"] == ["receiver"]
    assert replacement["args"][0] in _local_reads(ops, "replacement")
    assert not any(op["kind"] in {"delete_var", "del_boundary"} for op in ops)


@pytest.mark.usefixtures("host_ir_verifier")
def test_captured_argument_publishes_the_real_mutable_cell_and_class_cell():
    generator, _ = compile_source(
        "class Subject:\n"
        "    def method(receiver, replacement):\n"
        "        capture = lambda: receiver\n"
        "        receiver = replacement\n"
        "        return super(), capture\n"
    )
    ops = super_consumer_ops(generator)
    synchronous_entry(ops)
    # Code slot 0's home holds the receiver's real cell, whose contents
    # super() reads; the frame reaches the cell through the home's view.
    (home,) = home_stores(ops, 0, "FRAME_HOME_CELL")
    cell = ops[home].result
    cell_producer = next(op for op in ops if op.result == ops[home].args[0])
    assert cell.type_hint == "cell"
    assert cell_producer.kind == "CALL"
    assert cell_producer.args[0] == "molt_cell_new"
    assert len(cell_producer.args) == 2
    (constructor,) = [
        op for op in ops if op.kind == "FUNC_NEW_CLOSURE" and "lambda" in op.args[0]
    ]
    captures = next(op for op in ops if op.result == constructor.args[2])
    assert captures.kind == "TUPLE_NEW" and captures.args == [cell]
    lambda_ops = generator.funcs_map[constructor.args[0]]["ops"]
    (read,) = runtime_calls(lambda_ops, "molt_cell_get")
    loaded_cell = next(op for op in lambda_ops if op.result == lambda_ops[read].args[1])
    cell_read = closure_cell_read(loaded_cell)
    assert cell_read is not None and cell_read[0].name == "__molt_closure__"
    slot = next(op for op in lambda_ops if op.result == cell_read[1])
    assert slot.kind == "CONST" and slot.args == [0]
    writes = [
        ops[index]
        for index in runtime_calls(ops, "molt_cell_set")
        if ops[index].args[1] == cell
    ]
    assert writes
    # The replacement parameter's value, read through its own home's view.
    (replacement_home,) = home_stores(ops, 1)
    assert storage_owner(ops, ops[replacement_home].args[0])[-1] == "replacement"
    # A source read is an independent captured value, not the entry store's
    # SSA result. It must read this parameter's live local or canonical home.
    assert any(
        storage_owner(ops, write.args[2])
        in {("local", "replacement"), ("frame-home", 1)}
        for write in writes
    )
    assert all(not write.args[2].borrows_binding for write in writes)
    # __class__ lives in its free slot's home as the closure tuple's cell, not
    # molt_cell_get(cell)'s current class object. Subsequent cell replacement
    # must remain visible.
    class_home = class_cell_home(ops)
    assert class_home is not None
    class_cell = class_home.args[0]
    producer = next(op for op in ops if op.result == class_cell)
    assert class_cell.type_hint == "cell"
    producer_read = closure_cell_read(producer)
    assert producer_read is not None and producer_read[0].name == "__molt_closure__"
    assert not any(
        op.result == producer_read[0] and closure_cell_read(op) is not None
        for op in ops
    )


@pytest.mark.usefixtures("host_ir_verifier")
def test_class_namespace_prefix_suffix_and_both_exits_use_correct_frame_owner():
    generator, _ = compile_source(
        "class Subject:\n"
        "    def method(receiver, meta):\n"
        "        try:\n"
        "            class Inner(metaclass=meta):\n"
        "                marker = 1\n"
        "                def witness(self):\n"
        "                    return __class__\n"
        "        except Exception:\n"
        "            return super()\n"
        "        return super()\n"
    )
    ops = super_consumer_ops(generator)
    keys = {op.result.name: op.args[0] for op in ops if op.kind == "CONST_STR"}
    expected = {
        "__module__",
        "__qualname__",
        "__firstlineno__",
        "marker",
        "witness",
        "__static_attributes__",
        "__classcell__",
    }
    writes = [
        (index, keys.get(op.args[1].name))
        for index, op in enumerate(ops)
        if op.kind == "STORE_INDEX"
        and len(op.args) == 3
        and isinstance(op.args[1], MoltValue)
        and keys.get(op.args[1].name) in expected
    ]
    assert {key for _, key in writes} == expected
    (enter,) = runtime_calls(ops, "molt_class_frame_enter")
    exits = runtime_calls(ops, "molt_class_frame_exit")
    cleanup_targets = set()
    for index, _ in writes:
        assert enter < index
        check = ops[index + 1]
        assert check.kind == "CHECK_EXCEPTION"
        cleanup_targets.add(check.args[0])
    assert len(cleanup_targets) == 1
    cleanup_label = cleanup_targets.pop()
    cleanup_index = next(
        index
        for index, op in enumerate(ops)
        if op.kind == "LABEL" and op.args[0] == cleanup_label
    )
    normal_exit = next(
        index for index in exits if writes[-1][0] < index < cleanup_index
    )
    exceptional_exit = next(index for index in exits if index > cleanup_index)
    assert ops[normal_exit + 1].kind == "JUMP"
    assert ops[exceptional_exit + 1].kind == "JUMP"
    assert ops[normal_exit + 1].args != ops[exceptional_exit + 1].args
    # The exit names the class body's own code: it pops only that frame.
    body_code = ops[enter].args[1]
    assert all(ops[index].args[1:] == [body_code] for index in exits)
    # An inline class body is a separate frame. Popping it exposes the method's
    # frame again, which publishes nothing: its argument zero is its home.
    synchronous_entry(ops)
    assert all(index > normal_exit for index in builtin_calls(ops))


@pytest.mark.parametrize(
    ("prefix", "body", "required_boundaries"),
    [
        ("", "yield receiver\nreturn super()", {"STATE_LABEL"}),
        ("async ", "await values\nreturn super()", {"STATE_LABEL", "STATE_TRANSITION"}),
    ],
)
@pytest.mark.usefixtures("host_ir_verifier")
def test_no_resume_entry_republishes_a_frame_context(
    prefix: str, body: str, required_boundaries: set[str]
) -> None:
    source = f"class Subject:\n    {prefix}def method(receiver, values):\n" + "".join(
        f"        {line}\n" for line in body.splitlines()
    )
    generator, _ = compile_source(source)
    ops = super_consumer_ops(generator)
    stateful_entry(ops)
    assert {op.kind for op in ops} >= required_boundaries


@pytest.mark.parametrize("send_first", [False, True])
@pytest.mark.parametrize("bound", [False, True])
@pytest.mark.usefixtures("host_ir_verifier")
def test_channel_names_retain_live_calls_without_implicit_suspension(send_first, bound):
    body = "molt_chan_recv(values)\nreturn super()"
    if send_first:
        body = "molt_chan_send(values, receiver)\n" + body
    source = "class Subject:\n    async def method(receiver, values):\n" + "".join(
        f"        {line}\n" for line in body.splitlines()
    )
    if bound:
        source = (
            "from _intrinsics import require_intrinsic\n"
            "molt_chan_send = require_intrinsic('molt_chan_send', globals())\n"
            "molt_chan_recv = require_intrinsic('molt_chan_recv', globals())\n"
        ) + source
    generator, ir = compile_source(source)
    ((function_name, function),) = [
        (name, function)
        for name, function in generator.funcs_map.items()
        if builtin_calls(function["ops"], "molt_chan_recv")
    ]
    ops = function["ops"]
    serialized_ops = next(
        function["ops"]
        for function in ir["functions"]
        if function["name"] == function_name
    )
    plan = function["stateful_frame_plan"]
    expected_arguments = [
        ("molt_chan_recv", ("values",)),
    ]
    if send_first:
        expected_arguments.insert(0, ("molt_chan_send", ("values", "receiver")))
    source_slots = {
        "receiver": plan.async_locals_base,
        "values": plan.async_locals_base + 8,
    }
    calls = []
    for name, arguments in expected_arguments:
        (index,) = builtin_calls(ops, name)
        calls.append(index)
        call = ops[index]
        assert call.kind == "CALL_FUNC" and len(call.args) == len(arguments) + 1
        callee = next(op for op in ops[:index] if op.result == call.args[0])
        assert callee.kind == "MODULE_GET_GLOBAL"
        assert any(
            op["kind"] == "call_func"
            and op["args"] == [value.name for value in call.args]
            and op.get("out") == call.result.name
            for op in serialized_ops
        )
        for value, source_name in zip(call.args[1:], arguments, strict=True):
            assert storage_owner(ops, value) == (
                "task",
                "self",
                source_slots[source_name],
            )
    stateful_entry(ops)
    assert calls == sorted(calls)
    assert not any(
        op.kind
        in {"STATE_LABEL", "STATE_TRANSITION", "CHAN_SEND_YIELD", "CHAN_RECV_YIELD"}
        for op in ops
    )


AnnotationCase = Literal[
    "alias", "bound", "constraints", "default", "function", "variable"
]


def annotation_evaluator_tree(
    generator: SimpleTIRGenerator, kind: AnnotationCase, *, in_class: bool
) -> ast.Module:
    source = {
        "alias": "type Alias = super()",
        "bound": "def function[T: super()](): pass",
        "constraints": "def function[T: (super(), int)](): pass",
        "default": "def function[T](): pass",
        "function": "def function(value: super()): pass",
        "variable": "value: super()",
    }[kind]
    if in_class:
        source = "class Owner:\n    " + source
    tree = generator.prepare_source(source)
    if kind == "default":
        owner = tree.body[0]
        if in_class:
            assert isinstance(owner, ast.ClassDef)
            owner = owner.body[0]
        assert isinstance(owner, ast.FunctionDef)
        parameter = owner.type_params[0]
        assert isinstance(parameter, ast.TypeVar)
        # The host's 3.12 AST has no declared default_value field.
        setattr(parameter, "default_value", ast.parse("super()", mode="eval").body)
    return tree


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize("in_class", [False, True])
@pytest.mark.parametrize("kind", get_args(AnnotationCase))
@pytest.mark.usefixtures("host_ir_verifier")
def test_annotation_evaluator_publishes_versioned_argument_and_real_class_cell(
    target, in_class, kind
):
    if kind in {"function", "variable"} and target < (3, 14):
        pytest.skip("ordinary annotations use eager evaluation before Python 3.14")
    if kind == "default" and target < (3, 13):
        pytest.skip("type parameter defaults require Python 3.13")
    generator = SimpleTIRGenerator(target_python=target)
    tree = annotation_evaluator_tree(generator, kind, in_class=in_class)
    generator.visit(tree)
    ir = generator.to_json()
    verification = verify_frontend_tir(ir)
    assert verification.ok, verification.errors
    evaluators = [
        (name, fn["ops"])
        for name, fn in generator.funcs_map.items()
        if "__annotate__" in name
    ]
    assert len(evaluators) == 1
    name, ops = evaluators[0]
    entry = synchronous_entry(ops)
    definitions = {op.result.name: op for op in ops}
    # The hidden `.format` is the evaluator's first code slot on every target,
    # so no source name collides with it. PEP 649/749 makes it a Python
    # argument (published as `format`); before 3.14 it is Molt's transport and
    # the code declares no parameter, so super() finds no argument zero.
    (store,) = home_stores(ops, 0)
    assert ops[store].args[0].name == ".format"
    assert code_argcount(generator, name) == (1 if target >= (3, 14) else 0)
    # Frame entry and the format binding precede the body's super(): a frame
    # read (molt_super_from_frame) or, at module level, the name lookup. A
    # value evaluator (alias, bound, constraints, default) builds no dict.
    body_start = next(
        index
        for index, op in enumerate(ops)
        if (op.kind == "CALL" and op.args == ["molt_super_from_frame"])
        or (op.kind == "CONST_STR" and op.args == ["super"])
    )
    assert entry < store < body_start
    class_home = class_cell_home(ops)
    if not in_class:
        assert class_home is None
        return
    # The evaluator's `__class__` home holds the exact cell delivered to class
    # creation, not a namespace value, receiver, transport tuple, or loaded
    # class object.
    assert class_home is not None
    class_cell_load = definitions[class_home.args[0].name]
    class_cell_read = closure_cell_read(class_cell_load)
    assert class_cell_read is not None
    assert class_cell_read[0].name == "__molt_closure__"
    capture_index = definitions[class_cell_read[1].name].args[0]
    main_ops = generator.funcs_map["molt_main"]["ops"]
    main_definitions = {op.result.name: op for op in main_ops}
    constructor = next(
        op for op in main_ops if op.kind == "FUNC_NEW_CLOSURE" and op.args[0] == name
    )
    captures = main_definitions[constructor.args[2].name]
    assert captures.kind == "TUPLE_NEW"
    transported_cell = captures.args[capture_index]

    def is_class_cell_key(value):
        producer = (
            main_definitions.get(value.name) if isinstance(value, MoltValue) else None
        )
        return (
            producer is not None
            and producer.kind == "CONST_STR"
            and producer.args == ["__classcell__"]
        )

    class_definitions = [op for op in main_ops if op.kind == "CLASS_DEF"]
    if class_definitions:
        (class_definition,) = class_definitions
        (published_cell,) = [
            class_definition.args[index + 1]
            for index, arg in enumerate(class_definition.args[:-1])
            if is_class_cell_key(arg)
        ]
    else:
        # Type-alias creation makes class construction dynamic. Follow the
        # prepared namespace from its class body to final publication.
        ((store_index, store),) = [
            (index, op)
            for index, op in enumerate(main_ops)
            if op.kind == "STORE_INDEX" and is_class_cell_key(op.args[1])
        ]
        namespace, _key, published_cell = store.args
        namespace_builders = [
            index
            for index in runtime_calls(main_ops, "molt_class_def_namespace")
            if main_ops[index].args[3] == namespace
        ]
        if namespace_builders:
            (call_index,) = namespace_builders
            assert store_index < call_index
        else:
            namespace_read = main_definitions[namespace.name]
            assert namespace_read.kind == "INDEX"
            prepared, field = namespace_read.args
            assert main_definitions[field.name].args == [0]
            (prepare_index,) = runtime_calls(main_ops, "molt_class_prepare_statement")
            (call_index,) = runtime_calls(main_ops, "molt_class_finish_statement")
            prepare = main_ops[prepare_index]
            finish = main_ops[call_index]
            assert prepare.result == prepared
            assert finish.args[1:] == [*prepare.args[1:3], prepared]
            assert prepare_index < store_index < call_index
    assert transported_cell == published_cell
    (verify_index,) = runtime_calls(main_ops, "molt_class_verify_cell")
    assert main_ops[verify_index].args[2] == published_cell
    if not class_definitions:
        assert call_index < verify_index


@pytest.mark.parametrize("kind", get_args(AnnotationCase))
def test_annotation_dependency_authority_requests_implicit_class_cell(kind):
    from molt.compiler_analysis.python_lexical_scope import PythonDependencyAuthority

    tree = annotation_evaluator_tree(SimpleTIRGenerator(), kind, in_class=True)
    authority = PythonDependencyAuthority(
        eager_annotations=False, future_annotations=False
    )
    assert isinstance(tree.body[0], ast.ClassDef)
    assert authority.summary(tree.body[0]).class_cell_required


@pytest.mark.parametrize("scope", ["module", "closure", "class"])
@pytest.mark.parametrize("kind", ["alias", "function"])
@pytest.mark.parametrize(
    "expression", ["(format, super())", "[(format, super()) for format in (42,)]"]
)
@pytest.mark.usefixtures("host_ir_verifier")
def test_annotation_format_transport_is_not_a_source_binding(scope, kind, expression):
    definition = (
        f"type Alias = {expression}"
        if kind == "alias"
        else f"def function(value: {expression}): pass"
    )
    source = {
        "module": f"format = 42\n{definition}\n",
        # Keep the closure case a closure even if the comprehension shadows format.
        "closure": f"def factory(format):\n    def read(): return format\n    {definition}\n",
        "class": f"class Owner:\n    format = 42\n    {definition}\n",
    }[scope]
    generator, _ = compile_source(source)
    name, function = next(
        (name, fn) for name, fn in generator.funcs_map.items() if "__annotate__" in name
    )
    ops = function["ops"]
    entry = synchronous_entry(ops)
    # The evaluator's own hidden `.format` parameter binds code slot 0 at entry.
    (first_store, *_) = home_stores(ops, 0)
    parameter = ops[first_store]
    assert parameter.args[0] == MoltValue(".format", type_hint="Any")
    # Even a class-owned "format" descriptor/namespace hook is a body lookup,
    # after the frame's entry and its argument binding.
    assert all(
        index > first_store > entry
        for index in runtime_calls(ops, "molt_namespace_get")
    )
    pairs = [op for op in ops if op.kind == "TUPLE_NEW" and len(op.args) == 2]
    assert pairs
    assert all(
        op.args[0].name not in {".format", parameter.result.name} for op in pairs
    )


@pytest.mark.usefixtures("host_ir_verifier")
def test_source_argument_named_like_closure_transport_keeps_its_binding():
    generator, _ = compile_source(
        "class Owner:\n    def method(__molt_closure__):\n        return super()\n"
    )
    ops = super_consumer_ops(generator)
    synchronous_entry(ops)
    # Code slot 0 binds the source argument, never the closure transport.
    parameter = ops[home_stores(ops, 0)[0]]
    assert parameter.args[0].name != "__molt_closure__"
    class_home = class_cell_home(ops)
    assert class_home is not None and parameter.args[0] != class_home.args[0]


def test_explicit_evaluator_argument_identity_resets_and_restores():
    generator = SimpleTIRGenerator()
    argument = MoltValue("format", type_hint="int")
    slots = CodeSlotDeclaration(("format",), ("format",), (), ())
    generator.start_function(
        "evaluator", params=["format"], python_first_arg=argument, code_slots=slots
    )
    saved = generator._capture_function_state()
    generator.start_function("other", params=["format"], code_slots=slots)
    assert generator.current_python_first_arg is None
    generator._restore_function_state(saved)
    assert generator.current_python_first_arg is argument
    assert generator._load_python_first_arg() is argument


@pytest.mark.parametrize(
    "source", ["def function(value: int): pass", "type Alias = int"]
)
@pytest.mark.usefixtures("host_ir_verifier")
def test_evaluator_format_validation_uses_generic_comparison_and_exact_false(source):
    generator, ir = compile_source(source)
    name, function = next(
        (name, fn) for name, fn in generator.funcs_map.items() if "__annotate__" in name
    )
    ops = function["ops"]
    entry = synchronous_entry(ops)
    # The guard reads the evaluator's `format` binding: code slot 0's view.
    argument = ops[home_stores(ops, 0)[0]].result
    comparisons = [
        (index, op)
        for index, op in enumerate(ops)
        if op.kind == "GT" and op.args[0] == argument
    ]
    assert len(comparisons) == 1
    index, comparison = comparisons[0]
    assert argument.type_hint == comparison.result.type_hint == "Any"
    assert entry < index
    limit = next(op for op in ops if op.result == comparison.args[1])
    assert limit.kind == "CONST" and limit.args == [2]
    identities = [
        op for op in ops if op.kind == "IS" and op.args[0] == comparison.result
    ]
    assert len(identities) == 1
    false_value = next(op for op in ops if op.result == identities[0].args[1])
    assert false_value.kind == "CONST_BOOL" and false_value.args == [False]
    branch = next(op for op in ops if op.kind == "IF")
    assert branch.args == [identities[0].result]
    assert ops[index + 1].kind == "CHECK_EXCEPTION"
    assert not any(op.kind == "BOOL" and op.args == [comparison.result] for op in ops)
    assert not any(op.kind in {"EQ", "NE"} and argument in op.args for op in ops)
    serialized = next(fn for fn in ir["functions"] if fn["name"] == name)
    guards = [
        op
        for op in serialized["ops"]
        if op["kind"] == "gt" and op.get("out") == comparison.result.name
    ]
    assert len(guards) == 1
    assert "type_hint" not in guards[0]


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize(
    "source",
    [
        "def outer(value):\n    return lambda: value\n",
        "def outer(value):\n    def inner():\n        return value\n    return inner\n",
        "class Base:\n    def method(self):\n        return 1\n"
        "class Derived(Base):\n    def method(self):\n        return super().method()\n",
        "def outer(value):\n    def inner():\n        yield value\n    return inner\n",
        "def outer(value):\n    async def inner():\n        return value\n    return inner\n",
    ],
)
@pytest.mark.usefixtures("host_ir_verifier")
def test_compiled_code_slot_publishes_complete_function_metadata(source, target):
    # Publication caches the runtime plan from the code object's final lexical
    # layout and execution flags. A free-only closure exposes an early publish:
    # its provisional co_varnames has no slots, but its final co_freevars does.
    generator, _ = compile_source(source, target)
    checked = 0
    for function in generator.funcs_map.values():
        ops = function["ops"]
        for position, op in enumerate(ops):
            if op.kind != "CODE_SLOT_SET":
                continue
            metadata = [
                index
                for index, candidate in enumerate(ops)
                if candidate.kind == "FUNCTION_INIT_COMPILED"
                and candidate.result == op.args[0]
            ]
            if metadata:
                assert len(metadata) == 1
                assert metadata[0] < position
                checked += 1
    assert checked >= 2


@pytest.mark.parametrize("target", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize(
    "source",
    [
        "def probe():\n    yield 1\n",
        "def probe():\n    yield 1\n    return 2\n",
        "probe = lambda: (yield 1)\n",
        "probe = (value for value in (1, 2))\n",
        "async def probe():\n    yield 1\n",
        "class Owner:\n    def probe(self):\n        yield 1\n",
        "class Owner:\n    async def probe(self):\n        yield 1\n",
    ],
)
@pytest.mark.usefixtures("host_ir_verifier")
def test_stateful_completion_is_owned_by_the_runtime(source, target):
    from molt.frontend._types import (
        GEN_CONTROL_SIZE,
        GEN_RESUME_RETURNED,
        GEN_SEND_OFFSET,
        GEN_THROW_OFFSET,
        GEN_YIELD_FROM_OFFSET,
    )

    # Generated code never writes the runtime's frame state: it touches only
    # the control region's edge slots and reports completion through its
    # resume label at each normal return, which the runtime turns into its one
    # terminal transition (that clears or retires the activation's bindings).
    generator, _ = compile_source(source, target)
    plans = {
        name: function["stateful_frame_plan"]
        for name, function in generator.funcs_map.items()
        if "stateful_frame_plan" in function
    }
    assert plans
    edges = {GEN_SEND_OFFSET, GEN_THROW_OFFSET, GEN_YIELD_FROM_OFFSET}
    for name, function in generator.funcs_map.items():
        ops = function["ops"]
        for op in ops:
            if op.kind in {"STORE_CLOSURE", "LOAD_CLOSURE"} and isinstance(
                op.args[1], int
            ):
                offset = op.args[1]
                assert offset in edges or offset >= GEN_CONTROL_SIZE, (name, op)
        plan = plans.get(name)
        reports = plan is not None and plan.include_gen_control
        for position, op in enumerate(ops):
            if op.kind != "ret":
                continue
            previous = [
                candidate
                for candidate in ops[:position]
                if candidate.kind != "TRACE_EXIT"
            ][-1]
            completion = previous.kind == "STATE_SET" and previous.args == [
                GEN_RESUME_RETURNED
            ]
            assert completion == reports, (name, position, previous)
