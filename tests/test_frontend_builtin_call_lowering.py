from __future__ import annotations

from molt.compiler_analysis.python_function_kind import FunctionKind
from molt.frontend.lowering.op_kinds_generated import WireOpKind
from molt.compiler_analysis.python_source_keys import python_node_source_key

from tests.source_declaration_support import module_function


from molt.compiler_analysis.native_support_slice import ModuleBodySelection

import ast
import builtins
import shutil
import sys
from types import CodeType
from collections.abc import Sequence
from pathlib import Path
from textwrap import indent

import pytest

from tests.compiled_declaration_support import Declaration, compiled_declaration
from tests.namespace_summary_test_support import rust_own_namespace_writes

from tests.process_guard_common import run_guarded_test_process

from molt.builtin_callables import BUILTIN_FUNC_SPECS
from molt.compiler_analysis.python_identity_catalog_generated import (
    BUILTIN_NAMES_BY_IDENTITY,
)
from molt.compiler_analysis.python_identity_catalog_generated import PythonIdentity
from molt._wasm_abi_generated import wasm_runtime_callable_arity
from molt.compat import CompatibilityError
from molt.frontend.exception_kinds_generated import BUILTIN_EXCEPTION_CODES
from molt.compiler_analysis.python_imports import ModuleExecutionKind, ModuleSourceRole
from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.frontend.class_model import (
    ClassModel,
    ConstructorRefusal,
    Field,
    InstanceLayout,
)
from molt.frontend import MoltOp, MoltValue, SimpleTIRGenerator, compile_to_tir
from molt.logical_source_paths import toolchain_logical_path
from molt.frontend._types import (
    FRAME_ENTRY_STATEFUL,
    OBJECT_CLASS,
    BoundMethodHint,
    BuiltinClass,
    ClassId,
    CodeSlotDeclaration,
    SimpleIROp,
    TypeHint,
    _builtin_func_abi_arity,
)
from tests.class_model_support import class_model, plain_method
from tests.namespace_summary_test_support import analyze_source_bindings

pytestmark = pytest.mark.usefixtures("host_syntax_facts")

# The module is the whole closed program, so no code holds a PEP 667
# frame-locals writer (HF-901) and callbacks leave its locals in SSA.
WHOLE_PROGRAM = PythonNamespacePremise((), 0, 0, ())


def _call_expr(source: str) -> ast.Call:
    node = ast.parse(source, mode="eval").body
    assert isinstance(node, ast.Call)
    return node


def _parameter_slots(*parameters: str) -> CodeSlotDeclaration:
    """The code slots of a synthetic synchronous frame binding only parameters."""
    return CodeSlotDeclaration(parameters, parameters, (), ())


def _op_field(op: SimpleIROp | MoltOp, field: str) -> object:
    if not isinstance(op, MoltOp):
        return op.get(field)
    if field == "kind":
        return op.kind.lower()
    if field == "args":
        return op.args
    if field == "out":
        return op.result.name
    if field == "s_value":
        if op.kind in {"BUILTIN_FUNC", "CONST_STR"} and op.args:
            return op.args[0]
        return None
    return None


def _value_name(value: object) -> object:
    if isinstance(value, MoltValue):
        return value.name
    return value


@pytest.mark.parametrize("target", [(3, 13), (3, 14)])
@pytest.mark.parametrize("scope", ["sync", "generator", "async"])
def test_frame_proxy_exposure_invalidates_all_local_lowering_facts(target, scope):
    prefix = "async " if scope == "async" else ""
    action = "yield" if scope == "generator" else "return"
    observed = []

    class ObserveLoad(SimpleTIRGenerator):
        def visit_Name(self, node):
            value = super().visit_Name(node)
            if node is target_read:
                observed.append(
                    (
                        value.type_hint,
                        value.exact_class,
                        self._container_elem_hint(value),
                    )
                )
            return value

    generator = ObserveLoad(target_python=target)
    tree = generator.prepare_source(
        f"{prefix}def owner(effect):\n"
        "    value = [1]\n"
        "    effect()\n"
        f"    {action} value\n"
    )
    target_read = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Name)
        and node.id == "value"
        and isinstance(node.ctx, ast.Load)
    )
    generator.visit(tree)
    if scope == "sync":
        bodies = [
            f for f in generator.to_json()["functions"] if f["name"].endswith(".owner")
        ]
        (body,) = bodies
        assert any(
            op["kind"] == "frame_home_load"
            and op["value"] == 1
            and op.get("source_line") == 4
            for op in body["ops"]
        )
    else:
        assert observed == [("Any", None, None)]


@pytest.mark.parametrize(
    "name",
    [
        "_molt_asyncgen_hooks_get",
        "_molt_getargv",
        "_molt_class_new",
        "_molt_code_new",
        "_molt_socket_new",
        "molt_process_spawn",
    ],
)
def test_retired_bootstrap_aliases_are_ordinary_unbound_names(name: str) -> None:
    generator = SimpleTIRGenerator()
    generator.visit(generator.prepare_source(f"result = {name}\n"))
    ops = next(
        fn["ops"]
        for fn in generator.to_json()["functions"]
        if fn["name"] == "molt_main"
    )
    assert any(op["kind"] == "module_get_global" for op in ops)
    assert not any(op["kind"] == "builtin_func" for op in ops)


@pytest.mark.parametrize("annotation", ["list", "tuple"])
def test_tuple_conversion_does_not_treat_annotations_as_exact(annotation: str) -> None:
    ir = compile_to_tir(f"def f(value: {annotation}):\n    return tuple(value)\n")
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "py.__main__.f")
    assert any(op["kind"] == "call_func" for op in ops)
    assert not any(op["kind"] == "tuple_from_list" for op in ops)


@pytest.mark.parametrize(
    "name",
    [
        "molt_spawn",
        "molt_cancel_token_new",
        "molt_cancel_token_clone",
        "molt_cancel_token_drop",
        "molt_cancel_token_cancel",
        "molt_future_cancel",
        "molt_future_cancel_msg",
        "molt_future_cancel_clear",
        "molt_promise_new",
        "molt_promise_set_result",
        "molt_task_register_execution",
        "molt_cancel_token_is_cancelled",
        "molt_cancel_token_set_current",
        "molt_cancel_token_get_current",
        "molt_cancelled",
        "molt_cancel_current",
        "molt_block_on",
        "molt_asyncgen_shutdown",
        "molt_async_sleep",
        "molt_thread_submit",
        "molt_chan_new",
        "molt_chan_send",
        "molt_chan_recv",
        "molt_chan_drop",
    ],
)
def test_runtime_spelling_does_not_override_python_call_binding(name: str) -> None:
    generator = SimpleTIRGenerator()
    generator.visit(
        generator.prepare_source(
            f"def {name}(**kwargs):\n    return kwargs\n"
            f"result = {name}(python_argument=42)\n"
        )
    )
    ops = generator.to_json()["functions"]
    main = next(fn["ops"] for fn in ops if fn["name"] == "molt_main")
    definitions = {op["out"]: op for op in main if "out" in op}
    published = {
        definitions[op["args"][1]]["s_value"]: op["args"][2]
        for op in main
        if op["kind"] == "module_set_attr"
    }
    call = definitions[published["result"]]
    # A keyword CALL of the user's def (HF-670): Python binding, never the
    # runtime spelling's own lowering.
    assert call["kind"] == "call_keywords"
    callee = definitions[call["args"][0]]
    if callee["kind"] == "module_get_global":
        assert definitions[callee["args"][1]]["s_value"] == name
    else:
        assert call["args"][0] == published[name]
    assert call["keyword_names"] == ["python_argument"]
    assert definitions[call["args"][1]]["value"] == 42
    assert not any(
        op["kind"]
        in {
            "chan_send_yield",
            "chan_recv_yield",
            "spawn",
            "call_async",
            "cancel_current",
        }
        for op in main
    )


@pytest.mark.parametrize(
    "expression", ["molt_chan_send(channel, value)", "molt_chan_recv(channel)"]
)
def test_channel_spelling_does_not_create_a_suspension_point(expression: str) -> None:
    from molt.frontend._types import GEN_CONTROL_SIZE
    from molt.frontend.sema.funcmeta import stateful_function_frame_plan
    from molt.compiler_analysis.python_function_kind import FunctionKind

    generator = SimpleTIRGenerator()
    plan = stateful_function_frame_plan(
        kind=FunctionKind.ASYNC,
        poll_symbol="channel_spelling_poll",
        param_count=0,
        has_closure=False,
        gen_control_size=GEN_CONTROL_SIZE,
    )
    generator.start_function(
        plan.poll_symbol,
        params=["self"],
        compiler_params={"self"},
        stateful_frame_plan=plan,
    )
    call = ast.parse(expression, mode="eval").body
    assert not generator._expr_may_yield(call)
    awaited = ast.parse(f"await {expression}", mode="eval").body
    assert generator._expr_may_yield(awaited)


@pytest.mark.parametrize(
    "name",
    [
        "list",
        "tuple",
        "dict",
        "set",
        "frozenset",
        "float",
        "complex",
        "int",
        "pow",
        "round",
        "bytes",
        "bytearray",
        "memoryview",
        "str",
        "bool",
        "len",
        "map",
        "zip",
        "sorted",
        "min",
        "max",
        "any",
        "all",
        "sum",
    ],
)
@pytest.mark.parametrize("expansion", ["*values", "**values"])
def test_builtin_expansion_uses_shared_call_assembly(name: str, expansion: str) -> None:
    ir = compile_to_tir(f"def f(values):\n    return {name}({expansion})\n")
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "py.__main__.f")
    expansion_kind = (
        "callargs_expand_kwstar"
        if expansion.startswith("**")
        else "callargs_expand_star"
    )
    assert sum(op["kind"] == expansion_kind for op in ops) == 1
    assert any(
        op["kind"] in {"call_bind", "call_indirect", "call_keywords"} for op in ops
    )


@pytest.mark.parametrize(
    "expression",
    [
        "memoryview()",
        "memoryview(value, value)",
        "memoryview(object=value)",
        "memoryview(value, object=effect())",
        "memoryview(obj=value)",
        "memoryview(object=value, extra=effect())",
    ],
)
@pytest.mark.parametrize("binding", ["bare", "imported", "aliased"])
def test_memoryview_argument_contract_reaches_runtime(
    expression: str, binding: str
) -> None:
    callee = "view" if binding == "aliased" else "memoryview"
    prefix = (
        "" if binding == "bare" else f"from builtins import memoryview as {callee}\n"
    )
    ir = compile_to_tir(
        prefix
        + f"def f(value, effect):\n    return {expression.replace('memoryview', callee)}\n"
    )
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "py.__main__.f")
    # Positional CALL_FUNC dispatches type objects through call_type_via_bind;
    # keywords use CALL_BIND. Both preserve the actual class constructor.
    assert any(
        op["kind"] in {"call_func", "call_bind", "call_indirect", "call_keywords"}
        for op in ops
    )
    assert not any(op["kind"] in {"memoryview_new", "builtin_type"} for op in ops)
    targets = _module_attr_accesses(ops, "module_get_global", callee)
    assert targets
    assert any(
        op["kind"] in {"call_func", "call_bind", "call_indirect", "call_keywords"}
        and op["args"][0] in targets
        for op in ops
    )
    # Explicit keyword expressions remain executable even when the binder will
    # reject the call. The differential fixture verifies their observable order.
    if "effect()" in expression:
        assert (
            sum(
                op["kind"]
                in {"call_func", "call_bind", "call_indirect", "call_keywords"}
                for op in ops
            )
            >= 2
        )


@pytest.mark.parametrize(
    "expression,name",
    [
        ("pow()", "pow"),
        ("pow(value)", "pow"),
        ("pow(value, value, value, effect())", "pow"),
        ("pow(base=value, exp=effect())", "pow"),
        ("round()", "round"),
        ("round(value, value, effect())", "round"),
        ("round(number=value, ndigits=effect())", "round"),
    ],
)
def test_numeric_builtin_signature_errors_reach_the_actual_callable(expression, name):
    ir = compile_to_tir(f"def f(value, effect):\n    return {expression}\n")
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "py.__main__.f")
    targets = _module_attr_accesses(ops, "module_get_global", name)
    assert targets
    assert any(
        op["kind"] in {"call_func", "call_bind", "call_indirect", "call_keywords"}
        and op["args"][0] in targets
        for op in ops
    )
    assert not any(
        op["kind"] in {"pow", "pow_mod", "round", "builtin_func"} for op in ops
    )
    if "effect()" in expression:
        _positional_call(ops, _local_reads(ops, "effect"), 0, parameters=("effect",))


def test_frontend_builtin_func_specs_are_wasm_manifest_backed() -> None:
    for func_id, spec in BUILTIN_FUNC_SPECS.items():
        assert hasattr(builtins, func_id), func_id
        manifest_arity = wasm_runtime_callable_arity(spec.runtime)
        assert manifest_arity is not None, func_id
        assert _builtin_func_abi_arity(spec) == manifest_arity


@pytest.mark.parametrize("target_python", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize("chunked", [False, True])
@pytest.mark.parametrize("module_name", ["globals_callable", "imported_globals"])
def test_globals_callable_uses_canonical_builtin_without_local_wrappers(
    target_python: tuple[int, int], chunked: bool, module_name: str
) -> None:
    generator = SimpleTIRGenerator(
        module_name=module_name,
        known_modules={"builtins", "inspect", "types", "globals_callable_support"},
        target_python=target_python,
        module_chunking=chunked,
        module_chunk_max_ops=1,
    )
    source = (
        Path(__file__).parent / "differential/basic/globals_callable.py"
    ).read_text(encoding="utf-8")
    generator.visit(generator.prepare_source(source))
    functions = generator.to_json()["functions"]
    assert not any("__molt_globals_builtin__" in fn["name"] for fn in functions)
    # Acquiring a first-class builtin follows live namespace resolution. Its
    # runtime-owned callable supplies caller-frame semantics; no local wrapper
    # or unguarded builtin identity may be manufactured by source spelling.
    assert any(
        _module_attr_accesses(fn["ops"], "module_get_global", "globals")
        for fn in functions
    )
    if chunked:
        assert len(generator.module_chunk_symbols) > 1
    for function in functions:
        constants = {
            op["out"]: op.get("s_value")
            for op in function["ops"]
            if op["kind"] == "const_str" and "out" in op
        }
        assert not any(
            op["kind"] == "module_cache_get"
            and constants.get(op["args"][0]) == module_name
            for op in function["ops"]
        ), "lexical globals must not reacquire their owner through sys.modules"


def test_code_names_match_cpython_without_losing_function_qualnames() -> None:
    source = """
def outer():
    def inner():
        return 1
    def generator():
        yield 1
    async def coroutine():
        return 1
    async def async_generator():
        yield 1
    return lambda value: value
"""
    expected = {}
    pending = [compile(source, "<names>", "exec")]
    while pending:
        code = pending.pop()
        expected[code.co_name] = code.co_qualname
        pending.extend(value for value in code.co_consts if isinstance(value, CodeType))

    ir = compile_to_tir(source)
    actual_names = []
    actual_functions = {}
    for function in ir["functions"]:
        ops = function["ops"]
        producers = {op["out"]: op for op in ops if "out" in op}
        for op in ops:
            if op["kind"] == "namespace_code_compiled":
                declaration = compiled_declaration(
                    bytes(producers[op["args"][0]]["bytes"])
                )
                actual_names.append(declaration.name)
                assert declaration.module_scope
            elif op["kind"] == "function_init_compiled":
                declaration = compiled_declaration(
                    bytes(producers[op["args"][4]]["bytes"])
                )
                actual_names.append(declaration.name)
                actual_functions[declaration.name] = declaration.qualname
    assert sorted(actual_names) == sorted(expected)
    assert actual_functions == {
        name: qualname for name, qualname in expected.items() if name != "<module>"
    }


def test_code_slots_split_lexical_module_bootstrap_from_active_globals() -> None:
    ir = compile_to_tir("def target():\n    return globals()\n")
    main_ops = next(
        function["ops"]
        for function in ir["functions"]
        if function["name"] == "molt_main"
    )
    producers = {op.get("out"): op for op in main_ops if isinstance(op.get("out"), str)}
    slots = [op for op in main_ops if op["kind"] == "code_slot_set"]

    assert slots
    assert [producers[slot["args"][0]]["kind"] for slot in slots] == [
        "namespace_code_compiled",
        "function_init_compiled",
    ]
    globals_ops = [producers[slot["args"][1]] for slot in slots]
    lexical_globals = [
        op
        for op in globals_ops
        if op["kind"] == "module_get_attr"
        and producers[op["args"][1]].get("s_value") == "__dict__"
    ]
    active_globals = [
        op
        for op in globals_ops
        if op["kind"] == "call" and op.get("s_value") == "molt_globals_builtin"
    ]

    assert len(lexical_globals) == 1
    assert active_globals
    trace_enter = next(
        index for index, op in enumerate(main_ops) if op["kind"] == "trace_enter_slot"
    )
    lexical_slot = next(
        slot for slot in slots if producers[slot["args"][1]] in lexical_globals
    )
    assert main_ops.index(lexical_slot) < trace_enter
    assert all(
        main_ops.index(slot) > trace_enter
        for slot in slots
        if producers[slot["args"][1]] in active_globals
    )

    target_ops = next(
        function["ops"]
        for function in ir["functions"]
        if function["name"] == "py.__main__.target"
    )
    _positional_call(
        target_ops, _module_attr_accesses(target_ops, "module_get_global", "globals"), 0
    )


@pytest.mark.parametrize("target_python", [(3, 12), (3, 13), (3, 14)])
@pytest.mark.parametrize("chunked", [False, True])
def test_module_annotation_callables_follow_frame_and_import_metadata(
    target_python: tuple[int, int], chunked: bool
) -> None:
    gen = SimpleTIRGenerator(
        module_name="annotated_module",
        known_modules={"builtins", "importlib", "importlib.machinery"},
        target_python=target_python,
        module_chunking=chunked,
        module_chunk_max_ops=1,
    )
    gen.visit(gen.prepare_source('"module doc"\nvalue: int = 1\n'))
    ops = gen.funcs_map["molt_main"]["ops"]
    strings = {op.result.name: op.args[0] for op in ops if op.kind == "CONST_STR"}
    enter = next(index for index, op in enumerate(ops) if op.kind == "TRACE_ENTER_SLOT")
    publication = next(
        index
        for index, op in enumerate(ops)
        if op.metadata and op.metadata.get("source_module_publication_boundary")
    )
    metadata_stores = {
        strings.get(op.args[1].name): index
        for index, op in enumerate(ops)
        if op.kind == "MODULE_SET_ATTR"
    }
    (spec_admission,) = [
        index
        for index, op in enumerate(ops)
        if op.kind == "CALL" and op.args[0] == "molt_module_initialization_spec"
    ]
    assert enter < spec_admission < publication
    assert ops[spec_admission].args[1] == gen.module_obj
    assert "__spec__" not in metadata_stores
    assert metadata_stores["__doc__"] > publication
    annotation_functions = [
        index
        for index, op in enumerate(ops)
        if op.kind in {"FUNC_NEW", "FUNC_NEW_CLOSURE"} and "__annotate__" in op.args[0]
    ]
    assert bool(annotation_functions) == (target_python >= (3, 14))
    assert all(index > publication for index in annotation_functions)
    assert not any(op.kind in {"FUNC_NEW", "FUNC_NEW_CLOSURE"} for op in ops[:enter])


def test_function_module_binding_reads_use_active_global_lookup() -> None:
    ir = compile_to_tir(
        "def target():\n    return 1\n\ndef probe():\n    return target\n"
    )
    ops = next(
        function["ops"]
        for function in ir["functions"]
        if function["name"] == "py.__main__.probe"
    )

    assert _module_attr_accesses(ops, "module_get_global", "target")
    assert not _module_attr_accesses(ops, "module_get_attr", "target")


@pytest.mark.parametrize("consumer", ["captured", "captured()", "captured.marker"])
@pytest.mark.parametrize(
    "scope", ["local", "nonlocal", "async", "generator", "comprehension", "class"]
)
def test_invalidated_lexical_binding_preserves_storage_owner(
    consumer: str, scope: str
) -> None:
    if scope == "comprehension":
        source = (
            "def owner(effect):\n"
            f"    return [(effect(lambda: captured), {consumer})[1] for captured in [[1]]]\n"
        )
    elif scope == "class":
        source = (
            "def owner(captured, effect):\n"
            "    captured = [1]\n"
            "    class Namespace:\n"
            "        effect(lambda: captured)\n"
            f"        result = {consumer}\n"
            "    return Namespace.result\n"
        )
    elif scope == "nonlocal":
        source = (
            "def outer(captured):\n"
            "    captured = [1]\n"
            "    def owner(effect):\n"
            "        nonlocal captured\n"
            "        effect()\n"
            f"        return {consumer}\n"
            "    return owner\n"
        )
    else:
        prefix = "async " if scope == "async" else ""
        action = "yield" if scope == "generator" else "return"
        source = (
            f"{prefix}def owner(captured, effect):\n"
            "    captured = [1]\n"
            "    def read():\n"
            "        return captured\n"
            "    effect(read)\n"
            f"    {action} {consumer}\n"
        )

    def code_objects(code: CodeType):
        yield code
        for constant in code.co_consts:
            if isinstance(constant, CodeType):
                yield from code_objects(constant)

    # CPython independently establishes lexical custody; an arbitrary callback
    # can change the cell's value, never redirect its load to the module dict.
    owner = next(
        code
        for code in code_objects(compile(source, "<binding>", "exec"))
        if code.co_name == "owner"
    )
    assert any(
        "captured" in code.co_cellvars + code.co_freevars
        for code in code_objects(owner)
    )
    observed_loads = []

    class ObserveLoad(SimpleTIRGenerator):
        def visit_Name(self, node: ast.Name):
            value = super().visit_Name(node)
            if node is target_read:
                assert isinstance(value, MoltValue)
                observed_loads.append(
                    (
                        value.type_hint,
                        value.exact_class,
                        self._container_elem_hint(value),
                    )
                )
            return value

    gen = ObserveLoad()
    tree = gen.prepare_source(source)
    reads = [
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.Name)
        and isinstance(node.ctx, ast.Load)
        and node.id == "captured"
    ]
    target_read = max(reads, key=lambda n: (n.lineno, n.col_offset))
    fact = analyze_source_bindings(source).expression_fact(target_read)
    assert fact is not None and fact.binding_invalidated
    assert fact.name_lookup == ("class_lexical" if scope == "class" else "lexical")
    gen.visit(tree)
    assert observed_loads == [("Any", None, None)]
    for function in gen.to_json()["functions"]:
        assert not _module_attr_accesses(
            function["ops"], "module_get_global", "captured"
        )


def test_lexical_name_shadows_module_name_specialization() -> None:
    source = "def owner(__name__):\n    return __name__\n"
    namespace = {}
    exec(source, namespace)
    assert namespace["owner"]("local-name") == "local-name"
    ops = next(
        fn["ops"]
        for fn in compile_to_tir(source)["functions"]
        if fn["name"].endswith(".owner")
    )
    reads = _local_reads(ops, "__name__")
    assert any(op["kind"] == "ret" and op["args"][0] in reads for op in ops)
    assert not _module_attr_accesses(ops, "module_get_global", "__name__")


def test_active_global_read_does_not_inherit_lexical_module_type() -> None:
    generator = SimpleTIRGenerator(module_name="namespace_probe")
    generator.current_func_name = "py.namespace_probe.function"
    generator._module_attr_type_hints["marker"] = "int"
    value = generator._emit_module_attr_get("marker")
    assert value.type_hint == "Any"
    producer = next(op for op in generator.current_ops if op.result is value)
    assert producer.kind == "MODULE_GET_GLOBAL"


@pytest.mark.parametrize("module_binding", [False, True])
def test_dynamic_function_hint_uses_shared_guarded_context_dispatch(
    module_binding: bool,
) -> None:
    generator = SimpleTIRGenerator()
    generator._populate_sema_state(ast.Module(body=[], type_ignores=[]))
    symbol = "py.__main__.target"
    callee = MoltValue("callee", type_hint=f"Func:{symbol}")
    generator.func_symbol_names[symbol] = "target"
    if module_binding:
        generator.globals["target"] = callee
    generator._emit_dynamic_call(_call_expr("target()"), callee)
    (call,) = (op for op in generator.current_ops if op.kind == "CALL_GUARDED")
    assert call.kind == "CALL_GUARDED"
    assert call.args == [callee]
    assert call.metadata == {"target": symbol}
    assert not any(
        op.kind in {"IS", "CALL", "INVOKE_FFI"} for op in generator.current_ops
    )


@pytest.mark.parametrize(
    "hint, expected_kind",
    [
        ("Func:target", "CALL_GUARDED"),
        (BoundMethodHint(ClassId("__main__", "Owner"), "method"), "CALL_FUNC"),
    ],
)
def test_dynamic_callable_result_does_not_inherit_lexical_return_hint(
    hint: TypeHint, expected_kind: str
) -> None:
    generator = SimpleTIRGenerator()
    generator._populate_sema_state(ast.Module(body=[], type_ignores=[]))
    generator.funcs_map["target"] = {
        "params": [],
        "ops": [],
        "param_types": [],
        "return_abi": "value",
        "return_hint": "int",
    }
    generator.classes[ClassId("__main__", "Owner")] = class_model(
        ClassId("__main__", "Owner")
    )
    callee = MoltValue("actual_callable", type_hint=hint)
    result = generator._emit_dynamic_call(_call_expr("callee()"), callee)
    assert result.type_hint == "Any"
    call = next(op for op in generator.current_ops if op.result is result)
    assert call.args == [callee]
    assert call.kind == expected_kind
    assert not any(op.kind.startswith("CALLARGS_") for op in generator.current_ops)


def _shared_tuple(
    generator: SimpleTIRGenerator,
    source: str,
    ops: list[SimpleIROp],
    value: str,
    expected: tuple[str | int, ...],
) -> None:
    """Follow the constant operand back to the source site and its contents."""
    receipts = generator.source_callable_bodies
    assert receipts is not None
    definitions = {op["out"]: op for op in ops if op.get("out")}
    load = definitions[value]
    assert load["kind"] == "call" and load["s_value"] == "molt_module_constant"
    _, index = load["args"]
    assert definitions[index]["kind"] == "const"
    slot = definitions[index]["value"]
    sites = []
    for node in ast.walk(ast.parse(source)):
        if (
            isinstance(node, (ast.Tuple, ast.ImportFrom))
            and receipts.tuples.get(python_node_source_key(node)) == slot
        ):
            sites.append(
                tuple(alias.name for alias in node.names)
                if isinstance(node, ast.ImportFrom)
                else ast.literal_eval(node)
            )
    assert sites == [expected]


def _statement_import(
    ops: list[SimpleIROp], name: str, *, relative_level: int = 0
) -> list[str]:
    (call,) = [
        op
        for op in ops
        if op.get("kind") == "call"
        and op.get("s_value") == "molt_importlib_import_statement"
    ]
    constants = {op["out"]: op for op in ops if op.get("out")}
    source, scope, local, fromlist, level = call["args"]
    assert constants[source]["s_value"] == name
    assert constants[level]["value"] == relative_level
    assert constants[local]["kind"] == "const_none"
    if relative_level:
        assert constants[scope]["kind"] == "call"
        assert constants[scope]["s_value"] == "molt_globals_builtin"
    else:
        assert constants[scope]["kind"] == "const_none"
    return call["args"]


def test_function_absolute_import_passes_no_globals() -> None:
    """``__import__`` reads globals only for a relative import (CPython's
    ``_calc___package__``); an absolute site passes None (bedrock §13 D3)."""
    generator = SimpleTIRGenerator(known_modules={"json"}, stdlib_allowlist={"json"})
    generator.visit(
        generator.prepare_source("def probe():\n    import json\n    return json\n")
    )
    ops = next(
        function["ops"]
        for function in generator.to_json()["functions"]
        if function["name"] == "py.__main__.probe"
    )
    nones = {op["out"] for op in ops if op.get("kind") == "const_none"}
    args = _statement_import(ops, "json")
    assert args[3] in nones


@pytest.mark.parametrize("name", ["globals", "vars", "dir"])
def test_frame_builtin_references_load_the_live_namespace(name: str) -> None:
    generator = SimpleTIRGenerator(module_name="frame_builtin")
    value = generator.visit(ast.Name(id=name, ctx=ast.Load()))
    op = next(op for op in generator.current_ops if op.result == value)
    assert op.kind == "MODULE_GET_GLOBAL"
    definitions = {
        op.result.name: op for op in generator.current_ops if op.result is not None
    }
    assert definitions[op.args[1].name].args == [name]
    assert not any(
        op.kind in {"BUILTIN_FUNC", "FUNC_NEW"} for op in generator.current_ops
    )


def test_former_globals_wrapper_name_is_an_ordinary_user_frame() -> None:
    generator = SimpleTIRGenerator(module_name="user_globals")
    generator.visit(
        generator.prepare_source(
            "def __molt_globals_builtin__():\n    return globals()\n"
        )
    )
    name = next(
        name for name in generator.funcs_map if "__molt_globals_builtin__" in name
    )
    assert generator._function_needs_frame_trace(name)


def test_synthesized_dir_sorting_does_not_acquire_a_public_sorted_binding() -> None:
    # The module-scope read is proved (no writer, no callback before it), so
    # the zero-argument form lowers to the sorted locals keys (HF-776).
    ir = compile_to_tir("result = dir()\n")
    ops = [op for function in ir["functions"] for op in function["ops"]]
    calls = [
        op
        for op in ops
        if op["kind"] == "call" and op.get("s_value") == "molt_sorted_builtin"
    ]
    assert len(calls) == 1
    assert not any(op["kind"] == "builtin_func" for op in ops)
    keys, key, reverse = calls[0]["args"]
    definitions = {op["out"]: op for op in ops if op.get("out")}
    assert definitions[keys]["kind"] == "dict_keys"
    assert definitions[key]["kind"] == "const_none"
    assert definitions[reverse]["kind"] == "const_bool"


@pytest.mark.parametrize("name", ["print", "len", "abs", "sorted", "sum"])
def test_deferred_builtin_lookup_preserves_mutable_global_binding(name: str) -> None:
    ir = compile_to_tir(
        "def f(value):\n    for i in range(2):\n        value = value\n"
        f"    return {name}(value)\n"
    )
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "py.__main__.f")
    lookups = _module_attr_accesses(ops, "module_get_global", name)
    call = _positional_call(ops, lookups, 1)
    assert call["args"][1] in _local_reads(ops, "value")
    # The runtime's builtin may stand in for the live binding only where the
    # binding guard proved it (HF-79): never outside a guarded fast arm.
    assert not any(
        op["kind"] == "builtin_func"
        and op.get("s_value") == BUILTIN_FUNC_SPECS[name].runtime
        for op in _outside_guarded_fast_arms(ops)
    )


def _outside_guarded_fast_arms(ops: list[dict]) -> list[dict]:
    """Ops not inside the fast arm of a builtin binding guard."""
    guards = {
        op["out"]
        for op in ops
        if op["kind"] == "call" and op.get("s_value") == "molt_guard_builtin_bindings"
    }
    kept: list[dict] = []
    # One entry per open IF: True while inside a guarded fast arm.
    stack: list[bool] = []
    for op in ops:
        kind = op["kind"]
        if kind == "if":
            stack.append(op.get("args", [None])[0] in guards)
        elif kind == "else" and stack:
            stack[-1] = False
        elif kind == "end_if" and stack:
            stack.pop()
        elif not any(stack):
            kept.append(op)
    return kept


def _first_builtin_call_kind(source: str, runtime_name: str) -> str:
    ir = compile_to_tir(source)
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )
    for idx, op in enumerate(main_ops):
        if op.get("kind") != "builtin_func" or op.get("s_value") != runtime_name:
            continue
        func_var = op.get("out")
        for call_op in main_ops[idx + 1 :]:
            if call_op.get("kind") not in {"call_func", "call_bind", "call_keywords"}:
                continue
            args = call_op.get("args") or []
            if args and args[0] == func_var:
                return call_op["kind"]
    raise AssertionError(f"Did not find call for builtin {runtime_name}")


def _module_import_targets(main_ops: list[SimpleIROp]) -> set[str]:
    """Compiler roots: ``import_name`` in its ``root`` form (bedrock §13 M9)."""
    return {
        op["s_value"]
        for op in main_ops
        if op.get("kind") == "import_name" and op.get("import_form") == "root"
    }


def _importlib_transaction_targets(main_ops: list[SimpleIROp]) -> set[str]:
    return {name for name, _fromlist, _level in _import_transaction_details(main_ops)}


def _importlib_import_module_targets(main_ops: list[SimpleIROp]) -> set[str]:
    return {
        op["s_value"]
        for op in main_ops
        if op.get("kind") == "import_name" and op.get("import_form") == "module"
    }


def _import_transaction_details(
    main_ops: list[SimpleIROp],
) -> list[tuple[str, tuple[str, ...], int]]:
    """Each ``__import__``-form import: (name, fromlist, level)."""
    return [
        (op["s_value"], tuple(op["fromlist"]), op["value"])
        for op in main_ops
        if op.get("kind") == "import_name" and op.get("import_form") == "dunder"
    ]


def _module_get_attr_names(main_ops: list[SimpleIROp]) -> set[str]:
    const_str = {
        op["out"]: op["s_value"]
        for op in main_ops
        if op.get("kind") == "const_str"
        and isinstance(op.get("out"), str)
        and isinstance(op.get("s_value"), str)
    }
    attrs: set[str] = set()
    for op in main_ops:
        if op.get("kind") != "module_get_attr":
            continue
        args = op.get("args")
        if not isinstance(args, list) or len(args) != 2:
            continue
        name_var = args[1]
        if isinstance(name_var, str) and isinstance(const_str.get(name_var), str):
            attrs.add(const_str[name_var])
    return attrs


def _module_attr_accesses(
    main_ops: list[SimpleIROp], kind: WireOpKind, attr_name: str
) -> list[str]:
    const_str = {
        op["out"]: op["s_value"]
        for op in main_ops
        if op.get("kind") == "const_str"
        and isinstance(op.get("out"), str)
        and isinstance(op.get("s_value"), str)
    }
    outs: list[str] = []
    for op in main_ops:
        if op.get("kind") != kind:
            continue
        args = op.get("args")
        if not isinstance(args, list) or len(args) < 2:
            continue
        name_var = args[1]
        out = op.get("out")
        if (
            isinstance(name_var, str)
            and const_str.get(name_var) == attr_name
            and isinstance(out, str)
        ):
            outs.append(out)
    return outs


def _binding_reads(ops: list[SimpleIROp], roots: set[str]) -> set[str]:
    """Trace actual values through straight-line binding storage and views."""
    reads = set(roots)
    variables: dict[str, object] = {}
    homes: dict[int, object] = {}
    for op in ops:
        kind = op.get("kind")
        if kind == "store_var":
            variables[op["var"]] = op["args"][0]
        elif kind == "load_var":
            if variables.get(op["var"], op["var"]) in reads:
                reads.add(op["out"])
        elif kind == "binding_alias":
            if op["args"][0] in reads:
                reads.add(op["out"])
        elif kind == "frame_home_store":
            homes[op["value"]] = op["args"][0]
            if op["args"][0] in reads:
                reads.add(op["out"])
        elif kind in {"frame_home_clear", "frame_home_take"}:
            homes.pop(op["value"], None)
        elif kind == "frame_home_load" and homes.get(op["value"]) in reads:
            reads.add(op["out"])
    return reads


def _local_import_reads(
    ops: list[SimpleIROp],
    name: str,
    imported_values: set[str],
) -> set[str]:
    """Follow the imported values, not a coincidentally matching local name."""
    return _binding_reads(ops, imported_values)


def _cpython_local_slots(source: str, function: str) -> dict[str, int]:
    """Independent layout oracle: compile source without executing its imports."""
    code = next(
        constant
        for constant in compile(source, "<local-slot-oracle>", "exec").co_consts
        if isinstance(constant, CodeType) and constant.co_name == function
    )
    names = dict.fromkeys((*code.co_varnames, *code.co_cellvars, *code.co_freevars))
    return {name: slot for slot, name in enumerate(names)}


def _local_reads(
    ops: list[SimpleIROp], name: str, *, slot: int | None = None
) -> set[str]:
    # Unlike referent provenance, a lexical binding remains the same slot even
    # after reassignment or a callback. Cell storage and scalar views are distinct.
    reads, cells = {name}, set()
    if slot is None:
        slot = next(
            (
                op["value"]
                for op in ops
                if op["kind"] == "frame_home_store" and op["args"] == [name]
            ),
            None,
        )
    for op in ops:
        kind = op["kind"]
        if kind == "load_var" and op.get("var") == name:
            reads.add(op["out"])
        elif kind == "binding_alias":
            if op["args"][0] in reads:
                reads.add(op["out"])
            if op["args"][0] in cells:
                cells.add(op["out"])
        elif slot is not None and op.get("value") == slot:
            if kind in {"frame_home_store", "frame_home_load"}:
                reads.add(op["out"])
            elif kind in {"frame_home_cell", "frame_home_private_cell"}:
                cells.add(op["out"])
        elif kind == "call" and op.get("s_value") == "molt_cell_get":
            if op["args"][0] in cells:
                reads.add(op["out"])
    return reads


def _method_call(
    ops: list[SimpleIROp],
    attribute: str,
    arity: int,
    *,
    receivers: set[str] | None = None,
) -> tuple[SimpleIROp, SimpleIROp, list[str]]:
    """CPython's method-form load of ``attribute`` and the one call that adopts
    its (callable, self_or_null) pair: ``(load, call, positional arguments)``."""
    (load,) = (
        op
        for op in ops
        if op.get("kind") == "load_method"
        and op.get("s_value") == attribute
        and (receivers is None or op["args"][0] in receivers)
    )
    (call,) = (
        op
        for op in ops
        if op.get("kind") == "call_loaded_method" and op["args"][0] == load["var"]
    )
    assert call["args"][1] == load["out"]
    assert len(call["args"]) == arity + 2
    return load, call, call["args"][2:]


def _positional_call(
    ops: list[SimpleIROp],
    targets: list[str] | set[str],
    arity: int,
    *,
    parameters: list[str] | tuple[str, ...] = (),
) -> SimpleIROp:
    """Require one call of the actual callable, without argument-builder transport.

    A guarded call qualifies: its operand is the same live callable, and its
    identity guard decides at run time whether the direct entry applies.
    """
    assert targets
    (call,) = (
        op
        for op in ops
        if op.get("kind") in {"call_func", "call_guarded", "call_class_candidate"}
        and op["args"][0] in targets
    )
    assert len(call["args"]) == arity + 1
    if call["args"][0] in parameters:
        callee_index = 0
    else:
        callee_index = next(
            index for index, op in enumerate(ops) if op.get("out") == call["args"][0]
        )
    # Scope this to the source call: other calls in a full module fixture may
    # legitimately need keyword/star argument assembly.
    assert not any(
        op["kind"].startswith("callargs_") for op in ops[callee_index : ops.index(call)]
    )
    return call


def _bound_positional_args(ops: list[SimpleIROp], targets: set[str]) -> list[str]:
    """Retained binders must carry only supplied positionals of the actual callee."""
    assert targets
    (call,) = (
        op
        for op in ops
        if op.get("kind") in {"call_bind", "call_indirect", "call_keywords"}
        and op["args"][0] in targets
    )
    assert len(call["args"]) == 2
    builder = call["args"][1]
    assert any(op["kind"] == "callargs_new" and op.get("out") == builder for op in ops)
    pushes = [
        op
        for op in ops[: ops.index(call)]
        if op["kind"].startswith("callargs_")
        and op.get("args")
        and op["args"][0] == builder
    ]
    assert all(op["kind"] == "callargs_push_pos" for op in pushes)
    return [op["args"][1] for op in pushes]


def _importlib_literal_main_ops(source: str) -> list[SimpleIROp]:
    gen = SimpleTIRGenerator(
        known_modules={"importlib", "json"},
        stdlib_allowlist={"importlib", "json"},
    )
    gen.visit(gen.prepare_source(source))
    ir = gen.to_json()
    return next(func["ops"] for func in ir["functions"] if func["name"] == "molt_main")


def _importlib_literal_function_ops(source: str, func_name: str) -> list[SimpleIROp]:
    gen = SimpleTIRGenerator(
        known_modules={"importlib", "json"},
        stdlib_allowlist={"importlib", "json"},
    )
    gen.visit(gen.prepare_source(source))
    ir = gen.to_json()
    return next(func["ops"] for func in ir["functions"] if func["name"] == func_name)


def test_unknown_tobytes_with_order_stays_dynamic_method_call() -> None:
    gen = SimpleTIRGenerator(module_name="numpy_format_probe")
    gen.visit(gen.prepare_source("def write(chunk):\n    return chunk.tobytes('C')\n"))
    ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "py.numpy_format_probe.write"
    )

    attribute, _call, supplied = _method_call(ops, "tobytes", 1)
    assert attribute["args"][0] in _local_reads(ops, "chunk")
    assert any(
        op.get("kind") == "const_str"
        and op.get("s_value") == "C"
        and op.get("out") == supplied[0]
        for op in ops
    )
    assert not any(op["kind"].startswith("callargs_") for op in ops)
    assert all(op.get("kind") != "memoryview_tobytes" for op in ops)


@pytest.mark.parametrize("keyword", ["order", "unexpected"])
def test_typed_memoryview_tobytes_keeps_keyword_expression(keyword):
    ir = compile_to_tir(
        f"def f(view: memoryview, effect):\n    return view.tobytes({keyword}=effect())\n"
    )
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "py.__main__.f")
    (attribute,) = [
        op
        for op in ops
        if op["kind"] == "load_method" and op.get("s_value") == "tobytes"
    ]
    assert attribute["args"][0] in _local_reads(ops, "view")
    (effect,) = [
        op
        for op in ops
        if op["kind"] in {"call_func", "call_guarded"}
        and op["args"][0] in _local_reads(ops, "effect")
    ]
    assert len(effect["args"]) == 1
    # The loaded pair, then the keyword's value: one keyword call that adopts
    # its whole value stack, with no builder (HF-670).
    (call,) = [
        op
        for op in ops
        if op["kind"] == "call_loaded_method" and op["args"][0] == attribute["var"]
    ]
    assert call["args"] == [attribute["var"], attribute["out"], effect["out"]]
    assert call["keyword_names"] == [keyword]
    assert call["argument_custody"] == ["transferred"] * 3
    assert ops.index(attribute) < ops.index(effect) < ops.index(call)
    assert not any(op["kind"].startswith("callargs_") for op in ops)
    assert not any(op["kind"] == "memoryview_tobytes" for op in ops)


def _has_static_call(main_ops: list[SimpleIROp], symbol: str) -> bool:
    return any(
        op.get("kind") == "call" and op.get("s_value") == symbol for op in main_ops
    )


def _has_builtin_func(source: str, runtime_name: str) -> bool:
    ir = compile_to_tir(source)
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )
    return any(
        op.get("kind") == "builtin_func" and op.get("s_value") == runtime_name
        for op in main_ops
    )


def _has_runtime_intrinsic_lookup_call(source: str, runtime_name: str) -> bool:
    ir = compile_to_tir(source)
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )
    return _ops_have_runtime_intrinsic_lookup_call([main_ops], runtime_name)


def _ops_have_runtime_intrinsic_lookup_call(
    op_groups: Sequence[Sequence[SimpleIROp | MoltOp]], runtime_name: str
) -> bool:
    const_str = {
        _op_field(op, "out"): _op_field(op, "s_value")
        for ops in op_groups
        for op in ops
        if _op_field(op, "kind") == "const_str"
        and isinstance(_op_field(op, "out"), str)
        and isinstance(_op_field(op, "s_value"), str)
    }
    resolver_vars = {
        _op_field(op, "out")
        for ops in op_groups
        for op in ops
        if _op_field(op, "kind") == "builtin_func"
        and _op_field(op, "s_value") == "molt_require_intrinsic_runtime"
        and isinstance(_op_field(op, "out"), str)
    }
    for ops in op_groups:
        for op in ops:
            if _op_field(op, "kind") != "call_func":
                continue
            args = _op_field(op, "args")
            if not isinstance(args, list) or len(args) < 3:
                continue
            callee_var = _value_name(args[0])
            name_var = _value_name(args[1])
            if callee_var in resolver_vars and const_str.get(name_var) == runtime_name:
                return True
    return False


def test_deferred_builtin_import_alias_keeps_live_callable_dispatch() -> None:
    ir = compile_to_tir(
        "from builtins import float as _float\n"
        "def f(value):\n"
        "    return _float(value)\n"
    )
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )
    # A module alias can change before f runs, and value.__float__ can execute
    # Python. Neither the import spelling nor the annotation owns this call.
    assert any(op.get("kind") == "call_func" for op in func_ops), func_ops
    assert not any(op.get("kind") == "float_from_obj" for op in func_ops)


@pytest.mark.parametrize("arguments, arity", [("", 0), ("i", 1), ("i, i + 1", 2)])
def test_deferred_exception_constructor_calls_actual_class(
    arguments: str, arity: int
) -> None:
    ir = compile_to_tir(f"def f(i):\n    return ValueError({arguments})\n")
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )
    call = _positional_call(
        func_ops,
        _module_attr_accesses(func_ops, "module_get_global", "ValueError"),
        arity,
    )
    if arity:
        assert call["args"][1] in _local_reads(func_ops, "i")
    if arity == 2:
        addition = next(op for op in func_ops if op.get("out") == call["args"][2])
        assert addition["kind"] == "add"
        assert addition["args"][0] in _local_reads(func_ops, "i")
    assert not any(op.get("kind") == "tuple_new" for op in func_ops)
    # A checked local read may separately synthesize UnboundLocalError.
    assert all(
        op.get("value") == BUILTIN_EXCEPTION_CODES["UnboundLocalError"]
        for op in func_ops
        if op["kind"].startswith("exception_new")
    )


def test_sync_try_except_uses_split_label_valued_handler_entry() -> None:
    source = (
        "def f(i):\n"
        "    try:\n"
        "        if i:\n"
        "            raise ValueError(i)\n"
        "    except ValueError as e:\n"
        "        return int(str(e))\n"
        "    else:\n"
        "        return 0\n"
    )
    ir = compile_to_tir(source)
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )
    try_start = next(op for op in func_ops if op.get("kind") == "try_start")
    handler_label = try_start["value"]
    assert isinstance(handler_label, int)
    assert any(
        op.get("kind") == "try_end" and op.get("value") == handler_label
        for op in func_ops
    )

    raise_idx = next(i for i, op in enumerate(func_ops) if op.get("kind") == "raise")
    from molt.frontend.lowering.op_kinds_generated import ExceptionEdgeKind

    # An authored raise publishes its exceptional edge before the terminal
    # jump, never contracted to a plain jump (HF-764, join_normalize). Both
    # transfers enter this handler, preserving the raise site.
    transfers = [op for op in func_ops[raise_idx + 1 :] if op.get("kind") != "line"][:2]
    assert [op["kind"] for op in transfers] == ["check_exception", "jump"]
    assert [op["value"] for op in transfers] == [handler_label, handler_label]
    assert transfers[0]["exception_edge"] == ExceptionEdgeKind.UNWIND

    handler_idx = next(
        i
        for i, op in enumerate(func_ops)
        if op.get("kind") == "label" and op.get("value") == handler_label
    )
    exception_last_idx = next(
        i
        for i, op in enumerate(func_ops[handler_idx + 1 :], start=handler_idx + 1)
        if op.get("kind") == "exception_last_pending"
    )
    normal_label = next(
        op["value"]
        for op in func_ops
        if op.get("kind") == "jump"
        and isinstance(op.get("value"), int)
        and op.get("value") != handler_label
    )
    normal_idx = next(
        i
        for i, op in enumerate(func_ops)
        if op.get("kind") == "label" and op.get("value") == normal_label
    )
    assert handler_idx < exception_last_idx < normal_idx
    # The handler is a Python expression, including when spelled ValueError.
    assert any(
        op.get("kind") == "call" and op.get("s_value") == "molt_exception_match_handler"
        for op in func_ops
    )
    assert not any(op.get("kind") == "exception_match_builtin" for op in func_ops)


def test_async_with_serializes_metadata_region_as_label_valued_handler_entry() -> None:
    source = "async def f(cm):\n    async with cm:\n        return 1\n"
    ir = compile_to_tir(source)
    poll_ops = next(
        func["ops"] for func in ir["functions"] if func["name"].endswith(".f_poll")
    )
    starts = [op for op in poll_ops if op.get("kind") == "try_start"]
    assert starts
    labels = {op.get("value") for op in starts}
    assert None not in labels
    assert all(isinstance(label, int) for label in labels)
    assert labels.issubset(
        {op.get("value") for op in poll_ops if op.get("kind") == "try_end"}
    )


def test_try_finally_uses_finally_pending_observer_not_handler_match_ref() -> None:
    source = (
        "def f(i):\n"
        "    try:\n"
        "        if i:\n"
        "            raise ValueError(i)\n"
        "    finally:\n"
        "        i = i + 1\n"
        "    return i\n"
    )
    ir = compile_to_tir(source)
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )

    assert any(
        op.get("kind") == "exception_finally_pending_observer" for op in func_ops
    )
    assert not any(op.get("kind") == "exception_last_pending" for op in func_ops)


def test_try_except_finally_splits_handler_match_ref_from_finally_observer() -> None:
    source = (
        "def f(i):\n"
        "    try:\n"
        "        if i:\n"
        "            raise ValueError(i)\n"
        "    except ValueError:\n"
        "        i = 2\n"
        "    finally:\n"
        "        i = i + 1\n"
        "    return i\n"
    )
    ir = compile_to_tir(source)
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )

    assert any(op.get("kind") == "exception_last_pending" for op in func_ops)
    assert any(
        op.get("kind") == "exception_finally_pending_observer" for op in func_ops
    )


def test_module_try_except_assignments_use_module_storage_after_join() -> None:
    source = (
        "try:\n"
        "    if input():\n"
        "        raise ModuleNotFoundError('x')\n"
        "except ModuleNotFoundError:\n"
        "    flag = True\n"
        "else:\n"
        "    flag = False\n"
        "print(flag)\n"
    )
    ir = compile_to_tir(source)
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )

    assert len(_module_attr_accesses(main_ops, "module_set_attr", "flag")) == 2
    flag_loads = _module_attr_accesses(main_ops, "module_get_global", "flag")
    call = _positional_call(
        main_ops, _module_attr_accesses(main_ops, "module_get_global", "print"), 1
    )
    assert call["args"][1] in flag_loads


@pytest.mark.parametrize(
    "body",
    ["flag = 1", "flag: int = 1", "flag += 1", "flag, other = (1, 2)"],
)
@pytest.mark.parametrize(
    "flow",
    [
        "if input():\n{body}\n",
        "while input():\n{body}\n    break\n",
        "for item in input():\n{body}\n",
        "try:\n{body}\nexcept Exception:\n    pass\n",
    ],
)
def test_module_binding_has_one_publication_per_assignment(
    body: str, flow: str
) -> None:
    ir = compile_to_tir("flag = 0\n" + flow.format(body=indent(body, "    ")))
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "molt_main")
    # One initial assignment and one body assignment: control-flow promotion
    # must not re-publish the initial value, nor may storage repeat the body write.
    assert len(_module_attr_accesses(ops, "module_set_attr", "flag")) == 2


@pytest.mark.parametrize("body", ["flag = 1", "flag += 1", "flag, other = (1, 2)"])
def test_function_global_binding_has_one_publication_per_assignment(body: str) -> None:
    # CPython rejects an annotated assignment to a declared global.
    source = "def f():\n    global flag\n" + indent(body, "    ") + "\n"
    compile(source, "<global-binding>", "exec")
    ir = compile_to_tir(source)
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "py.__main__.f")
    active_globals = {
        op["out"]
        for op in ops
        if op.get("kind") == "call" and op.get("s_value") == "molt_globals_builtin"
    }
    names = {
        op["out"]
        for op in ops
        if op.get("kind") == "const_str" and op.get("s_value") == "flag"
    }
    stores = [
        op
        for op in ops
        if op.get("kind") == "dict_set"
        and isinstance(op.get("args"), list)
        and len(op["args"]) == 3
        and op["args"][1] in names
    ]
    assert len(stores) == 1
    assert stores[0]["args"][0] in active_globals
    assert not _module_attr_accesses(ops, "module_set_attr", "flag")


@pytest.mark.parametrize(
    "definition",
    [
        "def flag():\n    return 1",
        "def flag():\n    yield 1",
        "async def flag():\n    return 1",
        "async def flag():\n    yield 1",
        "class flag:\n    pass",
    ],
)
def test_control_flow_definition_has_one_namespace_publication(definition: str) -> None:
    source = "try:\n" + indent(definition, "    ") + "\nexcept Exception:\n    pass\n"
    ir = compile_to_tir(source)
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "molt_main")
    assert len(_module_attr_accesses(ops, "module_set_attr", "flag")) == 1


@pytest.mark.parametrize("deferred", [False, True])
def test_module_control_flow_promotion_flushes_only_unpublished_values(
    deferred: bool,
) -> None:
    class RepeatedPromotion(SimpleTIRGenerator):
        def visit_Assign(self, node: ast.Assign) -> None:
            # Exercise promotion while the module body is live. Appending ops
            # after visiting a complete module places them after its return.
            self.defer_module_attrs = deferred
            super().visit_Assign(node)
            self._prepare_mutable_control_flow_bindings({"flag"})
            self._prepare_mutable_control_flow_bindings({"flag"})
            self._flush_deferred_module_attrs()

    generator = RepeatedPromotion()
    generator.visit(generator.prepare_source("flag = 7"))
    ops = next(
        fn["ops"]
        for fn in generator.to_json()["functions"]
        if fn["name"] == "molt_main"
    )
    assert len(_module_attr_accesses(ops, "module_set_attr", "flag")) == 1
    assert "flag" not in generator.deferred_module_attrs
    assert "flag" not in generator.locals
    assert generator._module_attr_type_hints["flag"] == "int"


@pytest.mark.parametrize(
    "expression",
    [
        "print()",
        "print(1)",
        "print(1, 2)",
        "print(1, end='')",
        "print(*(1, 2))",
        "print(**{})",
    ],
)
def test_print_value_uses_shared_builtin_call_authority(expression: str) -> None:
    generator = SimpleTIRGenerator()
    generator.visit(generator.prepare_source(f"result = [{expression}]\n"))
    ops = generator.funcs_map["molt_main"]["ops"]
    # Named keywords without a star cross as one keyword call (HF-670).
    kind = "CALL_KEYWORDS" if "end=" in expression else "CALL_BIND"
    calls = [op for op in ops if op.kind == kind]
    assert len(calls) == 1
    assert calls[0].result.type_hint == "None"
    assert not {"PRINT", "PRINT_NEWLINE", "STRING_JOIN"}.intersection(
        op.kind for op in ops
    )
    assert any(op.kind == "LIST_NEW" and calls[0].result in op.args for op in ops)


def _context_exit_calls(func_ops: list[dict]) -> list[int]:
    """Positions of the calls of a `with` statement's loaded `__exit__` pair."""
    exits = {
        op["var"]
        for op in func_ops
        if op.get("kind") == "load_special_method" and op.get("s_value") == "__exit__"
    }
    return [
        index
        for index, op in enumerate(func_ops)
        if op.get("kind") == "call_loaded_method" and op["args"][0] in exits
    ]


def test_sync_try_except_uses_explicit_exit_when_body_enters_with() -> None:
    source = (
        "def f(p):\n"
        "    try:\n"
        "        with open(p) as fp:\n"
        "            raise ValueError(1)\n"
        "    except ValueError:\n"
        "        return 1\n"
    )
    ir = compile_to_tir(source)
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )

    # Each exit calls the `__exit__` loaded at entry. A dynamic call adopts
    # every operand (molt-ir validate_argument_custody), the exception triple
    # of the exceptional exit included.
    exits = _context_exit_calls(func_ops)
    assert exits
    for index in exits:
        call = func_ops[index]
        assert call["argument_custody"] == ["transferred"] * len(call["args"])


def test_break_inside_try_except_keeps_enclosing_with_until_loop_end() -> None:
    source = (
        "class C:\n"
        "    def __enter__(self):\n"
        "        return self\n"
        "    def __exit__(self, exc_type, exc, tb):\n"
        "        return False\n"
        "\n"
        "def f():\n"
        "    with C():\n"
        "        for item in [1]:\n"
        "            try:\n"
        "                raise ValueError(item)\n"
        "            except ValueError:\n"
        "                break\n"
        "    return 1\n"
    )
    ir = compile_to_tir(source)
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )

    loop_end = next(i for i, op in enumerate(func_ops) if op.get("kind") == "loop_end")
    first_exit = _context_exit_calls(func_ops)[0]
    assert loop_end < first_exit


def test_return_inside_try_nested_in_with_uses_explicit_scope_exit() -> None:
    source = (
        "class C:\n"
        "    def __enter__(self):\n"
        "        return self\n"
        "    def __exit__(self, exc_type, exc, tb):\n"
        "        return False\n"
        "\n"
        "def f(flag):\n"
        "    with C():\n"
        "        try:\n"
        "            if flag:\n"
        "                return 1\n"
        "        except ValueError:\n"
        "            return 2\n"
        "    return 3\n"
    )
    ir = compile_to_tir(source)
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )

    # Each exit calls the `__exit__` loaded at entry.
    assert _context_exit_calls(func_ops)


def test_sync_try_except_splits_clean_and_pending_cleanup_lanes() -> None:
    source = (
        "def f(i):\n"
        "    total = 0\n"
        "    try:\n"
        "        if i:\n"
        "            raise ValueError(i)\n"
        "        total += i\n"
        "    except ValueError as e:\n"
        "        total += int(str(e))\n"
        "    return total\n"
    )
    ir = compile_to_tir(source)
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )
    kinds = [op.get("kind") for op in func_ops]
    pop_indices = [idx for idx, kind in enumerate(kinds) if kind == "exception_pop"]
    push_indices = [idx for idx, kind in enumerate(kinds) if kind == "exception_push"]

    # The protected body opens no handler level (zero-cost try): the try's
    # first region marker has no push before it, and the clean lane pops none.
    first_try = kinds.index("try_start")
    assert "exception_push" not in kinds[:first_try]
    # The handler opens the level on entry: after it closes the try's region
    # and before it reads the pending exception. No push opens a region: a
    # guarded clause body's failure continuation also opens its level only
    # after its own region end.
    assert any(
        kinds[idx - 1] == "try_end" and kinds[idx + 1] == "exception_last_pending"
        for idx in push_indices
    )
    assert all(kinds[idx - 1] == "try_end" for idx in push_indices)
    # The pending cleanup lane pops the handler's level, then re-checks.
    assert any(kinds[idx + 1] == "check_exception" for idx in pop_indices)


def test_module_exception_binding_cleanup_uses_safe_delete_primitive() -> None:
    source = (
        "try:\n"
        "    raise ValueError('x')\n"
        "except ValueError as exc:\n"
        "    print(exc)\n"
        "print('done')\n"
    )
    ir = compile_to_tir(source)
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )
    kinds = [op.get("kind") for op in main_ops]

    assert "module_del_global_if_present" in kinds
    assert "exception_kind" not in kinds
    assert "exception_set_last" not in kinds


def test_zip_lowering_uses_call_bind() -> None:
    source = "print(list(zip([1, 2], [3, 4])))\n"
    assert _first_builtin_call_kind(source, "molt_zip_builtin") == "call_bind"


def test_map_lowering_uses_call_bind() -> None:
    source = "print(list(map(lambda x: x + 1, [1, 2, 3])))\n"
    assert _first_builtin_call_kind(source, "molt_map_builtin") == "call_bind"


def test_local_intrinsic_wrapper_keeps_unproved_namespace_read() -> None:
    source = (
        "from _intrinsics import require_intrinsic as _require_intrinsic\n"
        "_NS = globals()\n"
        "def _require_builtin_intrinsic(name: str) -> object:\n"
        "    return _require_intrinsic(name, _NS)\n"
        "_HOOK = _require_builtin_intrinsic('molt_asyncgen_hooks_get')\n"
    )
    assert not _has_builtin_func(source, "molt_asyncgen_hooks_get")
    ops = next(
        function["ops"]
        for function in compile_to_tir(source)["functions"]
        if function["name"] == "py.__main__._require_builtin_intrinsic"
    )
    assert _module_attr_accesses(ops, "module_get_global", "_NS")


def test_local_warnings_intrinsic_wrapper_lowers_known_intrinsic() -> None:
    source = (
        "from _intrinsics import require_intrinsic as _require_intrinsic\n"
        "def _warnings_intrinsic(name: str) -> object:\n"
        "    return _require_intrinsic(name)\n"
        "_HOOK = _warnings_intrinsic('molt_getargv')\n"
    )
    assert _has_builtin_func(source, "molt_getargv")


def test_local_callable_guard_intrinsic_wrapper_lowers_known_intrinsic() -> None:
    source = (
        "from _intrinsics import require_intrinsic as _require_intrinsic\n"
        "def _require_callable_intrinsic(name: str):\n"
        "    value = _require_intrinsic(name)\n"
        "    if not callable(value):\n"
        "        raise RuntimeError(f'{name} intrinsic unavailable')\n"
        "    return value\n"
        "_HOOK = _require_callable_intrinsic('molt_gc_collect')\n"
    )
    assert _has_builtin_func(source, "molt_gc_collect")


@pytest.mark.parametrize(
    ("body", "call", "direct"),
    [
        ("", "require_intrinsic(name='molt_gc_collect', namespace=None)", True),
        ("", "require_intrinsic('molt_getargv', name='molt_gc_collect')", False),
        ("", "require_intrinsic('molt_gc_collect', missing_namespace)", False),
        (
            "def globals(): return side_effect()",
            "require_intrinsic('molt_gc_collect', globals())",
            False,
        ),
        (
            "def wrap(symbol): return require_intrinsic(symbol)",
            "wrap(symbol='molt_gc_collect')",
            True,
        ),
        (
            "def wrap(symbol): return require_intrinsic(symbol)",
            "wrap('molt_gc_collect', None)",
            False,
        ),
        (
            "def wrap(symbol): return require_intrinsic(symbol)",
            "wrap('molt_gc_collect', namespace=None)",
            False,
        ),
        (
            "def wrap(symbol): return require_intrinsic(symbol, name=symbol)",
            "wrap('molt_gc_collect')",
            False,
        ),
    ],
)
def test_literal_intrinsic_resolver_preserves_python_argument_binding(
    body: str, call: str, direct: bool
) -> None:
    source = f"from _intrinsics import require_intrinsic\n{body}\nselected = {call}\n"
    assert _has_builtin_func(source, "molt_gc_collect") is direct


@pytest.mark.parametrize("target", [(3, 13), (3, 15)])
@pytest.mark.parametrize("local", [False, True])
def test_local_inner_import_intrinsic_wrapper_lowers_known_intrinsic(
    local: bool, target: tuple[int, int]
) -> None:
    source = (
        "def _require_intrinsic(name: str, namespace: dict[str, object] | None = None):\n"
        "    from _intrinsics import require_intrinsic as _require\n"
        "    return _require(name, namespace)\n"
        "_HOOK = _require_intrinsic('molt_importlib_source_hash')\n"
    )
    if local:
        # Exercise the closure visitor's wrapper optimization while the
        # inner resolver itself is an ordinary Rust source body.
        source = (
            "def probe(arg):\n" + indent(source, "    ") + "    return lambda: arg\n"
        )
    # A function's wrapper local survives callbacks on 3.13+ only while no
    # frame-locals writer exists (HF-901).
    gen = SimpleTIRGenerator(
        target_python=target,
        namespace_premise=WHOLE_PROGRAM if local else None,
    )
    gen.namespace_own_writes = rust_own_namespace_writes(source)
    gen.visit(gen.prepare_source(source))
    ir = gen.to_json()
    ops = next(
        func["ops"]
        for func in ir["functions"]
        if func["name"] == ("py.__main__.probe" if local else "molt_main")
    )
    (resolver,) = [
        fn["ops"]
        for fn in ir["functions"]
        if any(
            op.get("s_value") == "molt_require_intrinsic_runtime"
            and op["kind"] == "builtin_func"
            for op in fn["ops"]
        )
    ]
    (lookup,) = [
        op
        for op in resolver
        if op["kind"] == "builtin_func"
        and op["s_value"] == "molt_require_intrinsic_runtime"
    ]
    assert lookup["value"] == 2
    _positional_call(resolver, _binding_reads(resolver, {lookup["out"]}), 2)
    assert not any(
        op.get("s_value") == "molt_importlib_import_statement" for op in resolver
    )
    # Eager annotations (before 3.14) evaluate between the module-level
    # definition and its call, so a callback may rebind the global wrapper;
    # PEP 649 defers them, and the call binds the definition it follows.
    eager = target < (3, 14)
    assert any(
        op.get("kind") == "builtin_func"
        and op.get("s_value") == "molt_importlib_source_hash"
        for op in ops
    ) is (local or not eager)
    if not local and eager:
        # Eager annotation callbacks can populate the definition's module
        # target; releasing that old binding can replace the new wrapper.
        targets = _module_attr_accesses(ops, "module_get_global", "_require_intrinsic")
        call = _positional_call(ops, targets, 1)
        assert any(
            op.get("kind") == "const_str"
            and op.get("s_value") == "molt_importlib_source_hash"
            and op.get("out") == call["args"][1]
            for op in ops
        )


@pytest.mark.parametrize(
    "runtime_name", ["molt_async_sleep", "molt_function_set_builtin", "molt_socket_new"]
)
def test_intrinsic_require_lowers_to_public_runtime_symbol(runtime_name: str) -> None:
    source = (
        "from _intrinsics import require_intrinsic as _require_intrinsic\n"
        f"_HOOK = _require_intrinsic({runtime_name!r})\n"
    )
    assert not _has_runtime_intrinsic_lookup_call(source, runtime_name)
    assert _has_builtin_func(source, runtime_name)
    assert _has_builtin_func(source, "molt_require_intrinsic_runtime")


def test_exact_linked_runtime_probe_is_folded_into_initialization() -> None:
    source = (
        "from _intrinsics import runtime_active as selected\n"
        "active = selected()\n"
        "if active:\n"
        "    result = 'compiled runtime'\n"
        "else:\n"
        "    result = 'host fallback'\n"
    )
    gen = SimpleTIRGenerator(
        namespace_premise=WHOLE_PROGRAM,
    )
    gen.namespace_own_writes = rust_own_namespace_writes(source)
    gen.visit(gen.prepare_source(source))
    ops = next(
        fn["ops"] for fn in gen.to_json()["functions"] if fn["name"] == "molt_main"
    )
    assert any(
        op["kind"] == "const_bool" and op.get("source_line") == 2 and op["value"] == 1
        for op in ops
    )
    assert not any(
        op["kind"].startswith("call") and op.get("source_line") == 2 for op in ops
    )
    assert any(op.get("s_value") == "compiled runtime" for op in ops)
    assert not any(op.get("s_value") == "host fallback" for op in ops)


def test_known_call_condition_keeps_an_argument_store() -> None:
    gen = SimpleTIRGenerator(
        namespace_premise=WHOLE_PROGRAM,
    )
    gen.namespace_own_writes = rust_own_namespace_writes(
        (
            "if bool(observed := True):\n"
            "    result = 'live arm'\n"
            "else:\n"
            "    result = 'dead arm'\n"
            "print(observed)\n"
        )
    )
    gen.visit(
        gen.prepare_source(
            "if bool(observed := True):\n"
            "    result = 'live arm'\n"
            "else:\n"
            "    result = 'dead arm'\n"
            "print(observed)\n"
        )
    )
    ops = next(
        fn["ops"] for fn in gen.to_json()["functions"] if fn["name"] == "molt_main"
    )
    assert _module_attr_accesses(ops, "module_set_attr", "observed")
    assert any(op.get("s_value") == "live arm" for op in ops)
    assert not any(op.get("s_value") == "dead arm" for op in ops)


@pytest.mark.parametrize(
    ("setup", "call"),
    [
        ("from _intrinsics import runtime_active as selected", "selected(*arguments)"),
        (
            "from _intrinsics import runtime_active as selected\nselected = other",
            "selected()",
        ),
        (
            "import _intrinsics as provider\nprovider.runtime_active = other",
            "provider.runtime_active()",
        ),
        ("import _intrinsics as provider", "provider.runtime_active()"),
    ],
)
def test_runtime_probe_keeps_unproved_calls(setup: str, call: str) -> None:
    source = f"{setup}\nresult = {call}\n"
    gen = SimpleTIRGenerator(
        namespace_premise=WHOLE_PROGRAM,
    )
    gen.namespace_own_writes = rust_own_namespace_writes(source)
    gen.visit(gen.prepare_source(source))
    ops = next(
        fn["ops"] for fn in gen.to_json()["functions"] if fn["name"] == "molt_main"
    )
    line = len(source.splitlines())
    call_results = {
        op["out"]
        for op in ops
        if op.get("source_line") == line
        and op["kind"]
        in {"call_bind", "call_func", "call_loaded_method", "call_guarded"}
    }
    keys = {
        op["out"]
        for op in ops
        if op["kind"] == "const_str" and op["s_value"] == "result"
    }
    assert any(
        op["kind"] == "module_set_attr"
        and op["args"][1] in keys
        and op["args"][2] in call_results
        for op in ops
    )


@pytest.mark.parametrize("name", ["globals", "locals", "vars", "__import__"])
@pytest.mark.parametrize("chunked", [False, True])
def test_invalidated_builtin_acquisition_keeps_mutable_lookup_name(
    name: str, chunked: bool
) -> None:
    gen = SimpleTIRGenerator(
        module_name="builtin_lookup_probe",
        module_chunking=chunked,
        module_chunk_max_ops=1,
    )
    gen.visit(gen.prepare_source(f"import unknown_module\nvalue = {name}\n"))
    ir = gen.to_json()
    lookups = []
    for function in ir["functions"]:
        ops = function["ops"]
        constants = {
            op["out"]: op["s_value"] for op in ops if op["kind"] == "const_str"
        }
        lookups.extend(
            op
            for op in ops
            if op["kind"] == "module_get_global"
            and constants.get(op["args"][1]) == name
        )
    assert lookups
    assert all("runtime_symbol" not in op for op in lookups), (
        "possible fallback is not exact callable provenance"
    )


@pytest.mark.parametrize(
    "runtime_name",
    [
        "molt_dict_getitem_borrowed",
        "molt_list_getitem_borrowed",
        "molt_tuple_getitem_borrowed",
    ],
)
def test_raw_borrowed_intrinsic_cannot_be_published_as_callable(
    runtime_name: str,
) -> None:
    source = (
        "from _intrinsics import require_intrinsic as _require_intrinsic\n"
        f"_HOOK = _require_intrinsic({runtime_name!r})\n"
    )
    with pytest.raises(CompatibilityError, match="raw non-callable ABI"):
        compile_to_tir(source)


def test_chunked_stdlib_intrinsics_import_binding_survives_reset() -> None:
    source_path = (
        Path(__file__).resolve().parents[1]
        / "src"
        / "molt"
        / "stdlib"
        / "json"
        / "__init__.py"
    )
    source = (
        "from _intrinsics import require_intrinsic as _require_intrinsic\n"
        "_HOOK = _require_intrinsic('molt_json_parse_scalar_obj')\n"
    )
    gen = SimpleTIRGenerator(
        module_name="json",
        source_path=str(source_path),
        module_execution_kind="module",
        module_chunking=True,
        module_chunk_max_ops=1,
    )
    gen.visit(gen.prepare_source(source))
    assert gen.global_imported_names["_require_intrinsic"] == "_intrinsics"
    op_groups = [func["ops"] for func in gen.funcs_map.values()]
    assert not _ops_have_runtime_intrinsic_lookup_call(
        op_groups, "molt_json_parse_scalar_obj"
    )
    assert any(
        _op_field(op, "kind") == "builtin_func"
        and _op_field(op, "s_value") == "molt_json_parse_scalar_obj"
        for ops in op_groups
        for op in ops
    )


def test_boxed_none_consumer_uses_runtime_resolver_not_direct_intrinsics() -> None:
    source_path = Path(__file__).resolve().parent / "fixtures/intrinsic_boxed_none.py"
    gen = SimpleTIRGenerator(module_name="__main__", source_path=str(source_path))
    gen.visit(gen.prepare_source(source_path.read_text(encoding="utf-8")))
    builtins = {
        op.args[0]
        for function in gen.funcs_map.values()
        for op in function["ops"]
        if op.kind == "BUILTIN_FUNC"
    }
    assert "molt_require_intrinsic_runtime" in builtins
    assert (
        not {
            "molt_asyncio_event_drop",
            "molt_stream_close",
            "molt_stream_drop",
            "molt_spawn",
        }
        & builtins
    )


def test_chunked_stdlib_intrinsics_value_binding_uses_runtime_require_intrinsic() -> (
    None
):
    source_path = (
        Path(__file__).resolve().parents[1] / "src" / "molt" / "stdlib" / "sys.py"
    )
    source = (
        "from _intrinsics import require_intrinsic as _require_intrinsic\n"
        "def _safe(name, _ri=_require_intrinsic):\n"
        "    return _ri\n"
    )
    gen = SimpleTIRGenerator(
        module_name="sys",
        source_path=str(source_path),
        module_execution_kind="module",
        module_chunking=True,
        module_chunk_max_ops=1,
    )
    gen.visit(gen.prepare_source(source))
    assert gen.global_imported_names["_require_intrinsic"] == "_intrinsics"
    assert any(
        op.kind == "BUILTIN_FUNC" and op.args[0] == "molt_require_intrinsic_runtime"
        for func in gen.funcs_map.values()
        for op in func["ops"]
    )


def test_module_chunking_starts_new_chunk_before_large_top_level_statement() -> None:
    source = (
        "seed = 0\n"
        "limit = 1\n"
        "if seed:\n"
        + "".join(f"    limit = limit + {i}\n" for i in range(60))
        + "else:\n"
        "    limit = limit + 1\n"
    )
    gen = SimpleTIRGenerator(
        module_name="chunk_probe",
        module_chunking=True,
        module_chunk_max_ops=120,
    )
    gen.visit(gen.prepare_source(source))

    assert len(gen.module_chunk_symbols) >= 2
    first_chunk = gen.funcs_map[gen.module_chunk_symbols[0]]["ops"]
    second_chunk = gen.funcs_map[gen.module_chunk_symbols[1]]["ops"]

    assert len(first_chunk) < 120
    assert [3] not in [op.args for op in first_chunk if op.kind == "LINE"]
    assert [3] in [op.args for op in second_chunk if op.kind == "LINE"]


def test_module_chunking_starts_new_chunk_before_large_multiline_assignment() -> None:
    entries = "".join(f"    {i}: {i},\n" for i in range(80))
    source = f"seed = 0\nlimit = 1\ntable = {{\n{entries}}}\n"
    gen = SimpleTIRGenerator(
        module_name="chunk_probe_assign",
        module_chunking=True,
        module_chunk_max_ops=120,
    )
    gen.visit(gen.prepare_source(source))

    assert len(gen.module_chunk_symbols) >= 2
    first_chunk = gen.funcs_map[gen.module_chunk_symbols[0]]["ops"]
    second_chunk = gen.funcs_map[gen.module_chunk_symbols[1]]["ops"]

    assert len(first_chunk) < 120
    assert [3] not in [op.args for op in first_chunk if op.kind == "LINE"]
    assert [3] in [op.args for op in second_chunk if op.kind == "LINE"]


def test_module_chunk_failure_cleanup_is_not_success_fallthrough() -> None:
    # An imported module owns failure cleanup; the entry retracts nothing.
    gen = SimpleTIRGenerator(
        module_name="chunk_cleanup",
        module_execution_kind="imported",
        module_chunking=True,
        module_chunk_max_ops=1,
    )
    gen.visit(gen.prepare_source("first = 1\nsecond = 2\n"))
    ir = gen.to_json()
    checked_names = {"molt_main", *gen.module_chunk_symbols}

    for func in ir["functions"]:
        if func["name"] not in checked_names:
            continue
        ops = func["ops"]
        cache_del_index = next(
            idx for idx, op in enumerate(ops) if op.get("kind") == "module_cache_del"
        )
        ret_void_index = next(
            idx for idx, op in enumerate(ops) if op.get("kind") == "ret_void"
        )
        assert ret_void_index < cache_del_index, func["name"]
        assert all(
            op.get("kind") != "exception_last_pending"
            for op in ops[ret_void_index + 1 : cache_del_index]
        ), func["name"]


def test_entry_failure_keeps_main_published_and_imports_retract_themselves() -> None:
    """CPython keeps sys.modules["__main__"] after a failing script or -m run
    (shutdown then clears its namespace); a failed import retracts itself."""
    expected: dict[tuple[str, ModuleExecutionKind], set[str]] = {
        ("__main__", "script"): set(),
        ("entry_app", "module"): set(),
        ("lib", "imported"): {"lib"},
    }
    for (module_name, kind), retracted in expected.items():
        gen = SimpleTIRGenerator(module_name=module_name, module_execution_kind=kind)
        gen.visit(gen.prepare_source("value = 1\nraise ValueError(value)\n"))
        main = next(f for f in gen.to_json()["functions"] if f["name"] == "molt_main")
        strings = {
            op["out"]: op["s_value"] for op in main["ops"] if op["kind"] == "const_str"
        }
        deleted = {
            strings[op["args"][0]]
            for op in main["ops"]
            if op["kind"] == "module_cache_del"
        }
        assert deleted == retracted, (module_name, kind, deleted)


def test_function_metadata_uses_runtime_helper_instead_of_attr_storm() -> None:
    source = (
        "class Box:\n"
        "    def first(self, x, y=1):\n"
        "        return x + y\n"
        "    def second(self):\n"
        "        return 2\n"
    )
    gen = SimpleTIRGenerator(
        module_name="meta_probe",
        module_chunking=True,
        module_chunk_max_ops=400,
    )
    gen.visit(gen.prepare_source(source))

    ops = [op for func in gen.funcs_map.values() for op in func["ops"]]
    assert sum(op.kind == "FUNCTION_INIT_COMPILED" for op in ops) == 2
    assert not any(
        op.kind == "BUILTIN_FUNC"
        and op.args == ["molt_function_init_metadata_packed", 4]
        for op in ops
    )
    metadata_attrs = {
        "__name__",
        "__qualname__",
        "__module__",
        "__molt_arg_names__",
        "__molt_posonly__",
        "__molt_kwonly_names__",
        "__molt_vararg__",
        "__molt_varkw__",
        "__defaults__",
        "__kwdefaults__",
        "__doc__",
        "__code__",
        "__molt_bind_kind__",
        "__molt_is_generator__",
        "__molt_is_coroutine__",
        "__molt_is_async_generator__",
        "__molt_closure_size__",
    }
    assert not any(
        op.kind == "SETATTR_GENERIC_OBJ"
        and len(op.args) >= 2
        and isinstance(op.args[1], str)
        and op.args[1] in metadata_attrs
        for op in ops
    )


@pytest.mark.parametrize(
    ("definition", "expected_kind"),
    [
        ("def probe(self=None):\n    return 1\n", 0),
        ("def probe(self=None):\n    yield 1\n", 1),
        ("async def probe(self=None):\n    return 1\n", 2),
        ("async def probe(self=None):\n    yield 1\n", 3),
    ],
)
@pytest.mark.parametrize("scope", ["module", "nested", "method"])
def test_function_metadata_publishes_typed_execution_kind(
    definition: str, expected_kind: int, scope: str
) -> None:
    source = definition
    if scope == "nested":
        source = "def outer(captured):\n" + indent(
            definition.replace("return 1", "return captured").replace(
                "yield 1", "yield captured"
            ),
            "    ",
        )
    elif scope == "method":
        source = "class Box:\n" + indent(definition, "    ")
    gen = SimpleTIRGenerator(module_name="metadata_kind")
    gen.visit(gen.prepare_source(source))
    observed = []
    definitions = []
    forbidden_markers = {
        "__molt_is_generator__",
        "__molt_is_coroutine__",
        "__molt_is_async_generator__",
        "__molt_closure_size__",
    }
    for func in gen.funcs_map.values():
        producers = {}
        for op in func["ops"]:
            if op.kind == "FUNCTION_INIT_COMPILED":
                assert len(op.args) == 6
                packed = producers[op.args[4].name]
                assert packed.kind == "CONST_BYTES"
                declaration = compiled_declaration(packed.args[0])
                qualname = declaration.qualname
                if qualname == "probe" or qualname.endswith(".probe"):
                    observed.append(declaration.kind)
                    function_def = producers[op.args[0].name]
                    assert function_def.kind in {"FUNC_NEW", "FUNC_NEW_CLOSURE"}
                    (code_slot,) = (
                        candidate
                        for candidate in func["ops"]
                        if candidate.kind == "CODE_SLOT_SET"
                        and candidate.args[0] is op.result
                    )
                    assert code_slot.metadata is not None
                    assert code_slot.metadata["code_symbol"] == function_def.args[0]
                    definitions.append(function_def)
            assert not (
                op.kind == "SETATTR_GENERIC_OBJ"
                and len(op.args) >= 2
                and isinstance(op.args[1], str)
                and op.args[1] in forbidden_markers
            )
            if op.result is not None:
                producers[op.result.name] = op
    assert observed == [expected_kind]
    assert len(definitions) == 1
    definition_op = definitions[0]
    body = gen.funcs_map[definition_op.args[0]]
    frame_plan = body.get("stateful_frame_plan")
    assert (frame_plan is not None) == (expected_kind != 0)
    if frame_plan is not None:
        assert frame_plan.poll_symbol == definition_op.args[0]
        assert (
            frame_plan.callable_task_metadata(0)["task_kind"]
            == {
                1: "generator",
                2: "coroutine",
                3: "async_generator",
            }[expected_kind]
        )
    serialized = [
        op
        for func in gen.to_json()["functions"]
        for op in func["ops"]
        if op.get("kind") in {"func_new", "func_new_closure"}
        and op.get("s_value") == definition_op.args[0]
    ]
    assert len(serialized) == 1
    entry = serialized[0]
    if expected_kind == 0:
        assert "task_kind" not in entry
        assert "task_closure_size" not in entry
    else:
        assert (
            entry["task_kind"]
            == {
                1: "generator",
                2: "coroutine",
                3: "async_generator",
            }[expected_kind]
        )
        assert isinstance(entry["task_closure_size"], int)
        assert entry["task_closure_size"] >= 0
        assert entry["task_closure_size"] % 8 == 0
        assert definition_op.metadata is not None
        assert entry["task_closure_size"] == definition_op.metadata["task_closure_size"]


def test_generator_lambda_definition_publishes_final_task_layout() -> None:
    gen = SimpleTIRGenerator(module_name="metadata_lambda")
    gen.visit(
        gen.prepare_source(
            "def outer(captured):\n    return lambda: (yield captured)\n"
        )
    )
    ir = gen.to_json()
    definitions = [
        op
        for func in ir["functions"]
        for op in func["ops"]
        if op.get("kind") == "func_new_closure" and op.get("task_kind") == "generator"
    ]
    assert len(definitions) == 1
    definition = definitions[0]
    assert gen.funcs_map[definition["s_value"]]["stateful_frame_plan"].has_closure
    poll = next(
        func for func in ir["functions"] if func["name"] == definition["s_value"]
    )
    offsets = [
        op["value"]
        for op in poll["ops"]
        if op.get("kind") in {"closure_store", "closure_load"}
        and isinstance(op.get("value"), int)
    ]
    assert offsets
    assert definition["task_closure_size"] >= max(offsets) + 8


def test_stateful_locals_register_publishes_one_typed_layout_for_every_kind() -> None:
    source = (
        "def outer(captured):\n"
        "    def gen(x, y=2, *rest, k=3, **kw):\n"
        "        body = x + y\n"
        "        def inner():\n"
        "            return body, x\n"
        "        yield captured, inner\n"
        "    async def coro(x, *, k=3):\n"
        "        body = captured\n"
        "        return body\n"
        "    async def agen(x):\n"
        "        yield x\n"
        "    return gen, coro, agen, (value for value in captured)\n"
    )
    gen = SimpleTIRGenerator(module_name="stateful_locals_layout")
    gen.visit(gen.prepare_source(source))
    ops = [op for func in gen.to_json()["functions"] for op in func["ops"]]
    kinds = {op.get("kind") for op in ops}
    assert not kinds & {"gen_locals_register", "asyncgen_locals_register"}
    registrations = [op for op in ops if op.get("kind") == "stateful_locals_register"]
    task_kinds = {
        op["s_value"]: op["task_kind"]
        for op in ops
        if op.get("kind") in {"func_new", "func_new_closure"} and "task_kind" in op
    }
    registered = [op["s_value"] for op in registrations]
    # Every stateful callable, coroutines and generator expressions included,
    # publishes exactly one layout through the single registration op.
    assert sorted(registered) == sorted(task_kinds)
    assert all(len(op["args"]) == 2 for op in registrations)
    layouts = {
        symbol: gen.funcs_map[symbol]["stateful_locals_layout"] for symbol in registered
    }

    def by_parameters(names: tuple[str, ...]):
        matches = [
            (symbol, layout)
            for symbol, layout in layouts.items()
            if tuple(slot.name for slot in layout.slots if slot.parameter) == names
        ]
        assert len(matches) == 1, names
        return matches[0]

    symbol, layout = by_parameters(("x", "y", "rest", "k", "kw"))
    plan = gen.funcs_map[symbol]["stateful_frame_plan"]
    assert task_kinds[symbol] == "generator"
    assert [slot.offset for slot in layout.slots if slot.parameter] == [
        plan.async_locals_base + 8 * index for index in range(5)
    ]
    assert {slot.name for slot in layout.slots if slot.cell >= 0} == {"x", "body"}
    assert {slot.name for slot in layout.slots if not slot.parameter} == {
        "body",
        "inner",
    }
    assert layout.free_vars == ("captured",)
    assert layout.wire_layout() == (
        5,
        tuple(slot.offset for slot in layout.slots),
        tuple(slot.cell for slot in layout.slots),
        plan.async_closure_offset,
        None,
    )

    symbol, layout = by_parameters(("x", "k"))
    assert task_kinds[symbol] == "coroutine"
    assert layout.free_vars == ("captured",)
    assert [slot.name for slot in layout.slots if not slot.parameter] == ["body"]
    assert all(slot.cell == -1 for slot in layout.slots)

    symbol, layout = by_parameters(("x",))
    assert task_kinds[symbol] == "async_generator"
    assert layout.free_vars == ()
    assert layout.closure_offset is None

    symbol, layout = by_parameters((".0",))
    assert task_kinds[symbol] == "generator"
    assert layout.slots[0].name == ".0"


def test_stateful_locals_layout_is_the_constructor_payload_projection() -> None:
    from molt.frontend._types import GEN_CONTROL_SIZE
    from molt.frontend.sema.funcmeta import stateful_function_frame_plan
    from molt.compiler_analysis.python_function_kind import FunctionKind

    plan = stateful_function_frame_plan(
        kind=FunctionKind.GENERATOR,
        poll_symbol="opaque_poll",
        param_count=1,
        has_closure=False,
        gen_control_size=GEN_CONTROL_SIZE,
    )
    base = plan.async_locals_base
    layout = plan.public_locals_layout(
        public_slots=[("local", base + 8), ("x", base)],
        parameter_names=["x"],
        cell_names=["local"],
        free_vars=[],
    )
    assert layout.wire_names() == ("x", "local")
    assert layout.wire_layout() == (1, (base, base + 8), (-1, 0), None, None)
    with pytest.raises(ValueError, match="constructor payload"):
        plan.public_locals_layout(
            public_slots=[("x", base + 8)],
            parameter_names=["x"],
            cell_names=[],
            free_vars=[],
        )
    with pytest.raises(ValueError, match="closure slot"):
        plan.public_locals_layout(
            public_slots=[("x", base)],
            parameter_names=["x"],
            cell_names=[],
            free_vars=["free"],
        )


def test_stateful_scope_and_alias_hints_use_frame_plan_not_symbol_spelling() -> None:
    from molt.frontend._types import GEN_CONTROL_SIZE
    from molt.frontend.sema.funcmeta import stateful_function_frame_plan
    from molt.compiler_analysis.python_function_kind import FunctionKind

    gen = SimpleTIRGenerator(module_name="opaque_scope")
    gen.start_function("ordinary_poll", code_slots=_parameter_slots())
    assert not gen.is_async()
    for kind in (
        FunctionKind.GENERATOR,
        FunctionKind.ASYNC,
        FunctionKind.ASYNC_GENERATOR,
    ):
        target = f"opaque_body_{kind.value}"
        plan = stateful_function_frame_plan(
            kind=kind,
            poll_symbol=target,
            param_count=0,
            has_closure=False,
            gen_control_size=GEN_CONTROL_SIZE,
        )
        gen.start_function(
            target,
            params=["self"],
            compiler_params={"self"},
            stateful_frame_plan=plan,
        )
        assert gen.is_async()
        assert gen.funcs_map[target]["stateful_frame_plan"] is plan
        hint = plan.function_type_hint(64)
        gen.locals["source"] = MoltValue("source", type_hint=hint)
        alias = MoltValue("alias", type_hint="Any")
        # An unattested synthetic Name must not inherit a stale cached hint.
        gen._propagate_func_type_hint(alias, ast.Name(id="source", ctx=ast.Load()))
        assert alias.type_hint == "Any"
        source = "def owner(source):\n    return source\n"
        tree = ast.parse(source)
        read = next(
            node
            for node in ast.walk(tree)
            if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load)
        )
        gen.python_binding_index = analyze_source_bindings(source)
        assert gen._expression_has_invalidated_binding(read) is False
        gen._propagate_func_type_hint(alias, read)
        assert alias.type_hint == hint
        gen.current_func_name = "ordinary_poll"
        assert not gen.is_async()
        gen.current_func_name = target
        assert gen.is_async()


@pytest.mark.parametrize("target_python", [(3, 12), (3, 15)])
@pytest.mark.parametrize(
    "source",
    [
        "values = (value for value in (1, 2))\n",
        "def outer(captured):\n    return (captured + value for value in (1, 2))\n",
        "async def outer(values):\n    return (value async for value in values)\n",
    ],
)
def test_generator_expression_uses_shared_callable_and_code_authority(
    source: str,
    target_python: tuple[int, int],
) -> None:
    gen = SimpleTIRGenerator(module_name="genexpr_scope", target_python=target_python)
    gen.visit(gen.prepare_source(source))
    plans = [
        func["stateful_frame_plan"]
        for func in gen.funcs_map.values()
        if "stateful_frame_plan" in func
    ]
    assert plans
    ops = [op for func in gen.funcs_map.values() for op in func["ops"]]
    assert not any(op.kind in {"ASYNCGEN_NEW", "FN_PTR_CODE_SET"} for op in ops)
    ir = gen.to_json()
    (constructor,) = (
        op
        for func in ir["functions"]
        for op in func["ops"]
        if op.get("kind") == "alloc_task"
    )
    for plan in plans:
        assert plan.param_count == 1
        (definition,) = (
            op
            for op in ops
            if op.kind in {"FUNC_NEW", "FUNC_NEW_CLOSURE"}
            and op.args[0] == plan.poll_symbol
        )
        assert definition.metadata is not None
        assert (
            definition.metadata["task_kind"]
            == plan.callable_task_metadata(0)["task_kind"]
        )
        assert plan.poll_symbol in ir["code_slots"]
        assert any(
            op.kind == "CODE_SLOT_SET"
            and op.metadata is not None
            and op.metadata["code_symbol"] == plan.poll_symbol
            for op in ops
        )
        body = next(
            func for func in ir["functions"] if func["name"] == plan.poll_symbol
        )
        assert body["ops"][0] == {
            "kind": "trace_enter_slot",
            "s_value": plan.poll_symbol,
            "value": FRAME_ENTRY_STATEFUL,
        }
        if plan.poll_symbol == constructor["s_value"]:
            assert constructor["task_kind"] == definition.metadata["task_kind"]
            assert len(constructor["args"]) == (
                2 + int(plan.has_closure) + int(target_python >= (3, 15))
            )
            layout = gen.funcs_map[plan.poll_symbol]["stateful_locals_layout"]
            assert [slot.name for slot in layout.slots if slot.parameter] == [".0"]
            assert layout.prepared_iterator_offset == (
                plan.async_locals_base + 8 if target_python >= (3, 15) else None
            )


@pytest.mark.parametrize(
    "metadata",
    [
        {"task_kind": "generator"},
        {"task_closure_size": 16},
        {"task_kind": "unknown", "task_closure_size": 16},
        {"task_kind": "generator", "task_closure_size": True},
        {"task_kind": "generator", "task_closure_size": -1},
    ],
)
def test_function_task_definition_requires_complete_typed_layout(
    metadata: dict,
) -> None:
    gen = SimpleTIRGenerator()
    definition = MoltOp(
        kind="FUNC_NEW",
        args=["probe", 0],
        result=MoltValue("function"),
        metadata=metadata,
    )
    with pytest.raises(ValueError, match="function task definition"):
        gen.map_ops_to_json([definition], function_name="probe")


@pytest.mark.parametrize(
    ("declaration", "symbol"),
    [
        ("molt_operator_inv", "molt_operator_invert"),
        ("molt_binascii_hexlify", "molt_binascii_b2a_hex"),
        ("molt_binascii_unhexlify", "molt_binascii_a2b_hex"),
    ],
)
def test_intrinsic_alias_preserves_declaration_and_canonical_executable(
    declaration: str, symbol: str
) -> None:
    gen = SimpleTIRGenerator(module_name="intrinsic_alias_probe")
    gen.visit(
        gen.prepare_source(
            "from _intrinsics import require_intrinsic\n"
            f"alias = require_intrinsic({declaration!r})\n"
        )
    )
    functions = gen.to_json()["functions"]
    ops = [op for function in functions for op in function["ops"]]
    (callable_op,) = [
        op
        for op in ops
        if op["kind"] == "builtin_func" and op.get("builtin_name") == declaration
    ]
    assert callable_op["s_value"] == symbol
    assert callable_op["value"] == 1
    (name_op,) = [op for op in ops if op.get("out") == callable_op["args"][0]]
    assert name_op["kind"] == "const_str"
    assert name_op["s_value"] == declaration


def test_intrinsic_lowering_uses_isolated_python_package_without_runtime_sources(
    tmp_path: Path,
) -> None:
    package = tmp_path / "molt"
    shutil.copytree(
        Path(__file__).resolve().parents[1] / "src/molt",
        package,
        ignore=shutil.ignore_patterns("__pycache__", "*.pyc", "*.pyo", "*.pyi", "*.rs"),
    )
    assert not (package / "_intrinsics.pyi").exists()
    assert not (tmp_path / "runtime").exists()
    script = r"""
import ast
import os
from pathlib import Path
import sys

root = Path(sys.argv[1]).resolve()
sys.path.insert(0, str(root))
os.environ["MOLT_SOURCE_ROOT"] = str(root)

def refuse_runtime_source_reads(event, arguments):
    if event == "open" and isinstance(arguments[0], (str, bytes, os.PathLike)):
        path = os.fsdecode(arguments[0])
        if path.endswith((".rs", ".pyi")):
            raise AssertionError(f"frontend reopened runtime/stub source: {path}")

sys.addaudithook(refuse_runtime_source_reads)
from molt import frontend
from molt._intrinsic_symbols import INTRINSIC_SIGNATURES
from molt._wasm_abi_generated import wasm_import_signature
from molt.frontend._types import _intrinsic_signature, _intrinsic_arity_exact
from molt.frontend.diagnostics import FrontendRejection

assert Path(frontend.__file__).resolve().is_relative_to(root / "molt"), frontend.__file__
for name, arity in (("molt_len", 1), ("molt_print_builtin", 5)):
    assert name not in INTRINSIC_SIGNATURES
    assert _intrinsic_signature(name) == (name, arity)
    assert _intrinsic_arity_exact(name) == arity
assert _intrinsic_signature("molt_runtime_active_runtime") == ("molt_runtime_active_runtime", 0)
assert _intrinsic_arity_exact("molt_runtime_active_runtime") == 0
assert _intrinsic_signature("not_manifested") is None
assert _intrinsic_arity_exact("not_manifested") is None
# The wider WASM import registry is not callable intrinsic membership.
assert wasm_import_signature("molt_alloc") is not None
assert _intrinsic_signature("molt_alloc") is None

aliases = {
    "molt_operator_inv": "molt_operator_invert",
    "molt_binascii_hexlify": "molt_binascii_b2a_hex",
    "molt_binascii_unhexlify": "molt_binascii_a2b_hex",
}
for declaration, symbol in aliases.items():
    generator = frontend.SimpleTIRGenerator(module_name="isolated_intrinsics")
    generator.visit(ast.parse(
        "from _intrinsics import require_intrinsic\n"
        f"alias = require_intrinsic({declaration!r})\n"
    ))
    ops = [op for function in generator.to_json()["functions"] for op in function["ops"]]
    assert _intrinsic_signature(declaration) == (symbol, 1)
    (callable_op,) = [op for op in ops if op["kind"] == "builtin_func"
                     and op.get("builtin_name") == declaration]
    assert callable_op["s_value"] == symbol
    assert callable_op["value"] == 1
    (name_op,) = [op for op in ops if op.get("out") == callable_op["args"][0]]
    assert name_op["kind"] == "const_str"
    assert name_op["s_value"] == declaration

for name in ("not_manifested", "molt_alloc"):
    try:
        generator._emit_intrinsic_function(name)
    except KeyError as error:
        assert error.args == (name,)
    else:
        raise AssertionError(f"unregistered intrinsic admitted: {name}")
try:
    generator._emit_intrinsic_function("molt_dict_getitem_borrowed")
except FrontendRejection as error:
    assert "raw non-callable ABI" in str(error)
else:
    raise AssertionError("borrowed raw ABI published as a callable")
for name, module in tuple(sys.modules.items()):
    if name == "molt" or name.startswith("molt."):
        filename = getattr(module, "__file__", None)
        if filename is not None:
            assert Path(filename).resolve().is_relative_to(root / "molt"), filename
print("isolated intrinsic authority passed")
"""
    result = run_guarded_test_process(
        # Skip site startup so editable-install hooks cannot preload the checkout.
        [sys.executable, "-I", "-S", "-B", "-c", script, str(tmp_path)],
        cwd=tmp_path,
        timeout=60,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    assert result.stdout.strip() == "isolated intrinsic authority passed"


def test_frontend_intrinsic_function_objects_use_runtime_default_authority() -> None:
    source = (
        "from _intrinsics import require_intrinsic as _require_intrinsic\n"
        "from _intrinsics import load_intrinsic, runtime_active\n"
        "length_hint = _require_intrinsic('molt_operator_length_hint')\n"
    )
    gen = SimpleTIRGenerator(module_name="intrinsic_defaults_probe")
    gen.visit(gen.prepare_source(source))
    ops = [op for func in gen.funcs_map.values() for op in func["ops"]]
    handles = {
        op.args[0]: (op.args[1], op.result) for op in ops if op.kind == "BUILTIN_FUNC"
    }
    for name, arity in {
        "molt_require_intrinsic_runtime": 2,
        "molt_load_intrinsic_runtime": 2,
        "molt_runtime_active_runtime": 0,
        "molt_operator_length_hint": 2,
    }.items():
        assert handles[name][0] == arity
    assert not any(
        op.kind == "SETATTR_GENERIC_OBJ"
        and op.args[1] in {"__defaults__", "__kwdefaults__"}
        for op in ops
    ), "native callable construction must not mutate its public attributes"


@pytest.mark.parametrize(
    ("name", "runtime_name"), [("open", "molt_open_builtin"), ("len", "molt_len")]
)
def test_python_builtin_func_serializes_public_lookup_without_metadata_mutation(
    name: str, runtime_name: str
) -> None:
    gen = SimpleTIRGenerator(module_name="open_builtin_metadata_probe")
    # Public references acquire the namespace binding. Its provider published
    # metadata already; a user replacement must not receive builtin metadata.
    value = gen._emit_builtin_function(name)
    assert value.type_hint == "Any"
    gen._emit_function_exception_handler()
    main_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "molt_main"
    )
    const_str = {
        op["out"]: op["s_value"]
        for op in main_ops
        if op.get("kind") == "const_str"
        and isinstance(op.get("out"), str)
        and isinstance(op.get("s_value"), str)
    }
    builtin_ops = [
        op
        for op in main_ops
        if op.get("kind") == "builtin_func" and op.get("builtin_name") == name
    ]
    assert len(builtin_ops) == 1
    builtin = builtin_ops[0]
    assert builtin["s_value"] == runtime_name
    assert len(builtin.get("args") or []) == 1
    assert const_str[builtin["args"][0]] == name
    assert not any(
        op.get("kind") == "function_init_compiled" and op["args"][0] == builtin["out"]
        for op in main_ops
    ), "a public lookup cannot overwrite the resolved object's metadata"


@pytest.mark.parametrize("public_lookup", [True, False])
@pytest.mark.parametrize(
    ("expression", "expanded"),
    [("probe([1])", False), ("probe(value=[1])", False), ("probe(*[[1]])", True)],
)
def test_public_builtin_source_calls_keep_custody_while_runtime_references_borrow(
    public_lookup: bool, expression: str, expanded: bool
) -> None:
    class ProbeReference(SimpleTIRGenerator):
        def visit_Name(self, node):
            if node.id == "probe" and isinstance(node.ctx, ast.Load):
                if public_lookup:
                    return self._emit_builtin_function("len")
                return self._emit_runtime_function("molt_len", 1)
            return super().visit_Name(node)

        def visit_Call(self, node):
            result = super().visit_Call(node)
            if isinstance(node.func, ast.Name) and node.func.id == "probe":
                self.probe_result = result
            return result

    # Both references declare the same machine entry. Only the public lookup
    # can produce a replacement Python callable that adopts source operands.
    # Run the source-call visitor and serialization, including builder forms.
    generator = ProbeReference(module_name="builtin_source_custody")
    generator.visit(generator.prepare_source(expression))
    result = generator.probe_result
    ops = next(
        function["ops"]
        for function in generator.to_json()["functions"]
        if function["name"] == "molt_main"
    )
    (reference,) = [
        op
        for op in ops
        if op["kind"] == "builtin_func" and op.get("s_value") == "molt_len"
    ]
    assert reference["builtin_name"] == ("len" if public_lookup else "molt_len")
    (call,) = [op for op in ops if op.get("out") == result.name]
    assert call["kind"] in {"call_func", "call_bind", "call_indirect", "call_keywords"}
    assert call["args"][0] == reference["out"]
    if public_lookup:
        expected = ["transferred"] * len(call["args"])
        if expanded:
            expected[0] = "borrowed"
        assert call["argument_custody"] == expected
    else:
        assert "argument_custody" not in call


def test_non_phi_or_with_call_avoids_list_cell_result_plumbing() -> None:
    source = (
        "def left():\n"
        "    return None\n"
        "def f():\n"
        "    values = left() or (1, 2, 3)\n"
        "    return values\n"
    )
    gen = SimpleTIRGenerator(module_name="partner_boolop", enable_phi=False)
    gen.visit(gen.prepare_source(source))
    func_ops = gen.funcs_map["py.partner_boolop.f"]["ops"]
    kinds = [op.kind for op in func_ops]
    assert "LIST_NEW" not in kinds
    assert "STORE_INDEX" not in kinds
    assert "INDEX" not in kinds


def test_non_phi_and_with_call_avoids_list_cell_result_plumbing() -> None:
    source = (
        "def left():\n"
        "    return 1\n"
        "def right():\n"
        "    return 2\n"
        "def f():\n"
        "    values = left() and right()\n"
        "    return values\n"
    )
    gen = SimpleTIRGenerator(module_name="partner_boolop", enable_phi=False)
    gen.visit(gen.prepare_source(source))
    func_ops = gen.funcs_map["py.partner_boolop.f"]["ops"]
    kinds = [op.kind for op in func_ops]
    assert "LIST_NEW" not in kinds
    assert "STORE_INDEX" not in kinds
    assert "INDEX" not in kinds


def test_try_wrapped_return_avoids_list_return_slot_in_sync_function() -> None:
    source = (
        "from _intrinsics import require_intrinsic as r\n"
        "def safe(name, default=None, _ri=r):\n"
        "    try:\n"
        "        fn = _ri(name)\n"
        "        if callable(fn):\n"
        "            return fn\n"
        "    except (RuntimeError, TypeError):\n"
        "        pass\n"
        "    if default is not None:\n"
        "        return default\n"
        "    return lambda: None\n"
    )
    ir = compile_to_tir(source)
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.safe"
    )
    kinds = [op["kind"] for op in func_ops]
    assert "list_new" not in kinds
    assert "store_index" not in kinds
    assert "index" not in kinds


def test_nested_listcomp_function_does_not_capture_comprehension_target() -> None:
    source = (
        "def outer():\n"
        "    data = ('a', 'b')\n"
        "    def inner(kw):\n"
        "        return [kw.get(name) for name in data]\n"
    )
    gen = SimpleTIRGenerator()
    gen.visit(gen.prepare_source(source))
    ir = gen.to_json()
    outer_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.outer"
    )
    data_literal_var = next(
        op["out"] for op in outer_ops if op.get("s_value") == "molt_module_constant"
    )
    _shared_tuple(gen, source, outer_ops, data_literal_var, ("a", "b"))
    data_cell_var = next(
        op["args"][0]
        for op in outer_ops
        if op.get("kind") == "call"
        and op.get("s_value") == "molt_cell_set"
        and op.get("args", [None, None])[1] == data_literal_var
    )
    producers = {op["out"]: op for op in outer_ops if "out" in op}
    published_cell = producers[data_cell_var]
    assert published_cell["kind"] == "frame_home_cell"
    allocation = producers[published_cell["args"][0]]
    assert allocation["kind"] == "call"
    assert allocation["s_value"] == "molt_cell_new"
    for idx, op in enumerate(outer_ops):
        if op["kind"] != "func_new_closure" or op.get("s_value") != "py.__main__.inner":
            continue
        closure_tuple_var = op["args"][0]
        tuple_op = next(
            candidate
            for candidate in outer_ops[:idx]
            if candidate.get("kind") == "tuple_new"
            and candidate.get("out") == closure_tuple_var
        )
        assert tuple_op["args"] == [data_cell_var]
        break
    else:
        raise AssertionError("missing inner func_new_closure")


@pytest.mark.parametrize(
    ("parameters", "returned", "cellvars", "freevars"),
    [
        (
            "parameter",
            "parameter, local",
            ("parameter", "local"),
            ("local", "parameter"),
        ),
        (
            "z, a, /, *args, k, **kwargs",
            "z, a, args, k, kwargs, local",
            ("z", "a", "k", "args", "kwargs", "local"),
            ("a", "args", "k", "kwargs", "local", "z"),
        ),
    ],
)
def test_closure_tuple_and_code_metadata_share_one_name_order(
    parameters: str,
    returned: str,
    cellvars: tuple[str, ...],
    freevars: tuple[str, ...],
) -> None:
    ir = compile_to_tir(
        f"def outer({parameters}):\n"
        "    local = 1\n"
        "    def inner():\n"
        f"        return {returned}\n"
        "    return inner\n"
    )
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )
    outer_definition = next(
        op
        for op in main_ops
        if op.get("kind") == "func_new" and op.get("s_value", "").endswith("outer")
    )
    outer_ops = next(
        func["ops"]
        for func in ir["functions"]
        if func["name"] == outer_definition["s_value"]
    )
    inner_definition = next(
        op
        for op in outer_ops
        if op.get("kind") == "func_new_closure"
        and op.get("s_value", "").endswith("inner")
    )

    def declaration_for(ops: list[SimpleIROp], definition: SimpleIROp) -> Declaration:
        producers = {op["out"]: op for op in ops if "out" in op}
        metadata = next(
            op
            for op in ops
            if op.get("kind") == "function_init_compiled"
            and op["args"][0] == definition["out"]
        )
        return compiled_declaration(bytes(producers[metadata["args"][4]]["bytes"]))

    outer_declaration = declaration_for(main_ops, outer_definition)
    inner_declaration = declaration_for(outer_ops, inner_definition)
    assert outer_declaration.freevars == ()
    assert outer_declaration.cellvars == cellvars
    assert inner_declaration.freevars == freevars
    assert inner_declaration.cellvars == ()

    producers = {op["out"]: op for op in outer_ops if "out" in op}
    closure = producers[inner_definition["args"][0]]
    assert closure["kind"] == "tuple_new"
    assert len(closure["args"]) == len(freevars)
    cells = [producers[value] for value in closure["args"]]
    assert all(cell["kind"] == "frame_home_cell" for cell in cells)
    assert len({cell["value"] for cell in cells}) == len(freevars)
    assert all(
        producers[cell["args"][0]]["kind"] == "call"
        and producers[cell["args"][0]]["s_value"] == "molt_cell_new"
        for cell in cells
    )


@pytest.mark.parametrize("local", [False, True])
def test_imported_class_ctor_avoids_cross_module_name_collision(local: bool) -> None:
    # Model the collision lane explicitly: compiler metadata says "Path" points
    # at zipfile._path.Path.__init__, while source imports Path from pathlib.
    zip_path = ClassId("zipfile._path", "Path")
    known_classes = {
        zip_path: class_model(
            zip_path,
            size=24,
            module_level=True,
            members={
                "__init__": plain_method("zipfile__path__Path___init__", params=2)
            },
        )
    }
    # A function's private fast local keeps the imported value across the
    # call's callbacks only while no frame-locals writer exists (HF-901).
    gen = SimpleTIRGenerator(
        namespace_premise=WHOLE_PROGRAM if local else None,
        known_classes=known_classes,
    )
    source = "from pathlib import Path\nPath('x')\n"
    if local:
        source = "def probe():\n" + indent(source, "    ")
    gen.namespace_own_writes = rust_own_namespace_writes(source)
    gen.visit(gen.prepare_source(source))
    ir = gen.to_json()
    main_ops = next(
        func["ops"]
        for func in ir["functions"]
        if func["name"] == ("py.__main__.probe" if local else "molt_main")
    )
    const_str: dict[str, str] = {
        op["out"]: op["s_value"]
        for op in main_ops
        if op.get("kind") == "const_str" and isinstance(op.get("out"), str)
    }
    imported_path_values = {
        op["out"]
        for op in main_ops
        if op.get("kind") == "module_import_from"
        and len(op.get("args") or []) == 2
        and const_str.get(op["args"][1]) == "Path"
    }
    path_class_vars = {
        op["out"]
        for op in main_ops
        if op.get("kind") == "module_get_global"
        and len(op.get("args") or []) == 2
        and const_str.get(op["args"][1]) == "Path"
    }
    assert imported_path_values, "expected from-import to materialize pathlib.Path"
    # Module publication may release a callback-populated old Path and reload
    # its replacement; a private fast local retains the imported value.
    path_call_targets = (
        _local_import_reads(main_ops, "Path", imported_path_values)
        if local
        else path_class_vars
    )
    assert path_call_targets, "expected pathlib.Path imported value in lowered main ops"
    supplied = _positional_call(main_ops, path_call_targets, 1)["args"][1:]
    assert len(supplied) == 1
    assert const_str[supplied[0]] == "x"
    assert all(
        op.get("s_value") != "py.zipfile.path.Path___init__"
        for op in main_ops
        if op.get("kind") == "call"
    ), "main lowering should not hardwire zipfile._path.Path.__init__ for pathlib.Path"


def test_imported_exception_class_ctor_uses_imported_class_value() -> None:
    axis_error = ClassId("numpy.exceptions", "AxisError")
    known_classes = {
        axis_error: class_model(
            axis_error,
            size=0,
            module_level=True,
            linearization=(
                axis_error,
                BuiltinClass("ValueError"),
                BuiltinClass("Exception"),
                BuiltinClass("BaseException"),
                OBJECT_CLASS,
            ),
        )
    }
    gen = SimpleTIRGenerator(
        module_name="scipy._lib._util",
        known_modules={"numpy.exceptions", "scipy._lib._util"},
        known_classes=known_classes,
        direct_call_modules={"scipy._lib._util"},
        module_body_selection=ModuleBodySelection.from_requested_roots(
            {"normalize_axis_index"}
        ),
    )
    gen.visit(
        gen.prepare_source(
            "from numpy.exceptions import AxisError\n\n"
            "def normalize_axis_index(axis, ndim):\n"
            "    raise AxisError('bad')\n"
        )
    )
    ir = gen.to_json()
    func_ops = next(
        func["ops"]
        for func in ir["functions"]
        if func["name"] == "py.scipy._lib._util.normalize_axis_index"
    )

    call = _positional_call(
        func_ops, _module_attr_accesses(func_ops, "module_get_global", "AxisError"), 1
    )
    argument = next(op for op in func_ops if op.get("out") == call["args"][1])
    assert argument["kind"] == "const_str" and argument["s_value"] == "bad"
    prepared = next(
        op for op in func_ops if op.get("s_value") == "molt_exception_prepare_raise"
    )
    assert len(prepared["args"]) == 2 and prepared["args"][0] == call["out"]
    cause = next(op for op in func_ops if op.get("out") == prepared["args"][1])
    assert cause["kind"] == "missing", "implicit cause must retain the missing sentinel"
    assert any(
        op.get("kind") == "raise" and op.get("args") == [prepared["out"]]
        for op in func_ops
    )
    assert not any(op["kind"].startswith("exception_new") for op in func_ops)


def test_imported_uppercase_constructor_uses_live_binding_outside_module_scope() -> (
    None
):
    gen = SimpleTIRGenerator(
        module_name="scipy._lib._util",
        known_modules={"scipy._lib._util"},
        direct_call_modules={"scipy._lib._util"},
        module_body_selection=ModuleBodySelection.from_requested_roots(
            {"normalize_axis_index"}
        ),
    )
    gen.visit(
        gen.prepare_source(
            "from numpy.exceptions import AxisError\n\n"
            "def normalize_axis_index(axis, ndim):\n"
            "    raise AxisError('bad')\n"
        )
    )
    ir = gen.to_json()
    func_ops = next(
        func["ops"]
        for func in ir["functions"]
        if func["name"] == "py.scipy._lib._util.normalize_axis_index"
    )

    call = _positional_call(
        func_ops, _module_attr_accesses(func_ops, "module_get_global", "AxisError"), 1
    )
    argument = next(op for op in func_ops if op.get("out") == call["args"][1])
    assert argument["kind"] == "const_str" and argument["s_value"] == "bad"
    prepared = next(
        op for op in func_ops if op.get("s_value") == "molt_exception_prepare_raise"
    )
    assert len(prepared["args"]) == 2 and prepared["args"][0] == call["out"]
    cause = next(op for op in func_ops if op.get("out") == prepared["args"][1])
    assert cause["kind"] == "missing", "implicit cause must retain the missing sentinel"
    assert any(
        op.get("kind") == "raise" and op.get("args") == [prepared["out"]]
        for op in func_ops
    )
    assert all(
        not (op.get("kind") == "call" and op.get("s_value") == "AxisError")
        for op in func_ops
    )


def test_imported_known_vararg_function_call_uses_live_published_value() -> None:
    gen = SimpleTIRGenerator(
        known_modules={"typing"},
        stdlib_allowlist={"typing"},
        module_functions={
            "typing": {
                "TypeVar": module_function(
                    "TypeVar", parameter_count=1, variadic=True, unambiguous_symbol=True
                )
            }
        },
    )
    gen.visit(gen.prepare_source("from typing import TypeVar\nT = TypeVar('T')\n"))
    main_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "molt_main"
    )
    const_str = {
        op["out"]: op["s_value"]
        for op in main_ops
        if op.get("kind") == "const_str" and isinstance(op.get("out"), str)
    }
    imported_typevar_values = {
        op["out"]
        for op in main_ops
        if op.get("kind") == "module_import_from"
        and len(op.get("args") or []) == 2
        and const_str.get(op["args"][1]) == "TypeVar"
    }
    assert imported_typevar_values, "expected from-import to materialize TypeVar"
    publications = [
        op
        for op in main_ops
        if op.get("kind") == "module_set_attr"
        and op["args"][2] in imported_typevar_values
        and const_str.get(op["args"][1]) == "TypeVar"
    ]
    assert len(publications) == 1, "the imported binding must publish exactly once"
    module, key, _ = publications[0]["args"]
    imported_typevar_loads = {
        op["out"]
        for op in main_ops
        if op.get("kind") == "module_get_global"
        and op["args"][0] == module
        and const_str.get(op["args"][1]) == const_str[key]
    }
    # Equal source keys need not share a frontend SSA literal: Rust GVN owns
    # literal sharing. The live binding still belongs to this exact module.
    assert imported_typevar_loads, (
        "calls must observe the live published module binding"
    )
    supplied = _bound_positional_args(main_ops, imported_typevar_loads)
    assert len(supplied) == 1
    assert const_str[supplied[0]] == "T"


@pytest.mark.parametrize("version", [(3, 12), (3, 13), (3, 14)])
def test_locals_calls_share_live_frame_custody_for_every_target(
    version: tuple[int, int],
) -> None:
    gen = SimpleTIRGenerator(target_python=version)
    gen.visit(
        gen.prepare_source(
            "def f():\n    a = locals()\n    b = locals()\n    return a is b\n"
        )
    )
    ops = next(
        function["ops"]
        for function in gen.to_json()["functions"]
        if function["name"].endswith(".f")
    )
    # Snapshot policy belongs to the invoked builtin's runtime target, not a
    # duplicated frontend dictionary allocation path. The name can be rebound.
    lookups = _module_attr_accesses(ops, "module_get_global", "locals")
    assert len(lookups) == 2
    for target in lookups:
        _positional_call(ops, {target}, 0)
    # A synchronous frame's bindings are its homes, which the builtin reads:
    # the frontend allocates no locals cache and mirrors no store into one.
    assert not any(op["kind"] in ("dict_new", "frame_locals_set") for op in ops)


@pytest.mark.parametrize(
    "source",
    [
        "def f(mapping, tail):\n    return dict(**mapping, value=tail())\n",
        "def f(mapping, tail):\n    result = {}\n    result.update(**mapping, value=tail())\n    return result\n",
        "def f(mapping, tail):\n    class Result(**mapping, value=tail()):\n        pass\n    return Result\n",
    ],
)
def test_keyword_merge_consumers_share_argument_assembly(source: str) -> None:
    gen = SimpleTIRGenerator()
    gen.visit(gen.prepare_source(source))
    kinds = {
        op["kind"] for function in gen.to_json()["functions"] for op in function["ops"]
    }
    assert "callargs_expand_kwstar" in kinds
    assert "dict_update_kwstar" not in kinds


def _counter_known_classes() -> dict[ClassId, ClassModel]:
    counter = ClassId("collections", "Counter")
    return {
        counter: ClassModel(
            class_id=counter,
            binding_name="Counter",
            bases=(OBJECT_CLASS,),
            linearization=(counter, OBJECT_CLASS),
            layout=InstanceLayout((Field("_handle", 0, None),), 8, None),
            module_level=True,
            definition_exposed=False,
            binding_proven=False,
            custom_metaclass=False,
            decorated=False,
            layout_version=0,
            members=(),
            possible_data_descriptors=frozenset(),
            dataclass=None,
            constructor=ConstructorRefusal(
                "the class is defined in module collections"
            ),
        )
    }


def test_imported_counter_list_constructor_uses_global_binding_path() -> None:
    gen = SimpleTIRGenerator(
        known_classes=_counter_known_classes(),
        known_modules={"collections"},
        stdlib_allowlist={"collections"},
    )
    gen.visit(
        gen.prepare_source(
            "from collections import Counter\n"
            'words = "a b a".split()\n'
            "c = Counter(words)\n"
        )
    )
    main_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "molt_main"
    )

    counter_global_values = _module_attr_accesses(
        main_ops, "module_get_global", "Counter"
    )
    call = _positional_call(main_ops, counter_global_values, 1)
    assert call["args"][1] in _module_attr_accesses(
        main_ops, "module_get_global", "words"
    )
    assert all(
        not (
            op.get("kind") == "builtin_func"
            and op.get("s_value") == "molt_counter_from_iterable"
        )
        for op in main_ops
    )
    assert all(op.get("kind") != "object_new_bound" for op in main_ops)


@pytest.mark.parametrize("from_import", [False, True])
def test_local_counter_constructor_and_index_use_live_python_protocol(
    from_import: bool,
) -> None:
    gen = SimpleTIRGenerator(
        namespace_premise=WHOLE_PROGRAM,
        known_classes=_counter_known_classes(),
        known_modules={"collections"},
        stdlib_allowlist={"collections"},
    )
    import_stmt = (
        "from collections import Counter" if from_import else "import collections"
    )
    target = "Counter" if from_import else "collections.Counter"
    gen.namespace_own_writes = rust_own_namespace_writes(
        (
            f"def probe():\n    {import_stmt}\n"
            f"    c = {target}(['a', 'b', 'a'])\n    return c['a']\n"
        )
    )
    gen.visit(
        gen.prepare_source(
            f"def probe():\n    {import_stmt}\n"
            f"    c = {target}(['a', 'b', 'a'])\n    return c['a']\n"
        )
    )
    ops = next(
        fn["ops"]
        for fn in gen.to_json()["functions"]
        if fn["name"] == "py.__main__.probe"
    )
    assert any(
        op["kind"] == ("call_func" if from_import else "call_loaded_method")
        for op in ops
    )
    assert any(op["kind"] == "index" for op in ops)
    assert not any(op["kind"] == "object_new_bound" for op in ops)
    assert not any(op.get("s_value") == "_handle" for op in ops)


@pytest.mark.parametrize(
    ("module", "member"),
    [("sys", "_getframe"), ("helpers", "exported"), ("molt", "spawn")],
)
@pytest.mark.parametrize("from_import", [False, True])
@pytest.mark.parametrize("definition_facts", [None, {}])
def test_imported_callable_requires_source_definition_for_code_symbol(
    module: str, member: str, from_import: bool, definition_facts: dict | None
) -> None:
    gen = SimpleTIRGenerator(
        namespace_premise=WHOLE_PROGRAM,
        known_modules={module},
        direct_call_modules={module},
        stdlib_allowlist={module},
        module_functions={} if definition_facts is None else {module: definition_facts},
    )
    source = (
        f"from {module} import {member} as published\nreturn published(0)\n"
        if from_import
        else f"import {module} as published\nreturn published.{member}(0)\n"
    )
    gen.namespace_own_writes = rust_own_namespace_writes(
        "def probe():\n" + indent(source, "    ")
    )
    gen.visit(gen.prepare_source("def probe():\n" + indent(source, "    ")))
    ops = next(
        fn["ops"]
        for fn in gen.to_json()["functions"]
        if fn["name"] == "py.__main__.probe"
    )
    # A compiled module does not establish a definition for this member.
    assert not any(op["kind"] == "call_guarded" for op in ops)
    assert not any(op.get("s_value") == f"py.{module}.{member}" for op in ops)
    assert any(op["kind"] in {"call_func", "call_loaded_method"} for op in ops)


@pytest.mark.parametrize("member", ["run", "sleep"])
@pytest.mark.parametrize("compiled", [False, True])
def test_imported_callable_hint_respects_link_partition(
    member: str, compiled: bool
) -> None:
    gen = SimpleTIRGenerator(
        namespace_premise=WHOLE_PROGRAM,
        known_modules={"asyncio"},
        direct_call_modules={"asyncio"} if compiled else set(),
        stdlib_allowlist={"asyncio"},
        module_functions={
            "asyncio": {member: module_function(member, parameter_count=1)}
        },
    )
    # A closure still consumes the frontend's link-partition hints. Direct
    # frames publish the actual callable to the shared TIR binding pass.
    source = (
        "def probe(value):\n"
        "    def argument(): return value\n"
        f"    from asyncio import {member} as published\n"
        "    alias = published\n"
        "    return alias(value)\n"
    )
    gen.namespace_own_writes = rust_own_namespace_writes(source)
    gen.visit(gen.prepare_source(source))
    ops = gen.funcs_map["py.__main__.probe"]["ops"]
    guarded = [op for op in ops if op.kind == "CALL_GUARDED"]
    assert bool(guarded) is compiled
    if compiled:
        assert len(guarded) == 1
        assert guarded[0].metadata == {
            "target": f"py.asyncio.{member}",
            "argument_custody": ["transferred", "transferred"],
        }
    else:
        assert any(op.kind == "CALL_FUNC" for op in ops)


@pytest.mark.parametrize(
    ("source", "calls", "stable_binding"),
    [
        # Self-recursion reads the live global for each call.
        ("def fib(n):\n    return n if n < 2 else fib(n - 1) + fib(n - 2)\n", 2, True),
        # Rebinding changes what the retained function calls.
        ("def fib(n):\n    return fib(n - 1)\nfib = abs\n", 1, False),
    ],
)
def test_global_function_read_calls_the_live_global(
    source: str, calls: int, stable_binding: bool
) -> None:
    gen = SimpleTIRGenerator()
    gen.visit(gen.prepare_source(source))
    ops = next(
        fn["ops"] for fn in gen.to_json()["functions"] if fn["name"].endswith(".fib")
    )
    reads = _module_attr_accesses(ops, "module_get_global", "fib")
    assert len(reads) == calls
    for read in reads:
        call = _positional_call(ops, {read}, 1)
        assert ops.index(next(op for op in ops if op.get("out") == read)) < ops.index(
            call
        )
    # CPython supplies the independent result for a retained function object
    # after the rest of its module runs. Calling its old code directly after
    # the rebind would recurse rather than invoke the new global value.
    oracle = ast.parse(source)
    namespace = {}
    exec(
        compile(ast.Module(oracle.body[:1], type_ignores=[]), "<oracle>", "exec"),
        namespace,
    )
    retained = namespace["fib"]
    exec(
        compile(ast.Module(oracle.body[1:], type_ignores=[]), "<oracle>", "exec"),
        namespace,
    )
    assert retained(6 if stable_binding else -3) == (8 if stable_binding else 4)


def test_decorated_function_candidate_retains_the_live_callable() -> None:
    gen = SimpleTIRGenerator(module_name="app")
    gen.visit(
        gen.prepare_source("""def decorate(original):
    def replacement(value):
        return value + 1
    return replacement

@decorate
def source(value):
    return value + 2

def probe(value):
    return source(value)
""")
    )
    ops = next(
        fn["ops"] for fn in gen.to_json()["functions"] if fn["name"] == "py.app.probe"
    )
    (lookup,) = _module_attr_accesses(ops, "module_get_global", "source")
    call = _positional_call(ops, {lookup}, 1)
    assert call["args"][1] in _local_reads(ops, "value")
    assert not any(
        op["kind"] == "call" and op.get("s_value") == "py.app.source" for op in ops
    )


def test_stdlib_direct_call_requires_lowered_target_module() -> None:
    gen = SimpleTIRGenerator(
        namespace_premise=WHOLE_PROGRAM,
        module_name="collections",
        known_modules={"collections"},
        stdlib_allowlist={"collections", "copy"},
        module_functions={
            "copy": {
                "copy": module_function(
                    "copy", parameter_count=1, unambiguous_symbol=True
                )
            }
        },
    )
    gen.namespace_own_writes = rust_own_namespace_writes(
        (
            "def userdict_copy(self):\n"
            "    import copy as _copy\n"
            "    return _copy.copy(self)\n"
        )
    )
    gen.visit(
        gen.prepare_source(
            "def userdict_copy(self):\n"
            "    import copy as _copy\n"
            "    return _copy.copy(self)\n"
        )
    )
    func_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "py.collections.userdict_copy"
    )

    assert not any(
        op.get("kind") in {"call", "call_guarded"}
        and op.get("s_value") == "py.copy.copy"
        for op in func_ops
    )
    _statement_import(func_ops, "copy")
    (lookup,) = [
        op for op in func_ops if op["kind"] == "load_method" and op["s_value"] == "copy"
    ]
    (call,) = [op for op in func_ops if op["kind"] == "call_loaded_method"]
    assert call["args"][:2] == [lookup["var"], lookup["out"]]
    assert call["args"][2] in _local_reads(func_ops, "self")


def test_stdlib_lowered_target_guards_the_actual_imported_callable() -> None:
    gen = SimpleTIRGenerator(
        namespace_premise=WHOLE_PROGRAM,
        module_name="collections",
        known_modules={"collections", "copy"},
        stdlib_allowlist={"collections", "copy"},
        direct_call_modules={"copy"},
        module_functions={
            "copy": {
                "copy": module_function(
                    "copy", parameter_count=1, unambiguous_symbol=True
                )
            }
        },
    )
    source = (
        "def userdict_copy(self):\n"
        "    def original(): return self\n"
        "    import copy as _copy\n"
        "    return _copy.copy(self)\n"
    )
    gen.namespace_own_writes = rust_own_namespace_writes(source)
    gen.visit(gen.prepare_source(source))
    func_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "py.collections.userdict_copy"
    )

    (guarded,) = (
        op
        for op in func_ops
        if op.get("kind") == "call_guarded" and op.get("s_value") == "py.copy.copy"
    )
    assert len(guarded["args"]) == 2
    assert not any(
        op.get("kind") == "call" and op.get("s_value") == "py.copy.copy"
        for op in func_ops
    )
    assert all(op.get("kind") not in {"call_bind", "callargs_new"} for op in func_ops)


def _assert_stateful_callable_call(ops: list[dict], supplied_args: int) -> dict:
    # A module attribute call is CPython's method-form load and the loaded call,
    # which carries the pair's self_or_null before the arguments.
    calls = [op for op in ops if op.get("kind") in {"call_func", "call_loaded_method"}]
    assert len(calls) == 1, ops
    call = calls[0]
    leading = 2 if call["kind"] == "call_loaded_method" else 1
    assert len(call.get("args") or []) == supplied_args + leading, call
    assert any(
        op.get("out") == call["args"][0] or op.get("var") == call["args"][0]
        for op in ops
    ), ops
    assert not any(
        op.get("kind") in {"alloc_task", "asyncgen_new", "function_closure_bits"}
        for op in ops
    ), ops
    return call


@pytest.mark.parametrize(
    "signature,slot",
    [
        ("*items", 0),
        ("first, /, second=None, *items", 2),
        ("*items, option=None", None),
        ("*items, **options", None),
    ],
)
def test_generator_definition_exposes_packable_vararg_slot(
    signature: str, slot: int | None
) -> None:
    ir = compile_to_tir(f"def stream({signature}):\n    yield items\n")
    (maker,) = (
        op
        for func in ir["functions"]
        for op in func["ops"]
        if op.get("task_kind") == "generator" and op["kind"] == "func_new"
    )
    assert maker.get("task_vararg_slot") == slot
    assert "direct_shape" not in maker


def test_imported_plain_generator_calls_actual_function() -> None:
    gen = SimpleTIRGenerator(
        known_modules={"tinygrad.engine.realize"},
        direct_call_modules={"tinygrad.engine.realize"},
        module_functions={
            "tinygrad.engine.realize": {
                "unwrap_multi": module_function(
                    "unwrap_multi",
                    kind=FunctionKind.GENERATOR,
                    parameter_count=1,
                    unambiguous_symbol=True,
                )
            }
        },
    )
    gen.visit(
        gen.prepare_source(
            "from tinygrad.engine.realize import unwrap_multi\n"
            "def run(items):\n"
            "    return unwrap_multi(items)\n"
        )
    )
    func_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"].endswith(".run")
    )

    _assert_stateful_callable_call(func_ops, supplied_args=1)
    assert all(
        not (
            op.get("kind") == "call"
            and op.get("s_value") == "py.tinygrad.engine.realize.unwrap_multi"
        )
        for op in func_ops
    ), func_ops


def test_imported_decorated_generator_uses_runtime_binding() -> None:
    gen = SimpleTIRGenerator(
        known_modules={"tinygrad.helpers"},
        module_functions={
            "tinygrad.helpers": {
                "cpu_profile": module_function(
                    "cpu_profile",
                    kind=FunctionKind.GENERATOR,
                    parameter_count=1,
                    decorated=True,
                    unambiguous_symbol=True,
                )
            }
        },
    )
    gen.visit(
        gen.prepare_source(
            "from tinygrad.helpers import cpu_profile\n"
            "def run(label):\n"
            "    return cpu_profile(label)\n"
        )
    )
    func_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"].endswith(".run")
    )

    call = _positional_call(
        func_ops, _module_attr_accesses(func_ops, "module_get_global", "cpu_profile"), 1
    )
    assert call["args"][1] in _local_reads(func_ops, "label")
    assert all(
        not (
            op.get("kind") == "call"
            and op.get("s_value") == "py.tinygrad.helpers.cpu_profile"
        )
        for op in func_ops
    ), func_ops
    assert all(
        not (
            op.get("kind") == "alloc_task"
            and op.get("s_value") == "py.tinygrad.helpers.cpu_profile_poll"
        )
        for op in func_ops
    ), func_ops


def test_from_import_generator_keeps_defaults_on_actual_callable() -> None:
    gen = SimpleTIRGenerator(
        module_name="main",
        known_modules={"helpers", "main"},
        direct_call_modules={"helpers"},
        stdlib_allowlist={"helpers"},
        module_functions={
            "helpers": {
                "cpu_profile": module_function(
                    "cpu_profile",
                    kind=FunctionKind.GENERATOR,
                    parameter_count=3,
                    unambiguous_symbol=True,
                )
            }
        },
    )
    gen.visit(
        gen.prepare_source(
            "from helpers import cpu_profile\ndef run():\n    return cpu_profile('x')\n"
        )
    )
    func_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "py.main.run"
    )

    _assert_stateful_callable_call(func_ops, supplied_args=1)
    assert not any(op.get("s_value") == "TINY" for op in func_ops)
    assert not any(
        op.get("kind") == "call" and op.get("s_value") == "py.helpers.cpu_profile"
        for op in func_ops
    )
    assert all(
        not (
            op.get("kind") == "call_bind"
            and op.get("s_value") == "py.helpers.cpu_profile"
        )
        for op in func_ops
    )


def test_aliased_import_generator_kind_without_defaults_never_direct_calls_base() -> (
    None
):
    gen = SimpleTIRGenerator(
        module_name="main",
        known_modules={"helpers", "main"},
        direct_call_modules={"helpers"},
        stdlib_allowlist={"helpers"},
        module_functions={
            "helpers": {
                "cpu_profile": module_function(
                    "cpu_profile", kind=FunctionKind.GENERATOR, unambiguous_symbol=False
                )
            }
        },
    )
    gen.visit(
        gen.prepare_source(
            "from helpers import cpu_profile as prof\n"
            "def run():\n"
            "    return prof('x', True)\n"
        )
    )
    func_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "py.main.run"
    )
    _assert_stateful_callable_call(func_ops, supplied_args=2)
    assert not any(
        op.get("kind") == "call" and op.get("s_value") == "py.helpers.cpu_profile"
        for op in func_ops
    )


def test_assigned_alias_of_imported_generator_owns_live_defaults() -> None:
    gen = SimpleTIRGenerator(
        module_name="main",
        known_modules={"helpers", "main"},
        direct_call_modules={"helpers"},
        stdlib_allowlist={"helpers"},
        module_functions={
            "helpers": {
                "cpu_profile": module_function(
                    "cpu_profile",
                    kind=FunctionKind.GENERATOR,
                    parameter_count=2,
                    unambiguous_symbol=True,
                )
            }
        },
    )
    gen.visit(
        gen.prepare_source(
            "from helpers import cpu_profile\n"
            "profile = cpu_profile\n"
            "def run():\n"
            "    return profile('x')\n"
        )
    )
    func_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "py.main.run"
    )
    _assert_stateful_callable_call(func_ops, supplied_args=1)
    assert not any(op.get("s_value") == "TINY" for op in func_ops)
    assert not any(
        op.get("kind") == "call" and op.get("s_value") == "py.helpers.cpu_profile"
        for op in func_ops
    )


def test_aliased_import_async_generator_calls_actual_function() -> None:
    gen = SimpleTIRGenerator(
        module_name="main",
        known_modules={"helpers", "main"},
        direct_call_modules={"helpers"},
        stdlib_allowlist={"helpers"},
        module_functions={
            "helpers": {
                "events": module_function(
                    "events",
                    kind=FunctionKind.ASYNC_GENERATOR,
                    parameter_count=2,
                    unambiguous_symbol=False,
                )
            }
        },
    )
    gen.visit(
        gen.prepare_source(
            "from helpers import events as stream\n"
            "def run():\n"
            "    return stream('cpu')\n"
        )
    )
    func_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "py.main.run"
    )
    _assert_stateful_callable_call(func_ops, supplied_args=1)
    assert not any(
        op.get("kind") == "call" and op.get("s_value") == "py.helpers.events"
        for op in func_ops
    )
    assert not any(
        op.get("kind") == "call_bind" and op.get("s_value") == "py.helpers.events"
        for op in func_ops
    )


def test_imported_module_attr_generator_uses_same_callable_path() -> None:
    gen = SimpleTIRGenerator(
        module_name="main",
        known_modules={"helpers", "main"},
        direct_call_modules={"helpers"},
        stdlib_allowlist={"helpers"},
        module_functions={
            "helpers": {
                "cpu_profile": module_function(
                    "cpu_profile",
                    kind=FunctionKind.GENERATOR,
                    parameter_count=2,
                    unambiguous_symbol=False,
                )
            }
        },
    )
    gen.visit(
        gen.prepare_source(
            "import helpers as h\ndef run():\n    return h.cpu_profile('x')\n"
        )
    )
    func_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "py.main.run"
    )
    _assert_stateful_callable_call(func_ops, supplied_args=1)
    assert not any(op.get("s_value") == "TINY" for op in func_ops)
    assert not any(
        op.get("kind") == "call" and op.get("s_value") == "py.helpers.cpu_profile"
        for op in func_ops
    )


@pytest.mark.parametrize(
    "definition",
    [
        "def produce(value='original'):\n    yield value\n",
        "async def produce(value='original'):\n    return value\n",
        "async def produce(value='original'):\n    yield value\n",
    ],
)
@pytest.mark.parametrize("nested", [False, True])
def test_named_stateful_calls_leave_defaults_and_layout_on_callable(
    definition: str, nested: bool
) -> None:
    if nested:
        source = (
            "def run():\n"
            "    captured = 'closure'\n"
            + indent(definition.replace("value\n", "(value, captured)\n"), "    ")
            + "    return produce()\n"
        )
    else:
        source = definition + "def run():\n    return produce()\n"
    gen = SimpleTIRGenerator(module_name="main")
    gen.visit(gen.prepare_source(source))
    ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "py.main.run"
    )
    _assert_stateful_callable_call(ops, supplied_args=0)


@pytest.mark.parametrize("arguments", ["value='changed'", "*values", "**values"])
def test_stateful_dynamic_arguments_use_actual_callable_binder(arguments: str) -> None:
    gen = SimpleTIRGenerator(module_name="main")
    gen.visit(
        gen.prepare_source(
            "def produce(value='original'):\n    yield value\n"
            f"def run(values):\n    return produce({arguments})\n"
        )
    )
    ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "py.main.run"
    )
    assert not any(op.get("kind") == "alloc_task" for op in ops), ops
    if arguments == "value='changed'":
        # Named keywords and no star: one keyword call and no builder; the
        # runtime's vector entry binds it on the actual callable (HF-670).
        (call,) = [op for op in ops if op.get("kind") == "call_keywords"]
        assert call["args"][0] in _module_attr_accesses(
            ops, "module_get_global", "produce"
        )
        assert call["keyword_names"] == ["value"] and len(call["args"]) == 2
        assert not any(op["kind"] == "callargs_new" for op in ops)
        return
    calls = [op for op in ops if op.get("kind") == "call_bind"]
    assert len(calls) == 1, ops
    assert calls[0]["args"][0] in _module_attr_accesses(
        ops, "module_get_global", "produce"
    )
    builder = calls[0]["args"][1]
    assert any(op["kind"] == "callargs_new" and op.get("out") == builder for op in ops)
    push_kind = {
        "*values": "callargs_expand_star",
        "**values": "callargs_expand_kwstar",
    }[arguments]
    assert any(op["kind"] == push_kind and op["args"][0] == builder for op in ops)


@pytest.mark.parametrize("caller_prefix", ["def", "async def"])
def test_deferred_python_function_calls_preserve_actual_callable_context(
    caller_prefix: str,
) -> None:
    gen = SimpleTIRGenerator(module_name="main")
    gen.visit(
        gen.prepare_source(
            "def helper(value):\n    return value\n"
            f"{caller_prefix} invoke(unused, value):\n    return helper(value)\n"
        )
    )
    ops = [
        op
        for func in gen.to_json()["functions"]
        if func["name"] in {"py.main.invoke", "py.main.invoke_poll"}
        for op in func["ops"]
    ]
    call = _positional_call(
        ops, _module_attr_accesses(ops, "module_get_global", "helper"), 1
    )
    if caller_prefix == "async def":
        plan = gen.funcs_map["py.main.invoke_poll"]["stateful_frame_plan"]
        assert plan.param_count == 2
        producers = {op["out"]: op for op in ops if "out" in op}
        argument = producers[call["args"][1]]
        assert argument["kind"] == "closure_load"
        assert argument["args"] == ["self"]
        # The second Python argument is transported through the second task
        # parameter slot, not a poll-function local or the first argument.
        assert argument["value"] == plan.async_locals_base + 8
    else:
        assert call["args"][1] in _local_reads(ops, "value")
    assert not any(
        op.get("kind") == "call" and op.get("s_value") == "py.main.helper" for op in ops
    ), ops


def test_counter_string_constructor_keeps_general_constructor_path() -> None:
    gen = SimpleTIRGenerator(
        known_classes=_counter_known_classes(),
        known_modules={"collections"},
        stdlib_allowlist={"collections"},
    )
    gen.visit(
        gen.prepare_source('from collections import Counter\nc = Counter("aba")\n')
    )
    main_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "molt_main"
    )

    assert all(
        not (
            op.get("kind") == "builtin_func"
            and op.get("s_value") == "molt_counter_from_iterable"
        )
        for op in main_ops
    )
    assert all(op.get("kind") != "object_new_bound" for op in main_ops)


@pytest.mark.parametrize("local", [False, True])
def test_collections_namedtuple_kwonly_defaults_use_live_binding(local: bool) -> None:
    gen = SimpleTIRGenerator(
        known_modules={"collections"},
        stdlib_allowlist={"collections"},
        module_functions={
            "collections": {
                "namedtuple": module_function(
                    "namedtuple",
                    parameter_count=5,
                    keyword_only=3,
                    unambiguous_symbol=False,
                )
            }
        },
    )
    source = "from collections import namedtuple\nT = namedtuple('T', ['x'])\n"
    if local:
        source = "def probe():\n" + indent(source, "    ")
    gen.visit(gen.prepare_source(source))
    main_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == ("py.__main__.probe" if local else "molt_main")
    )
    const_str = {
        op["out"]: op["s_value"]
        for op in main_ops
        if op.get("kind") == "const_str" and isinstance(op.get("out"), str)
    }
    imported_namedtuple_values = {
        op["out"]
        for op in main_ops
        if op.get("kind") == "module_import_from"
        and len(op.get("args") or []) == 2
        and const_str.get(op["args"][1]) == "namedtuple"
    }

    assert imported_namedtuple_values, "expected from-import to materialize namedtuple"
    call_targets = (
        _local_import_reads(main_ops, "namedtuple", imported_namedtuple_values)
        if local
        else set(_module_attr_accesses(main_ops, "module_get_global", "namedtuple"))
    )
    supplied = _positional_call(main_ops, call_targets, 2)["args"][1:]
    assert len(supplied) == 2
    assert const_str[supplied[0]] == "T"
    fields = next(op for op in main_ops if op.get("out") == supplied[1])
    assert fields["kind"] == "list_new"
    assert [const_str[value] for value in fields["args"]] == ["x"]
    assert all(
        not (
            op.get("kind") == "call_bind"
            and len(op.get("args") or []) == 2
            and op["args"][0] == "namedtuple"
        )
        for op in main_ops
    ), main_ops
    assert all(
        not (
            op.get("kind") == "call_func"
            and isinstance(op.get("args"), list)
            and op["args"]
            and op["args"][0] == "namedtuple"
        )
        for op in main_ops
    ), main_ops


def test_minmax_direct_abi_path_does_not_attach_python_call_metadata() -> None:
    gen = SimpleTIRGenerator()
    gen.visit(gen.prepare_source("a = max(1, 2)\n"))
    main_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "molt_main"
    )

    max_call = next(
        op
        for op in main_ops
        if op.get("kind") == "call" and op.get("s_value") == "molt_max_builtin"
    )
    assert not any(
        op.get("kind") == "builtin_func" and op.get("s_value") == "molt_max_builtin"
        for op in main_ops
    ), main_ops
    metadata_targets = {
        op["args"][0]
        for op in main_ops
        if op.get("kind") == "function_init_compiled"
        and isinstance(op.get("args"), list)
        and op["args"]
    }
    assert max_call["out"] not in metadata_targets


@pytest.mark.parametrize("expression", ['c["a"]', "len(c)"])
@pytest.mark.parametrize("local", [False, True])
def test_counter_operation_respects_live_callable_binding(
    expression: str,
    local: bool,
) -> None:
    gen = SimpleTIRGenerator(
        known_classes=_counter_known_classes(),
        known_modules={"collections"},
        stdlib_allowlist={"collections"},
    )
    source = (
        "import collections\n"
        'words = ["a", "b", "a"]\n'
        "c = collections.Counter(words)\n"
        f"result = {expression}\n"
    )
    if local:
        source = "def probe():\n" + indent(source, "    ")
    gen.visit(gen.prepare_source(source))
    main_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == ("py.__main__.probe" if local else "molt_main")
    )

    if expression == 'c["a"]':
        live_receiver = (
            _local_reads(main_ops, "c", slot=_cpython_local_slots(source, "probe")["c"])
            if local
            else _module_attr_accesses(main_ops, "module_get_global", "c")
        )
        assert live_receiver
        assert any(
            op.get("kind") == "index" and op["args"][0] in live_receiver
            for op in main_ops
        )
        assert all(
            op.get("kind") != "builtin_func"
            or op.get("s_value") != "molt_counter_getitem"
            for op in main_ops
        )
    else:
        # The constructor can execute Python and rebind module-global len.
        # The instance's known layout does not prove the next callable's identity.
        live_len = _module_attr_accesses(main_ops, "module_get_global", "len")
        call = _positional_call(main_ops, live_len, 1)
        receiver = (
            _local_reads(main_ops, "c", slot=_cpython_local_slots(source, "probe")["c"])
            if local
            else _module_attr_accesses(main_ops, "module_get_global", "c")
        )
        assert call["args"][1] in receiver
        assert not any(
            op.get("kind") == "builtin_func" and op.get("s_value") == "molt_counter_len"
            for op in main_ops
        )


def test_dotted_import_alias_uses_runtime_module_import_when_parent_allowlisted() -> (
    None
):
    gen = SimpleTIRGenerator(known_modules={"__main__"}, stdlib_allowlist={"os"})
    gen.visit(gen.prepare_source("import os.path\n"))
    ir = gen.to_json()
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )
    targets = _importlib_transaction_targets(main_ops)
    assert "os.path" in targets


def test_deferred_user_class_ctor_does_not_inherit_lexical_field_layout() -> None:
    ir = compile_to_tir(
        "class Point:\n"
        "    x: int\n"
        "    y: int\n"
        "    def __init__(self, x: int = 0, y: int = 0) -> None:\n"
        "        self.x = x\n"
        "        self.y = y\n"
        "\n"
        "def make(i: int) -> int:\n"
        "    p = Point(0, 0)\n"
        "    p.x = i\n"
        "    p.y = i + 1\n"
        "    return i\n"
    )
    make_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.make"
    )

    call = _positional_call(
        make_ops, _module_attr_accesses(make_ops, "module_get_global", "Point"), 2
    )
    producers = {op["out"]: op for op in make_ops if "out" in op}
    assert all(
        producers[arg]["kind"] == "const" and producers[arg]["value"] == 0
        for arg in call["args"][1:]
    )
    assert any(
        op["kind"] == "frame_home_store" and op["args"] == [call["out"]]
        for op in make_ops
    )
    point_reads = _binding_reads(make_ops, {call["out"]})
    stores = {
        op["s_value"]: op for op in make_ops if op.get("kind") == "set_attr_generic_obj"
    }
    assert set(stores) == {"x", "y"}
    assert all(op["args"][0] in point_reads for op in stores.values())
    assert stores["x"]["args"][1] in _local_reads(make_ops, "i")
    addition = producers[stores["y"]["args"][1]]
    assert addition["kind"] == "add"
    assert addition["args"][0] in _local_reads(make_ops, "i")
    assert producers[addition["args"][1]]["value"] == 1
    assert all(
        op.get("kind")
        not in {"object_new_bound", "store", "store_init", "guarded_field_init"}
        for op in make_ops
    )
    assert all(op.get("kind") != "call_bind" for op in make_ops)
    assert all(op.get("kind") != "callargs_new" for op in make_ops)


def test_dishonest_return_annotation_does_not_authorize_field_layout() -> None:
    ir = compile_to_tir(
        "class Expected:\n"
        "    guarded: int\n"
        "\n"
        "def dishonest() -> Expected:\n"
        "    return 3\n"
        "\n"
        "def exercise():\n"
        "    value = dishonest()\n"
        "    before = value.guarded\n"
        "    value.guarded = 4\n"
        "    return before\n",
        type_hint_policy="check",
    )
    exercise_ops = next(
        func["ops"]
        for func in ir["functions"]
        if func["name"] == "py.__main__.exercise"
    )

    assert any(op.get("kind") == "get_attr_generic_obj" for op in exercise_ops)
    assert any(op.get("kind") == "set_attr_generic_obj" for op in exercise_ops)
    assert not any(
        op.get("kind") in {"load", "store", "dataclass_get", "dataclass_set"}
        for op in exercise_ops
    )


def test_deferred_user_class_ctor_does_not_inherit_lexical_finalizer_fact() -> None:
    ir = compile_to_tir(
        "class Item:\n"
        "    def __del__(self):\n"
        "        pass\n"
        "\n"
        "def make():\n"
        "    return Item()\n"
    )
    make_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.make"
    )
    call = _positional_call(
        make_ops, _module_attr_accesses(make_ops, "module_get_global", "Item"), 0
    )
    assert call.get("type_hint") in {None, "Any"}
    assert call.get("defines_del") is not True
    assert any(
        op.get("kind") == "ret" and op.get("args") == [call["out"]] for op in make_ops
    )
    assert all(op.get("kind") != "object_new_bound" for op in make_ops)


def test_delete_function_local_is_released_by_its_home() -> None:
    source = (
        "class Item:\n"
        "    def __del__(self):\n"
        "        pass\n"
        "\n"
        "def run():\n"
        "    item = Item()\n"
        "    del item\n"
        "    return 0\n"
    )
    ir = compile_to_tir(source)
    ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.run"
    )
    (code,) = [
        const
        for const in compile(source, "<delete>", "exec").co_consts
        if isinstance(const, CodeType) and const.co_name == "run"
    ]
    slot = code.co_varnames.index("item")

    store_idx = next(
        idx
        for idx, op in enumerate(ops)
        if op.get("kind") == "frame_home_store" and op.get("value") == slot
    )
    (clear_idx,) = [
        idx for idx, op in enumerate(ops) if op.get("kind") == "frame_home_clear"
    ]
    # The binding's home releases it, after the store that bound it; compiled
    # code keeps no second owner to release.
    assert ops[clear_idx]["value"] == slot
    assert store_idx < clear_idx
    assert not any(op.get("kind") in {"delete_var", "del_boundary"} for op in ops)


def test_delete_nonlocal_cell_releases_previous_binding_after_missing_store() -> None:
    ir = compile_to_tir(
        "def outer():\n"
        "    item = object()\n"
        "    def inner():\n"
        "        nonlocal item\n"
        "        del item\n"
        "    inner()\n"
    )
    ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.inner"
    )

    missing_defs = {
        op["out"]
        for op in ops
        if op.get("kind") == "missing" and isinstance(op.get("out"), str)
    }
    store_idx = next(
        idx
        for idx, op in enumerate(ops)
        if op.get("kind") == "call"
        and op.get("s_value") == "molt_cell_set"
        and len(op.get("args") or []) == 2
        and op["args"][1] in missing_defs
    )
    cell_var = ops[store_idx]["args"][0]
    producers = {op["out"]: op for op in ops if "out" in op}

    def captured_cell(value: str) -> tuple[str, int]:
        access = producers[value]
        assert access["kind"] == "call"
        assert access["s_value"] == "molt_closure_cell"
        assert len(access["args"]) == 2
        index = producers[access["args"][1]]
        assert index["kind"] == "const"
        return access["args"][0], index["value"]

    cell_identity = captured_cell(cell_var)
    assert cell_identity == ("__molt_closure__", 0)
    old_def_idx = next(
        idx
        for idx, op in enumerate(ops[:store_idx])
        if op.get("kind") == "call"
        and op.get("s_value") == "molt_cell_get"
        and captured_cell(op["args"][0]) == cell_identity
    )

    # The shared retained-cell setter owns publish-before-release. The compiler
    # reads the old value only for lexical empty-cell validation, not a second
    # independently owned sequence slot or a hand-emitted release protocol.
    assert old_def_idx < store_idx
    old_value = ops[old_def_idx]["out"]
    assert any(
        op.get("kind") == "dec_ref" and op.get("args") == [old_value]
        for op in ops[store_idx + 1 :]
    )
    assert not any(
        op.get("kind") == "dec_ref" and op.get("args") == [old_value]
        for op in ops[old_def_idx + 1 : store_idx]
    )
    assert not any(
        op.get("kind") == "store_index" and op.get("args", [None])[0] == cell_var
        for op in ops
    )


def test_unstable_globals_user_class_ctor_calls_live_class_value() -> None:
    ir = compile_to_tir(
        "globals()\nclass A:\n    pass\n\ndef make():\n    return A()\n"
    )
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.make"
    )
    const_str = {
        op["out"]: op["s_value"]
        for op in main_ops
        if op.get("kind") == "const_str" and isinstance(op.get("out"), str)
    }
    class_vars = {
        op["out"]
        for op in main_ops
        if op.get("kind") == "module_get_global"
        and len(op.get("args") or []) == 2
        and const_str.get(op["args"][1]) == "A"
    }
    assert class_vars, "expected local class lookup in lowered module chunk"
    call = _positional_call(main_ops, class_vars, 0)
    assert any(
        op.get("kind") == "ret" and op.get("args") == [call["out"]] for op in main_ops
    )
    assert all(op.get("kind") not in {"alloc_class"} for op in main_ops), (
        "globals-escaped class constructor should not lower via synthetic object allocation"
    )
    assert all(op.get("kind") != "object_new_bound" for op in main_ops)


def test_function_param_types_cover_kwonly_and_varkw_slots() -> None:
    ir = compile_to_tir(
        "def f(x: int, *, strict=None, parse=None, **kw):\n    return x\n"
    )
    fn = next(func for func in ir["functions"] if func["name"] == "py.__main__.f")
    assert fn["params"] == ["x", "strict", "parse", "kw"]
    assert fn["param_types"] == ["i64", "i64", "i64", "i64"]


def test_known_module_import_uses_runtime_import_boundary() -> None:
    gen = SimpleTIRGenerator(known_modules={"sys"})
    gen.visit(gen.prepare_source("import sys\n"))
    ir = gen.to_json()
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )
    assert "sys" in _importlib_transaction_targets(main_ops)
    assert all(
        not (op.get("kind") == "call" and op.get("s_value") == "pyinit.sys")
        for op in main_ops
    )


def test_target_sys_platform_prunes_unreachable_darwin_guarded_module_code() -> None:
    source = (
        "import sys\nif sys.platform == 'darwin':\n    polyval([1], [2])\nanswer = 1\n"
    )
    gen = SimpleTIRGenerator(
        module_name="numpy",
        known_modules={"sys"},
        target_sys_platform="wasm",
    )
    gen.visit(gen.prepare_source(source))
    ir = gen.to_json()
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )

    # CPython co_names keeps source names even in an unreachable target branch.
    # Prove executable lookup was eliminated, independently of metadata strings.
    assert "polyval" in compile(source, "<platform-oracle>", "exec").co_names
    assert not _module_attr_accesses(main_ops, "module_get_global", "polyval")


@pytest.mark.parametrize("platform", ["linux", "darwin", "win32", "wasi"])
def test_locale_facade_target_guard_prunes_only_unavailable_intrinsic(platform) -> None:
    from molt.cli.function_references import reached_intrinsic_symbols

    source = (
        Path(__file__).resolve().parents[1] / "src/molt/stdlib/_locale.py"
    ).read_text(encoding="utf-8")
    gen = SimpleTIRGenerator(
        module_name="_locale",
        known_modules={"_intrinsics"},
        target_sys_platform=platform,
    )
    gen.visit(gen.prepare_source(source))
    functions = gen.to_json()["functions"]
    reached = reached_intrinsic_symbols(functions)
    assert ("molt_locale_getdefaultlocale" in reached) is (platform == "win32")
    assert "molt_sys_platform" in reached
    main_ops = next(f["ops"] for f in functions if f["name"] == "molt_main")
    (reader,) = [
        op
        for op in main_ops
        if op["kind"] == "builtin_func" and op.get("s_value") == "molt_sys_platform"
    ]
    # A static successor does not remove the real property call or its failure
    # and lifetime boundaries; a constant string alone cannot satisfy this.
    assert any(
        op["kind"] == "call_func" and op["args"] == [reader["out"]] for op in main_ops
    )


@pytest.mark.parametrize("platform,expected", [("linux", False), ("win32", True)])
def test_target_guard_preserves_cpython_condition_effects(platform, expected) -> None:
    source = (
        "if _require_intrinsic('molt_sys_platform')() == 'win32':\n"
        "    _require_intrinsic('molt_locale_getdefaultlocale')\n"
    )
    events = []

    def require(name):
        events.append(("acquire", name))

        def reader():
            events.append(("invoke", name))
            return platform

        return reader

    # CPython independently observes the acquisition/call order and selected
    # branch. The compiler proof uses the real canonical import below.
    exec(
        compile(source, "<target-property-oracle>", "exec"),
        {"_require_intrinsic": require},
    )
    assert events == [
        ("acquire", "molt_sys_platform"),
        ("invoke", "molt_sys_platform"),
        *([("acquire", "molt_locale_getdefaultlocale")] if expected else []),
    ]
    gen = SimpleTIRGenerator(
        module_name="target_property_effects",
        known_modules={"_intrinsics"},
        target_sys_platform=platform,
    )
    gen.visit(
        gen.prepare_source(
            "from _intrinsics import require_intrinsic as _require_intrinsic\n" + source
        )
    )
    from molt.cli.function_references import reached_intrinsic_symbols

    functions = gen.to_json()["functions"]
    main_ops = next(f["ops"] for f in functions if f["name"] == "molt_main")
    symbols = reached_intrinsic_symbols(functions)
    assert "molt_sys_platform" in symbols
    assert ("molt_locale_getdefaultlocale" in symbols) is expected
    (reader,) = [
        op
        for op in main_ops
        if op["kind"] == "builtin_func" and op.get("s_value") == "molt_sys_platform"
    ]
    assert any(
        op["kind"] == "call_func" and op["args"] == [reader["out"]] for op in main_ops
    )


def test_target_sys_platform_keeps_reachable_matching_platform_module_code() -> None:
    source = (
        "import sys\nif sys.platform == 'darwin':\n    polyval([1], [2])\nanswer = 1\n"
    )
    gen = SimpleTIRGenerator(
        module_name="numpy",
        known_modules={"sys"},
        target_sys_platform="darwin",
    )
    gen.visit(gen.prepare_source(source))
    ir = gen.to_json()
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )

    assert _module_attr_accesses(main_ops, "module_get_global", "polyval")


@pytest.mark.parametrize(
    "name,target,before,between,delete,elided",
    [
        ("_helper", "wasm", "", "", True, True),
        ("_helper", "wasm", "", "", False, False),
        ("helper", "wasm", "", "", False, False),
        ("_helper", "darwin", "", "", True, False),
        ("_helper", "wasm", "", "snapshot = globals()\n", True, False),
        ("_helper", "wasm", "view = locals()\n", "saved = view.copy()\n", True, False),
        ("_helper", "wasm", "view = globals().keys()\n", "", True, False),
        ("_helper", "wasm", "", "observer()\n", True, False),
        ("_helper", "wasm", "import foreign\n", "", True, False),
    ],
)
def test_module_helper_pruning_requires_unobserved_deleted_lifetime(
    name: str,
    target: str,
    before: str,
    between: str,
    delete: bool,
    elided: bool,
) -> None:
    # Isolate reachability from third-party imports that can rewrite sys.platform.
    # Private names remain public module attributes regardless of dead local uses.
    source = (
        "import sys\n"
        + before
        + f"def {name}():\n    return 1\n"
        + between
        + f"if sys.platform == 'darwin':\n    {name}()\n"
        + (f"del {name}\n" if delete else "")
    )
    gen = SimpleTIRGenerator(
        module_name="sample",
        known_modules={"sys", "foreign"},
        stdlib_allowlist={"sys", "foreign"},
        target_sys_platform=target,
    )
    gen.visit(gen.prepare_source(source))
    names = {function["name"] for function in gen.to_json()["functions"]}
    assert (f"py.sample.{name}" not in names) == elided


def test_deleted_definition_does_not_elide_later_rebinding_with_same_name() -> None:
    gen = SimpleTIRGenerator(module_name="redefinition")
    source = "def helper():\n    return 1\ndel helper\ndef helper():\n    return 2\n"
    gen.visit(gen.prepare_source(source))
    assert any("helper" in function["name"] for function in gen.to_json()["functions"])
    assert "helper" not in gen._module_elidable_deleted_functions(ast.parse(source))


def test_source_import_statements_use_import_transaction_details() -> None:
    gen = SimpleTIRGenerator(
        known_modules={"json", "json.tool", "pkg", "pkg.child"},
        stdlib_allowlist={"json", "json.tool"},
    )
    gen.visit(
        gen.prepare_source(
            "import json\nimport json.tool as jt\nfrom pkg import child\n"
        )
    )
    ir = gen.to_json()
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )

    details = _import_transaction_details(main_ops)
    transaction_arities = {
        len(op["args"])
        for op in main_ops
        if op.get("kind") == "import_name" and op.get("import_form") == "dunder"
    }
    assert transaction_arities == {
        wasm_runtime_callable_arity("molt_importlib_import_transaction")
    }
    assert ("json", (), 0) in details
    assert ("json.tool", (), 0) in details
    assert ("pkg", ("child",), 0) in details
    assert "json.tool" not in _importlib_import_module_targets(main_ops)
    assert "json" not in _module_import_targets(main_ops)
    assert "json.tool" not in _module_import_targets(main_ops)
    assert "pkg" not in _module_import_targets(main_ops)
    assert any(op.get("kind") == "module_import_from" for op in main_ops)


def test_bootstrap_source_imports_keep_internal_module_import_boundary() -> None:
    # Compiler-root bodies (bedrock §13 M9, S4): `builtins`, the runtime
    # roots and the packages that hold them.
    for module_name in (
        "builtins",
        "importlib",
        "importlib.machinery",
    ):
        gen = SimpleTIRGenerator(
            module_name=module_name,
            module_source_role="stdlib",
            known_modules={"json"},
            stdlib_allowlist={"json"},
        )
        gen.visit(gen.prepare_source("import json\n"))
        ir = gen.to_json()
        main_ops = next(
            func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
        )

        assert "json" in _module_import_targets(main_ops)
        assert "json" not in _importlib_transaction_targets(main_ops)


def test_a_stdlib_body_outside_the_runtime_roots_imports_through_the_protocol() -> None:
    # `importlib._bootstrap` is neither a runtime root nor a package of one:
    # its body's imports are ordinary imports, not compiler roots.
    gen = SimpleTIRGenerator(
        module_name="importlib._bootstrap",
        module_source_role="stdlib",
        known_modules={"json"},
        stdlib_allowlist={"json"},
    )
    gen.visit(gen.prepare_source("import json\n"))
    main_ops = next(
        func["ops"]
        for func in gen.to_json()["functions"]
        if func["name"] == "molt_main"
    )
    assert "json" not in _module_import_targets(main_ops)
    assert "json" in _importlib_transaction_targets(main_ops)


@pytest.mark.parametrize(
    "module_name", ["builtins", "importlib", "importlib.machinery"]
)
@pytest.mark.parametrize("chunked", [False, True])
def test_bootstrap_fromlist_prepares_all_children_before_any_binding(
    module_name: str,
    chunked: bool,
) -> None:
    gen = SimpleTIRGenerator(
        module_name=module_name,
        module_source_role="stdlib",
        module_execution_kind="module",
        module_chunking=chunked,
        module_chunk_max_ops=1 if chunked else 0,
        known_modules={"pkg", "pkg.child", "pkg.broken", "pkg.later"},
    )
    source = "from pkg import child as first, broken as second, later as third\n"
    gen.visit(gen.prepare_source(source))
    functions = gen.to_json()["functions"]
    owners = [
        function
        for function in functions
        if any(
            op.get("s_value") == "molt_importlib_prepare_fromlist"
            for op in function["ops"]
        )
    ]
    (owner,) = owners
    assert (owner["name"] in gen.module_chunk_symbols) is chunked
    if not chunked:
        assert owner["name"] == "molt_main"
    ops = owner["ops"]
    definitions = {op["out"]: op for op in ops if "out" in op}
    (prepare,) = [
        op
        for op in ops
        if op.get("kind") == "call"
        and op.get("s_value") == "molt_importlib_prepare_fromlist"
    ]
    name, parent, fromlist = prepare["args"]
    assert definitions[name]["s_value"] == "pkg"
    _shared_tuple(gen, source, ops, fromlist, ("child", "broken", "later"))
    assert _module_import_targets(ops) == {"pkg"}
    assert not _import_transaction_details(ops)
    parent_load = definitions[parent]
    assert parent_load["kind"] == "import_name"
    assert parent_load["import_form"] == "root"
    assert parent_load["s_value"] == "pkg"
    assert ops.index(parent_load) < ops.index(prepare)
    imports = [op for op in ops if op["kind"] == "module_import_from"]
    assert [definitions[op["args"][1]]["s_value"] for op in imports] == [
        "child",
        "broken",
        "later",
    ]
    for imported, alias in zip(imports, ("first", "second", "third"), strict=True):
        assert imported["args"][0] == parent
        assert ops.index(prepare) < ops.index(imported)
        (binding,) = [
            op
            for op in ops
            if op["kind"] == "module_set_attr"
            and definitions[op["args"][1]].get("s_value") == alias
        ]
        assert binding["args"][2] == imported["out"]
        assert ops.index(imported) < ops.index(binding)


@pytest.mark.parametrize(
    "module_name,role,in_function",
    [
        ("user_package", "user", False),
        ("importlib", "user", False),
        ("importlib", "stdlib", True),
    ],
)
def test_nonbootstrap_fromlist_has_only_public_transaction_owner(
    module_name: str,
    role: ModuleSourceRole,
    in_function: bool,
) -> None:
    statement = "from pkg import child as first, broken as second\n"
    source = "def load():\n" + indent(statement, "    ") if in_function else statement
    gen = SimpleTIRGenerator(
        module_name=module_name,
        module_source_role=role,
        known_modules={"pkg", "pkg.child", "pkg.broken"},
    )
    gen.visit(gen.prepare_source(source))
    functions = gen.to_json()["functions"]
    ops = next(
        function["ops"]
        for function in functions
        if (
            str(function["name"]).endswith(".load")
            if in_function
            else function["name"] == "molt_main"
        )
    )
    if in_function:
        args = _statement_import(ops, "pkg")
        _shared_tuple(gen, source, ops, args[3], ("child", "broken"))
    else:
        assert _import_transaction_details(ops) == [("pkg", ("child", "broken"), 0)]
    assert not _module_import_targets(ops)
    assert all(
        op.get("s_value") != "molt_importlib_prepare_fromlist"
        for function in functions
        for op in function["ops"]
    )
    assert len([op for op in ops if op["kind"] == "module_import_from"]) == 2


def test_known_child_from_import_uses_transaction_owned_fromlist() -> None:
    gen = SimpleTIRGenerator(known_modules={"pkg", "pkg.child"})
    gen.visit(gen.prepare_source("from pkg import child\n"))
    ir = gen.to_json()
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )

    assert ("pkg", ("child",), 0) in _import_transaction_details(main_ops)
    assert "pkg.child" not in _importlib_transaction_targets(main_ops)
    assert all(
        op.get("s_value") != "molt_module_prepare_from_import_child" for op in main_ops
    )
    assert any(op.get("kind") == "module_import_from" for op in main_ops)


def test_importlib_import_module_literal_lowers_to_import_module_leaf() -> None:
    main_ops = _importlib_literal_main_ops(
        "import importlib\nmod = importlib.import_module('json')\n"
    )
    assert "json" in _importlib_import_module_targets(main_ops)
    assert "json" not in _importlib_transaction_targets(main_ops)
    assert "json" not in _module_import_targets(main_ops)
    assert "import_module" not in _module_get_attr_names(main_ops)
    assert not _has_static_call(main_ops, "py.importlib.import_module")


def test_importlib_import_module_literal_alias_lowers_to_import_module_leaf() -> None:
    main_ops = _importlib_literal_main_ops(
        "import importlib as loader\nmod = loader.import_module('json')\n"
    )
    assert "json" in _importlib_import_module_targets(main_ops)
    assert "json" not in _importlib_transaction_targets(main_ops)
    assert "json" not in _module_import_targets(main_ops)
    assert "import_module" not in _module_get_attr_names(main_ops)
    assert not _has_static_call(main_ops, "py.importlib.import_module")


def test_importlib_import_module_literal_from_import_lowers_to_import_module_leaf() -> (
    None
):
    main_ops = _importlib_literal_main_ops(
        "from importlib import import_module\nmod = import_module('json')\n"
    )
    assert "json" in _importlib_import_module_targets(main_ops)
    assert "json" not in _importlib_transaction_targets(main_ops)
    assert "json" not in _module_import_targets(main_ops)
    assert not _has_static_call(main_ops, "py.importlib.import_module")


def test_importlib_import_module_literal_in_function_calls_live_attribute() -> None:
    func_ops = _importlib_literal_function_ops(
        "import importlib\ndef f():\n    return importlib.import_module('json')\n",
        "py.__main__.f",
    )
    modules = _module_attr_accesses(func_ops, "module_get_global", "importlib")
    targets = {
        op["out"]
        for op in func_ops
        if op.get("kind") == "get_attr_generic_obj"
        and op.get("s_value") == "import_module"
        and op["args"][0] in modules
    }
    call = _positional_call(func_ops, targets, 1)
    argument = next(op for op in func_ops if op.get("out") == call["args"][1])
    assert argument["kind"] == "const_str" and argument["s_value"] == "json"
    assert "json" not in _importlib_import_module_targets(func_ops)
    assert "json" not in _importlib_transaction_targets(func_ops)
    assert "json" not in _module_import_targets(func_ops)
    assert "import_module" not in _module_get_attr_names(func_ops)
    assert not _has_static_call(func_ops, "py.importlib.import_module")


def test_importlib_import_module_literal_respects_local_shadowing() -> None:
    func_ops = _importlib_literal_function_ops(
        "import importlib\n"
        "def f(importlib):\n"
        "    return importlib.import_module('json')\n",
        "py.__main__.f",
    )
    assert "json" not in _module_import_targets(func_ops)
    assert "json" not in _importlib_transaction_targets(func_ops)
    assert "json" not in _importlib_import_module_targets(func_ops)


def test_importlib_import_module_literal_respects_module_attr_rebinding() -> None:
    main_ops = _importlib_literal_main_ops(
        "import importlib\n"
        "def fake(name):\n"
        "    return 'fake:' + name\n"
        "importlib.import_module = fake\n"
        "mod = importlib.import_module('json')\n"
    )
    assert "json" not in _module_import_targets(main_ops)
    assert "json" not in _importlib_transaction_targets(main_ops)
    assert "json" not in _importlib_import_module_targets(main_ops)
    assert not _has_static_call(main_ops, "py.importlib.import_module")


def test_importlib_import_module_literal_respects_aliased_module_attr_rebinding() -> (
    None
):
    main_ops = _importlib_literal_main_ops(
        "import importlib as loader\n"
        "def fake(name):\n"
        "    return 'fake:' + name\n"
        "loader.import_module = fake\n"
        "mod = loader.import_module('json')\n"
    )
    assert "json" not in _module_import_targets(main_ops)
    assert "json" not in _importlib_transaction_targets(main_ops)
    assert "json" not in _importlib_import_module_targets(main_ops)
    assert not _has_static_call(main_ops, "py.importlib.import_module")


def test_importlib_import_module_literal_unresolved_name_calls_the_live_function() -> (
    None
):
    """A literal target outside the build is not a registry row, so the site
    calls the real ``importlib.import_module``, which raises
    ModuleNotFoundError at run time as CPython does. A direct call needs the
    code symbol importlib's own body reserved (``_module_function_symbol``,
    HF-876 custody); this generator compiles no importlib body, so the site
    keeps the live attribute call."""
    gen = SimpleTIRGenerator(
        known_modules={"importlib"},
        stdlib_allowlist={"importlib"},
    )
    gen.visit(
        gen.prepare_source(
            "import importlib\n"
            "mod = importlib.import_module('molt_missing_importlib_literal_target')\n"
        )
    )
    ir = gen.to_json()
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )
    assert "molt_missing_importlib_literal_target" not in _module_import_targets(
        main_ops
    )
    assert (
        "molt_missing_importlib_literal_target"
        not in _importlib_transaction_targets(main_ops)
    )
    assert (
        "molt_missing_importlib_literal_target"
        not in _importlib_import_module_targets(main_ops)
    )
    assert not _has_static_call(main_ops, "py.importlib.import_module")
    names = {
        op["out"]: op["s_value"] for op in main_ops if op.get("kind") == "const_str"
    }
    modules = _module_attr_accesses(main_ops, "module_get_global", "importlib")
    (callee,) = [
        op["out"]
        for op in main_ops
        if op.get("kind") == "module_get_attr"
        and op["args"][0] in modules
        and names.get(op["args"][1]) == "import_module"
    ]
    (call,) = [
        op
        for op in main_ops
        if op.get("kind") == "call_func" and op["args"][0] == callee
    ]
    assert names.get(call["args"][1]) == "molt_missing_importlib_literal_target"


def test_importlib_import_module_dynamic_calls_live_attribute() -> None:
    func_ops = _importlib_literal_function_ops(
        "import importlib\ndef f(name):\n    return importlib.import_module(name)\n",
        "py.__main__.f",
    )

    assert not _has_static_call(func_ops, "py.importlib.import_module")
    assert "json" not in _importlib_import_module_targets(func_ops)
    modules = _module_attr_accesses(func_ops, "module_get_global", "importlib")
    targets = {
        op["out"]
        for op in func_ops
        if op.get("kind") == "get_attr_generic_obj"
        and op.get("s_value") == "import_module"
        and op["args"][0] in modules
    }
    call = _positional_call(func_ops, targets, 1)
    assert call["args"][1] in _local_reads(func_ops, "name")


def _admitted_sum_reduction(
    expression: str, *parameters: str
) -> tuple[SimpleTIRGenerator, MoltValue]:
    """Exercise reducer lowering only after exact builtin-call admission."""
    gen = SimpleTIRGenerator()
    gen.start_function(
        "admitted_sum",
        params=list(parameters),
        param_types=["Any"] * len(parameters),
        code_slots=_parameter_slots(*parameters),
    )
    for parameter in parameters:
        gen.locals[parameter] = MoltValue(parameter, type_hint="Any")
    node = ast.parse(expression, mode="eval").body
    assert isinstance(node, ast.Call)
    return gen, gen._emit_sum_call("sum", node, needs_bind=False)


def test_admitted_sum_generator_expr_lowers_as_full_consumption_reducer() -> None:
    gen, result = _admitted_sum_reduction("sum(1 for v in data if v % 2 == 0)", "data")
    ops = gen.current_ops

    assert result.type_hint == "int"
    assert any(op.kind == "LOOP_START" for op in ops)
    assert any(op.kind == "ADD" for op in ops)
    assert not any(
        op.kind in {"ALLOC_TASK", "FUNC_NEW", "BUILTIN_FUNC", "CALL_FUNC", "CALL_BIND"}
        or (op.metadata or {}).get("task_kind") == "generator"
        for op in ops
    )


def test_admitted_sum_listcomp_lowers_as_full_consumption_reducer() -> None:
    gen, _ = _admitted_sum_reduction(
        "sum([(v is None) * 2 for v in data if v > 3])", "data"
    )
    ops = gen.current_ops

    assert any(op.kind == "LOOP_START" for op in ops)
    assert any(op.kind == "MUL" for op in ops)
    assert any(op.kind == "ADD" for op in ops)
    assert not any(
        op.kind
        in {
            "ALLOC_TASK",
            "FUNC_NEW",
            "LIST_NEW",
            "BUILTIN_FUNC",
            "CALL_FUNC",
            "CALL_BIND",
        }
        or (op.metadata or {}).get("task_kind") == "generator"
        for op in ops
    )


def test_admitted_sum_generator_expr_tuple_target_lowers_inline() -> None:
    gen, _ = _admitted_sum_reduction(
        "sum((a in b) * 3 for a, b in pairs if a > 2)", "pairs"
    )
    ops = gen.current_ops

    assert any(op.kind == "UNPACK_SEQUENCE" for op in ops)
    assert any(op.kind == "MUL" for op in ops)
    assert any(op.kind == "ADD" for op in ops)
    assert not any(
        op.kind in {"ALLOC_TASK", "FUNC_NEW", "BUILTIN_FUNC", "CALL_FUNC", "CALL_BIND"}
        or (op.metadata or {}).get("task_kind") == "generator"
        for op in ops
    )


@pytest.mark.parametrize(
    "expression",
    [
        "sum(v for v in data)",
        "sum([v * 2 for v in data])",
        "sum(v / 2 for v in data if v)",
        "sum(1.5 for v in data)",
    ],
)
def test_admitted_sum_of_items_not_proven_exact_ints_is_not_a_running_total(
    expression: str,
) -> None:
    # Builtin sum() compensates float additions (CPython 3.12+) where an
    # explicit `+=` loop rounds each one: a running total is sum()'s result
    # only when every item is an exact int. Anything else calls sum() itself.
    gen = SimpleTIRGenerator()
    gen.start_function(
        "admitted_sum",
        params=["data"],
        param_types=["Any"],
        code_slots=_parameter_slots("data"),
    )
    gen.locals["data"] = MoltValue("data", type_hint="Any")
    node = ast.parse(expression, mode="eval").body
    assert isinstance(node, ast.Call)
    emitted = len(gen.current_ops)
    assert gen._try_emit_inline_sum_genexpr(node) is None
    # Declining evaluates nothing: the call lowering evaluates the iterable once.
    assert len(gen.current_ops) == emitted


def test_sum_generator_expr_with_start_calls_live_binding_with_generator_frame() -> (
    None
):
    gen = SimpleTIRGenerator(target_python=(3, 15))
    gen.visit(
        gen.prepare_source(
            "def f(data, start):\n    return sum((v for v in data), start)\n"
        )
    )
    ir = gen.to_json()
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )

    (definition,) = (op for op in func_ops if op.get("kind") == "func_new")
    assert definition["task_kind"] == "generator"
    poll = next(
        func for func in ir["functions"] if func["name"] == definition["s_value"]
    )
    (dispatch,) = [op for op in poll["ops"] if op["kind"] == "state_switch"]
    frame_size = definition["task_closure_size"]
    assert dispatch["value"] == frame_size
    assert isinstance(frame_size, int) and frame_size > 0 and frame_size % 8 == 0
    offsets = [
        op["value"]
        for op in poll["ops"]
        if op.get("kind") in {"closure_store", "closure_load"}
        and isinstance(op.get("value"), int)
    ]
    assert offsets and frame_size >= max(offsets) + 8
    producers = {op["out"]: op for op in func_ops if "out" in op}
    (metadata,) = (
        op
        for op in func_ops
        if op.get("kind") == "function_init_compiled"
        and op["args"][0] == definition["out"]
    )
    declaration = compiled_declaration(bytes(producers[metadata["args"][4]]["bytes"]))
    assert declaration.kind == 1
    (code_slot,) = (
        op
        for op in func_ops
        if op.get("kind") == "code_slot_set" and op["args"][0] == metadata["out"]
    )
    assert code_slot["s_value"] == poll["name"]
    assert code_slot.get("value") is None
    assert poll["name"] in ir["code_slots"]
    (generator_alloc,) = (op for op in func_ops if op.get("kind") == "alloc_task")
    function, outer_iterable, prepared_iterator = generator_alloc["args"]
    assert function == definition["out"]
    iterator = producers[prepared_iterator]
    assert iterator["kind"] == "iter"
    assert iterator["args"] == [outer_iterable]
    assert outer_iterable in _local_reads(func_ops, "data")
    sum_targets = _module_attr_accesses(func_ops, "module_get_global", "sum")
    sum_call = _positional_call(func_ops, sum_targets, 2)
    assert sum_call["args"][1] == generator_alloc["out"]
    assert sum_call["args"][2] in _local_reads(func_ops, "start")
    assert (
        func_ops.index(iterator)
        < func_ops.index(generator_alloc)
        < func_ops.index(sum_call)
    )
    assert not any(
        op.get("kind") in {"loop_start", "add"} or op["kind"].startswith("callargs_")
        for op in func_ops
    )


def test_admitted_sum_generator_expr_target_shadow_does_not_leak() -> None:
    gen = SimpleTIRGenerator()
    gen.start_function(
        "admitted_sum_shadow",
        params=["data"],
        param_types=["Any"],
        code_slots=_parameter_slots("data"),
    )
    gen.locals["data"] = MoltValue("data", type_hint="Any")
    outer = MoltValue("outer_v", type_hint="int")
    gen.locals["v"] = outer
    node = ast.parse("sum(v is None for v in data)", mode="eval").body
    assert isinstance(node, ast.Call)

    gen._emit_sum_call("sum", node, needs_bind=False)

    assert gen.locals["v"] is outer
    assert not any(
        op.kind in {"ALLOC_TASK", "FUNC_NEW", "BUILTIN_FUNC", "CALL_FUNC", "CALL_BIND"}
        or (op.metadata or {}).get("task_kind") == "generator"
        for op in gen.current_ops
    )


@pytest.mark.parametrize("name", ["any", "all"])
def test_admitted_any_all_generator_expr_use_scalar_result_slots(name: str) -> None:
    # Exercise the reducer after callable admission, not by assuming that an
    # unbound source spelling in a deferred function proves builtin identity.
    gen = SimpleTIRGenerator()
    gen.start_function(
        "admitted_reduction",
        params=["data"],
        param_types=["Any"],
        code_slots=_parameter_slots("data"),
    )
    gen.locals["data"] = MoltValue("data", type_hint="Any")
    node = ast.parse(f"{name}(v for v in data)", mode="eval").body
    assert isinstance(node, ast.Call)
    result = gen._emit_any_all_call(name, node, needs_bind=False)
    ops = gen.current_ops
    stores = [
        op
        for op in ops
        if op.kind == "STORE_VAR"
        and op.metadata is not None
        and op.metadata.get("var", "").startswith(f"__molt_{name}_result_")
    ]
    assert len(stores) == 2
    assert stores[0].metadata is not None and stores[1].metadata is not None
    slot = stores[0].metadata["var"]
    assert stores[1].metadata["var"] == slot
    producers = {op.result.name: op for op in ops}
    initial = producers[stores[0].args[0].name]
    terminal = producers[stores[1].args[0].name]
    assert initial.kind == terminal.kind == "CONST_BOOL"
    assert initial.args == [name == "all"]
    assert terminal.args == [name == "any"]
    (load,) = (
        op
        for op in ops
        if op.kind == "LOAD_VAR"
        and op.metadata is not None
        and op.metadata.get("var") == slot
    )
    assert load.result is result
    assert result.type_hint == "bool"
    assert sum(op.kind == "LOOP_START" for op in ops) == 1
    assert sum(op.kind == "LOOP_END" for op in ops) == 1
    assert sum(op.kind == "LOOP_BREAK" for op in ops) == 1
    assert (
        ops.index(stores[1])
        < next(i for i, op in enumerate(ops) if op.kind == "LOOP_BREAK")
        < ops.index(load)
    )
    assert not any(
        op.kind in {"ALLOC_TASK", "LIST_NEW", "BUILTIN_FUNC"}
        or (op.metadata or {}).get("task_kind") == "generator"
        for op in ops
    )


@pytest.mark.parametrize("name", ["sum", "any", "all"])
@pytest.mark.parametrize("binding", ["deferred_global", "parameter", "rebound_global"])
def test_reducer_generator_expr_preserves_unproven_callable_and_generator(
    name: str, binding: str
) -> None:

    parameters = f"data, {name}" if binding == "parameter" else "data"
    source = f"def f({parameters}):\n    return {name}(v for v in data)\n"
    if binding == "rebound_global":
        source += f"{name} = replacement\n"
    node = next(
        node for node in ast.walk(ast.parse(source)) if isinstance(node, ast.Call)
    )
    fact = analyze_source_bindings(source).call_fact(node)
    assert fact is not None
    assert fact.exact_builtin_name() is None
    assert not fact.callee_elision_safe

    gen = SimpleTIRGenerator(target_python=(3, 15))
    gen.visit(gen.prepare_source(source))
    ir = gen.to_json()
    function = next(func for func in ir["functions"] if func["name"] == "py.__main__.f")
    ops = function["ops"]
    targets = (
        _local_reads(ops, name)
        if binding == "parameter"
        else _module_attr_accesses(ops, "module_get_global", name)
    )
    call = _positional_call(ops, targets, 1, parameters=function["params"])
    (definition,) = (op for op in ops if op.get("kind") == "func_new")
    assert definition["task_kind"] == "generator"
    assert any(func["name"] == definition["s_value"] for func in ir["functions"])
    (generator_alloc,) = (op for op in ops if op.get("kind") == "alloc_task")
    callable_obj, outer_iterable, prepared_iterator = generator_alloc["args"]
    assert callable_obj == definition["out"]
    producers = {op["out"]: op for op in ops if "out" in op}
    iterator = producers[prepared_iterator]
    assert iterator["kind"] == "iter"
    assert iterator["args"] == [outer_iterable]
    assert outer_iterable in _local_reads(ops, "data")
    assert call["args"][1] == generator_alloc["out"]
    assert ops.index(iterator) < ops.index(generator_alloc) < ops.index(call)
    if binding != "parameter":
        # Capture the callable before eager outer-iterator acquisition, which
        # can invoke Python and replace the module's reducer binding.
        assert ops.index(producers[call["args"][0]]) < ops.index(iterator)
    result_prefix = "__molt_sum_acc_" if name == "sum" else f"__molt_{name}_result_"
    assert not any(
        op.get("kind") == "loop_start"
        or (op.get("var") or "").startswith(result_prefix)
        or (
            op.get("kind") == "builtin_func"
            and op.get("s_value") == f"molt_{name}_builtin"
        )
        for op in ops
    )


def test_globals_pop_specializes_only_with_live_builtin_identity() -> None:
    ir = compile_to_tir(
        "globals().pop('_require_intrinsic', None)\n"
        "def f():\n"
        "    return globals().pop('_require_intrinsic', None)\n"
    )

    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )
    # At module scope the discarded literal pop is a tolerant global delete
    # (HF-844): it reaches no namespace mapping.
    constants = {op["out"]: op.get("s_value") for op in main_ops if "out" in op}
    deletes = [
        op for op in main_ops if op.get("kind") == "module_del_global_if_present"
    ]
    assert [constants[op["args"][1]] for op in deletes] == ["_require_intrinsic"]
    assert all(op.get("kind") not in {"dict_pop", "call_indirect"} for op in main_ops)
    deferred_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )
    # The module may replace globals before the deferred function runs.
    live_globals = _module_attr_accesses(deferred_ops, "module_get_global", "globals")
    globals_call = _positional_call(deferred_ops, live_globals, 0)
    _pop, _pop_call, supplied = _method_call(
        deferred_ops, "pop", 2, receivers={globals_call["out"]}
    )
    producers = {op["out"]: op for op in deferred_ops if "out" in op}
    key = producers[supplied[0]]
    assert key["kind"] == "const_str" and key["s_value"] == "_require_intrinsic"
    assert producers[supplied[1]]["kind"] == "const_none"
    assert not any(op["kind"].startswith("callargs_") for op in deferred_ops)
    assert not any(op.get("kind") == "dict_pop" for op in deferred_ops)


@pytest.mark.parametrize(
    ("setup", "deletes_global"),
    [
        ("def identity(globals):\n    return globals\n", True),
        ("import builtins\nbuiltins.globals = dict\n", False),
        ("globals = dict\n", False),
    ],
)
def test_literal_namespace_delete_uses_the_binding_at_the_call(
    setup: str, deletes_global: bool
) -> None:
    ir = compile_to_tir(setup + "globals().pop('target', None)\n")
    main = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "molt_main")
    assert any(op["kind"] == "module_del_global_if_present" for op in main) == (
        deletes_global
    )


@pytest.mark.parametrize("name", ["dict", "globals", "locals", "vars"])
def test_shadowed_dictionary_constructor_does_not_bypass_method_dispatch(
    name: str,
) -> None:
    gen = SimpleTIRGenerator()
    gen.visit(
        gen.prepare_source(
            f"def f({name}):\n    value = {name}()\n    return value.pop('key', None)\n"
        )
    )
    function = next(
        function
        for function in gen.to_json()["functions"]
        if function["name"] == "py.__main__.f"
    )
    ops = function["ops"]
    assert not any(op.get("kind") == "dict_pop" for op in ops)
    constructor = _positional_call(
        ops,
        _local_reads(ops, name),
        0,
        parameters=function["params"],
    )
    assert any(
        op["kind"] == "frame_home_store" and op["args"] == [constructor["out"]]
        for op in ops
    )
    attribute, _call, supplied = _method_call(ops, "pop", 2)
    assert attribute["args"][0] in _binding_reads(ops, {constructor["out"]})
    producers = {op["out"]: op for op in ops if "out" in op}
    key = producers[supplied[0]]
    assert key["kind"] == "const_str" and key["s_value"] == "key"
    assert producers[supplied[1]]["kind"] == "const_none"
    assert not any(op["kind"].startswith("callargs_") for op in ops)


def test_dict_comprehension_uses_exact_dict_ops() -> None:
    ir = compile_to_tir(
        "def f():\n"
        "    data = {i: i for i in (0, 1, 2, 3, 4)}\n"
        "    values = data.values()\n"
        "    inverted = {v: k for k, v in data.items()}\n"
        "    return values, inverted\n"
    )
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )

    assert sum(op.get("kind") == "dict_set" for op in func_ops) == 2
    assert all(op.get("kind") != "store_index" for op in func_ops)
    # The comprehension owns both dictionary stores. Its consumer must
    # observe the live home, which a frame writer can replace.
    producers = {op["out"] for op in func_ops if op["kind"] == "dict_new"}
    assert len(producers) == 2
    assert {op["args"][0] for op in func_ops if op["kind"] == "dict_set"} == producers
    assert not any(op["kind"] == "call_indirect" for op in func_ops)
    methods = [op for op in func_ops if op["kind"] == "load_method"]
    assert [op["s_value"] for op in methods] == ["values", "items"]
    calls = [op for op in func_ops if op["kind"] == "call_loaded_method"]
    assert [call["args"] for call in calls] == [
        [op["var"], op["out"]] for op in methods
    ]


def test_internal_module_function_import_calls_live_binding() -> None:
    gen = SimpleTIRGenerator(
        known_modules={"molt.gpu.tensor"},
        direct_call_modules={"molt.gpu.tensor"},
    )
    gen.visit(
        gen.prepare_source(
            "from molt.gpu.tensor import tensor_linear\n"
            "def f(x, w):\n"
            "    return tensor_linear(x, w)\n"
        )
    )
    ir = gen.to_json()
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )
    call = _positional_call(
        func_ops,
        _module_attr_accesses(func_ops, "module_get_global", "tensor_linear"),
        2,
    )
    assert call["args"][1] in _local_reads(func_ops, "x")
    assert call["args"][2] in _local_reads(func_ops, "w")
    assert not any(
        op.get("kind") in {"call", "call_guarded"}
        and op.get("s_value") == "py.molt.gpu.tensor.tensor_linear"
        for op in func_ops
    ), func_ops
    assert all(
        op.get("kind") not in {"call_bind", "callargs_new"} for op in func_ops
    ), func_ops


def test_internal_module_imported_class_ctor_calls_live_binding() -> None:
    ir = compile_to_tir(
        "from molt.gpu.tensor import Tensor\ndef f(x):\n    return Tensor(x)\n"
    )
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )
    call = _positional_call(
        func_ops, _module_attr_accesses(func_ops, "module_get_global", "Tensor"), 1
    )
    assert call["args"][1] in _local_reads(func_ops, "x")
    assert all(
        not (
            op.get("kind") == "call"
            and op.get("s_value") == "py.molt.gpu.tensor.Tensor"
        )
        for op in func_ops
    ), func_ops


def test_internal_module_vararg_function_import_preserves_supplied_tuple() -> None:
    source = "from molt.gpu.tensor import zeros\ndef f():\n    return zeros((2, 3))\n"
    gen = SimpleTIRGenerator()
    gen.visit(gen.prepare_source(source))
    ir = gen.to_json()
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )
    call = _positional_call(
        func_ops, _module_attr_accesses(func_ops, "module_get_global", "zeros"), 1
    )
    _shared_tuple(gen, source, func_ops, call["args"][1], (2, 3))
    assert all(
        not (
            op.get("kind") == "call" and op.get("s_value") == "py.molt.gpu.tensor.zeros"
        )
        for op in func_ops
    ), func_ops


@pytest.fixture(scope="module")
def tensor_module_ops() -> dict[str, list[SimpleIROp]]:
    path = Path("src/molt/gpu/tensor.py")
    # Lower once, using real module identity so relative imports have custody.
    gen = SimpleTIRGenerator(module_name="molt.gpu.tensor", source_path=str(path))
    gen.visit(gen.prepare_source(path.read_text(encoding="utf-8")))
    return {
        function["name"]: function["ops"] for function in gen.to_json()["functions"]
    }


def test_tensor_linear_uses_internal_fast_tensor_wrap_helper(tensor_module_ops) -> None:
    func_ops = tensor_module_ops["py.molt.gpu.tensor.tensor_linear"]
    slots = _cpython_local_slots(
        Path("src/molt/gpu/tensor.py").read_text(encoding="utf-8"), "tensor_linear"
    )
    helpers = _module_attr_accesses(func_ops, "module_get_global", "_tensor_from_parts")
    call = _positional_call(func_ops, helpers, 6)
    bits, dtype, size, fmt, shape, tensor_dtype = call["args"][1:]
    assert bits in _local_reads(func_ops, "out_bits", slot=slots["out_bits"])
    assert dtype in _local_reads(func_ops, "result_dtype", slot=slots["result_dtype"])
    assert fmt in _local_reads(func_ops, "result_format", slot=slots["result_format"])
    assert shape in _local_reads(func_ops, "out_shape", slot=slots["out_shape"])
    assert tensor_dtype in _local_reads(
        func_ops, "result_dtype", slot=slots["result_dtype"]
    )
    product = next(op for op in func_ops if op.get("out") == size)
    assert product["kind"] == "mul"
    assert product["args"][0] in _local_reads(func_ops, "outer", slot=slots["outer"])
    assert product["args"][1] in _local_reads(
        func_ops, "out_features", slot=slots["out_features"]
    )


@pytest.mark.parametrize(
    "function, helper",
    [
        ("tensor_reshape_view", "_tensor_from_buffer"),
        ("tensor_data_list", "_buffer_to_list"),
    ],
)
def test_tensor_view_helpers_use_internal_fast_wrap_helpers(
    tensor_module_ops, function: str, helper: str
) -> None:
    ops = tensor_module_ops[f"py.molt.gpu.tensor.{function}"]
    helpers = _module_attr_accesses(ops, "module_get_global", helper)
    reshape = function == "tensor_reshape_view"
    call = _positional_call(ops, helpers, 3 if reshape else 2)
    producers = {op["out"]: op for op in ops if "out" in op}
    attrs = [(call["args"][1], "_buf")]
    if reshape:
        slots = _cpython_local_slots(
            Path("src/molt/gpu/tensor.py").read_text(encoding="utf-8"), function
        )
        assert call["args"][2] in _local_reads(ops, "shape", slot=slots["shape"])
        attrs.append((call["args"][3], "_dtype"))
    else:
        attrs.append((call["args"][2], "size"))
    for value, attr in attrs:
        access = producers[value]
        assert access["kind"] == "get_attr_generic_obj"
        assert access["s_value"] == attr
        assert access["args"][0] in _local_reads(ops, "x")


def test_internal_module_intrinsic_alias_import_calls_live_binding() -> None:
    gen = SimpleTIRGenerator(
        source_path=toolchain_logical_path(("stdlib", "abc.py")),
        module_name="abc",
        stdlib_allowlist={"abc", "_abc"},
        known_modules={"abc", "_abc"},
        module_functions={"_abc": {}, "abc": {}},
    )
    gen.visit(
        gen.prepare_source(
            "from _abc import _abc_init\ndef f(x):\n    return _abc_init(x)\n"
        )
    )
    ir = gen.to_json()
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.abc.f"
    )
    call = _positional_call(
        func_ops, _module_attr_accesses(func_ops, "module_get_global", "_abc_init"), 1
    )
    assert call["args"][1] in _local_reads(func_ops, "x")
    assert all(
        not (op.get("kind") == "call" and op.get("s_value") == "py._abc._abc_init")
        for op in func_ops
    ), func_ops


def test_tensor_linear_family_helpers_inline_result_format_selection(
    tensor_module_ops,
) -> None:
    for func_name in (
        "py.molt.gpu.tensor.tensor_linear",
        "py.molt.gpu.tensor.tensor_linear_split_last_dim",
        "py.molt.gpu.tensor.tensor_linear_squared_relu_gate_interleaved",
    ):
        func_ops = tensor_module_ops[func_name]
        assert not _module_attr_accesses(
            func_ops, "module_get_global", "_preferred_float_format"
        )
        assert all(
            not (
                op.get("kind") == "call"
                and op.get("s_value") == "py.molt.gpu.tensor._preferred_float_format"
            )
            for op in func_ops
        ), (func_name, func_ops)


def _assert_optional_loader_is_python_call(
    ir: dict[str, object], intrinsic_name: str
) -> None:
    functions = ir["functions"]
    assert isinstance(functions, list)
    ops = next(func["ops"] for func in functions if func["name"] == "molt_main")
    producers = {op["out"]: op for op in ops if "out" in op}
    (publication,) = (
        op
        for op in ops
        if op.get("kind") == "module_set_attr"
        and producers[op["args"][1]].get("s_value") == "_load_optional_intrinsic"
    )
    created = producers[publication["args"][2]]
    assert created["kind"] == "func_new"
    assert created["s_value"] in {func["name"] for func in functions}
    targets = _module_attr_accesses(
        ops, "module_get_global", "_load_optional_intrinsic"
    )
    # During module initialization the published, freshly created callable is
    # also an authoritative operand; a redundant global reload is not required.
    targets.append(created["out"])
    (call,) = (
        op
        for op in ops
        if op.get("kind") in {"call_func", "call_guarded"} and op["args"][0] in targets
    )
    assert len(call["args"]) == 2
    assert ops.index(created) < ops.index(publication) < ops.index(call)
    if call["kind"] == "call_guarded":
        assert call["args"][0] == created["out"]
        assert call["s_value"] == created["s_value"]
    callee_index = ops.index(producers[call["args"][0]])
    assert not any(
        op["kind"].startswith("callargs_") for op in ops[callee_index : ops.index(call)]
    )
    argument = producers[call["args"][1]]
    assert argument["kind"] == "const_str" and argument["s_value"] == intrinsic_name
    assert any(
        op.get("kind") == "module_set_attr"
        and producers[op["args"][1]].get("s_value") == "_MOLT_GPU"
        and op["args"][2] == call["out"]
        for op in ops
    )
    assert not any(
        op.get("kind") == "builtin_func" and op.get("s_value") == intrinsic_name
        for op in ops
    )


@pytest.mark.parametrize("annotation", ["", ": object"])
def test_fake_optional_intrinsic_loader_preserves_python_calls(annotation: str) -> None:
    ir = compile_to_tir(
        "def _load_optional_intrinsic(name):\n"
        "    return None\n"
        f"_MOLT_GPU{annotation} = _load_optional_intrinsic('molt_gpu_linear_contiguous')\n"
        "def f(a, b, c, d, e, f0, g, h):\n"
        "    if _MOLT_GPU is not None:\n"
        "        return _MOLT_GPU(a, b, c, d, e, f0, g, h)\n"
        "    return None\n"
    )
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )
    _assert_optional_loader_is_python_call(ir, "molt_gpu_linear_contiguous")
    call = _positional_call(
        func_ops, _module_attr_accesses(func_ops, "module_get_global", "_MOLT_GPU"), 8
    )
    for argument, name in zip(
        call["args"][1:], ("a", "b", "c", "d", "e", "f0", "g", "h")
    ):
        assert argument in _local_reads(func_ops, name)
    assert not any(
        op.get("kind") == "call" and op.get("s_value") == "molt_gpu_linear_contiguous"
        for op in func_ops
    ), func_ops


@pytest.mark.parametrize("annotation", ["", ": object"])
def test_fake_optional_intrinsic_loader_does_not_reserve_python_symbol(
    annotation: str,
) -> None:
    source = (
        "def _load_optional_intrinsic(name):\n"
        "    return None\n"
        f"_MOLT_GPU{annotation} = _load_optional_intrinsic("
        "'molt_gpu_tensor__tensor_linear_split_last_dim')\n"
        "def tensor_linear_split_last_dim(a, b, c):\n"
        "    if _MOLT_GPU is not None:\n"
        "        return _MOLT_GPU(a, b, c)\n"
        "    return None\n"
    )
    gen = SimpleTIRGenerator(
        source_path="molt/gpu/tensor.py",
        module_name="molt.gpu.tensor",
        module_execution_kind="module",
    )
    gen.visit(gen.prepare_source(source, filename="molt/gpu/tensor.py"))
    ir = gen.to_json()

    function_names = [func["name"] for func in ir["functions"]]
    assert "py.molt.gpu.tensor.tensor_linear_split_last_dim" in function_names
    assert not any(
        name.startswith("py.molt.gpu.tensor.tensor_linear_split_last_dim_")
        for name in function_names
    ), function_names

    func_ops = next(
        func["ops"]
        for func in ir["functions"]
        if func["name"] == "py.molt.gpu.tensor.tensor_linear_split_last_dim"
    )
    _assert_optional_loader_is_python_call(
        ir, "molt_gpu_tensor__tensor_linear_split_last_dim"
    )
    call = _positional_call(
        func_ops, _module_attr_accesses(func_ops, "module_get_global", "_MOLT_GPU"), 3
    )
    for argument, name in zip(call["args"][1:], ("a", "b", "c")):
        assert argument in _local_reads(func_ops, name)
    # The fake loader returns None: no direct call reaches the intrinsic.
    assert not any(
        op.get("kind") == "call"
        and op.get("s_value") == "molt_gpu_tensor__tensor_linear_split_last_dim"
        for op in func_ops
    ), func_ops


def test_getattr_without_default_preserves_live_binding_and_two_arguments() -> None:
    ir = compile_to_tir("def f(obj):\n    return getattr(obj, 'missing_attr')\n")
    func_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "py.__main__.f"
    )
    call = _positional_call(
        func_ops, _module_attr_accesses(func_ops, "module_get_global", "getattr"), 2
    )
    assert call["args"][1] in _local_reads(func_ops, "obj")
    argument = next(op for op in func_ops if op.get("out") == call["args"][2])
    assert argument["kind"] == "const_str" and argument["s_value"] == "missing_attr"
    assert not any(
        op.get("kind") in {"get_attr_name", "get_attr_name_default"} for op in func_ops
    ), func_ops


@pytest.mark.parametrize(
    "binding",
    [
        "async def probe(anext):\n    return await anext(value=42)\n",
        "async def probe(value):\n    anext = value\n    return await anext(value=42)\n",
        "anext = replacement\nasync def probe():\n    return await anext(value=42)\n",
        "from helpers import completed as anext\nasync def probe():\n    return await anext(value=42)\n",
    ],
)
def test_await_anext_uses_live_callable_and_keyword_binder(binding: str) -> None:
    gen = SimpleTIRGenerator(
        module_name="main",
        known_modules={"helpers", "main"},
        stdlib_allowlist={"helpers"},
    )
    gen.visit(gen.prepare_source(binding))
    ops = next(
        function["ops"]
        for function in gen.to_json()["functions"]
        if function["name"] == "py.main.probe_poll"
    )
    # The live callable binds the keyword: one call_keywords, no builder.
    assert any(
        op["kind"] == "call_keywords" and op["keyword_names"] == ["value"] for op in ops
    )
    assert not any(op["kind"] in {"anext", "call_async"} for op in ops)


def test_except_builtin_spelling_uses_local_handler_value() -> None:
    ir = compile_to_tir(
        "def probe(ValueError, error):\n"
        "    try:\n        raise error\n"
        "    except ValueError:\n        return 'caught'\n"
    )
    ops = next(fn["ops"] for fn in ir["functions"] if fn["name"] == "py.__main__.probe")
    handlers = _local_reads(ops, "ValueError")

    assert any(
        op["kind"] == "call"
        and op.get("s_value") == "molt_exception_match_handler"
        and op["args"][1] in handlers
        for op in ops
    )
    assert not any(op["kind"] == "exception_match_builtin" for op in ops)


@pytest.mark.parametrize(
    "hint", ["list", "tuple", "dict", "range", "iter", "generator", "async_iter"]
)
def test_async_iterator_acquisition_keeps_runtime_protocol_for_every_hint(
    hint: str,
) -> None:
    gen = SimpleTIRGenerator()
    value = MoltValue("value", type_hint=hint)
    result = gen._emit_aiter(value)
    assert result is not value
    acquisition = next(op for op in gen.current_ops if op.result is result)
    assert acquisition.kind == "AITER"
    assert acquisition.args == [value]


def test_async_for_termination_matches_canonical_exception_class() -> None:
    ir = compile_to_tir(
        "async def probe(values):\n    async for value in values:\n        pass\n"
    )
    ops = next(
        fn["ops"] for fn in ir["functions"] if fn["name"] == "py.__main__.probe_poll"
    )
    matches = [op for op in ops if op["kind"] == "exception_match_builtin"]
    # Acquisition and resumed completion enter the same lexical handler.
    assert len(matches) == 1
    assert matches[0]["value"] == BUILTIN_EXCEPTION_CODES["StopAsyncIteration"]
    assert "s_value" not in matches[0]
    anext_index = next(i for i, op in enumerate(ops) if op["kind"] == "anext")
    transfer = ops[anext_index + 1]
    assert transfer["kind"] == "check_exception"
    handler = transfer["value"]
    assert any(
        op["kind"] == "try_start" and op["value"] == handler for op in ops[:anext_index]
    )
    landing = next(
        i
        for i, op in enumerate(ops)
        if op["kind"] == "label" and op["value"] == handler
    )
    assert ops[landing + 1]["kind"] == "try_end"
    # Zero-cost: termination opens the level acquisition never paid for,
    # before it reads the pending exception.
    assert ops[landing + 2]["kind"] == "exception_push"
    assert ops[landing + 3]["kind"] == "exception_last_pending"
    assert not any(op["kind"] == "exception_push" for op in ops[:landing])
    transition = next(i for i, op in enumerate(ops) if op["kind"] == "state_transition")
    resumed_check = next(
        op for op in ops[transition + 1 :] if op["kind"] == "check_exception"
    )
    assert resumed_check["value"] == handler
    assert not any(op["kind"] == "exception_kind" for op in ops)


@pytest.mark.parametrize(
    ("source", "symbol", "arity"),
    [
        ("async def probe(value):\n    return await value\n", "molt_get_awaitable", 1),
        (
            "def probe(handler, error):\n    try:\n        raise error\n"
            "    except handler:\n        return 1\n",
            "molt_exception_match_handler",
            2,
        ),
        ("def probe(iterator):\n    yield from iterator\n", "molt_iterator_throw", 2),
        (
            "def probe(base):\n    class Inner(base):\n        pass\n    return Inner\n",
            "molt_class_prepare_statement",
            3,
        ),
        (
            "def probe(base):\n    class Inner(base):\n        pass\n    return Inner\n",
            "molt_class_finish_statement",
            3,
        ),
    ],
)
def test_internal_protocol_calls_do_not_materialize_callable_objects(
    source: str, symbol: str, arity: int
) -> None:
    gen = SimpleTIRGenerator(
        known_modules={"json", "importlib"}, stdlib_allowlist={"json", "importlib"}
    )
    gen.visit(gen.prepare_source(source))
    ops = [op for function in gen.to_json()["functions"] for op in function["ops"]]
    calls = [op for op in ops if op["kind"] == "call" and op.get("s_value") == symbol]
    assert calls
    assert all(len(op["args"]) == arity for op in calls)
    assert not any(
        op["kind"] == "builtin_func" and op.get("s_value") == symbol for op in ops
    )


@pytest.mark.parametrize("arity", [0, 2])
def test_internal_intrinsic_calls_require_full_abi_before_emitting(arity: int) -> None:
    from molt.frontend.diagnostics import FrontendRejection

    gen = SimpleTIRGenerator()
    before = list(gen.current_ops)
    with pytest.raises(FrontendRejection, match="requires 1 ABI arguments"):
        gen._emit_intrinsic_call("molt_get_awaitable", [MoltValue("arg")] * arity)
    assert gen.current_ops == before


def test_internal_intrinsic_calls_keep_raw_abi_and_unknown_refusals() -> None:
    from molt.frontend.diagnostics import FrontendRejection

    gen = SimpleTIRGenerator()
    before = list(gen.current_ops)
    with pytest.raises(KeyError):
        gen._emit_intrinsic_call("molt_no_such_intrinsic", [])
    with pytest.raises(FrontendRejection, match="raw non-callable ABI"):
        gen._emit_intrinsic_call("molt_dict_getitem_borrowed", [])
    assert gen.current_ops == before


def test_internal_intrinsic_calls_preserve_existing_result_destination() -> None:
    gen = SimpleTIRGenerator()
    start = len(gen.current_ops)
    iterator, error = MoltValue("iterator"), MoltValue("error")
    destination = MoltValue("pair", type_hint="tuple")
    result = gen._emit_intrinsic_call(
        "molt_iterator_throw", [iterator, error], result=destination
    )
    assert result is destination
    emitted = gen.current_ops[start:]
    (call,) = [op for op in emitted if op.kind == "CALL"]
    assert call.kind == "CALL"
    assert call.args == ["molt_iterator_throw", iterator, error]
    assert call.result is destination
    assert any(op.kind == "CHECK_EXCEPTION" for op in emitted)
    assert not any(op.kind in {"BUILTIN_FUNC", "CALL_FUNC"} for op in emitted)


def test_await_operand_uses_shared_runtime_protocol() -> None:
    gen = SimpleTIRGenerator()
    value = MoltValue("value", type_hint="Any")
    result = gen._emit_awaitable_transform(value)
    calls = [op for op in gen.current_ops if op.kind == "CALL"]
    assert len(calls) == 1
    assert calls[0].args == ["molt_get_awaitable", value]
    assert calls[0].result is result
    assert not any(op.kind in {"BUILTIN_FUNC", "CALL_FUNC"} for op in gen.current_ops)
    assert not any(
        op.kind in {"HASATTR_NAME", "GETATTR_NAME"} for op in gen.current_ops
    )


@pytest.mark.parametrize("module_name", ["molt_init_example", "namespace_probe"])
@pytest.mark.parametrize("chunked", [False, True])
def test_python_frames_do_not_inherit_module_roles_from_symbol_spelling(
    module_name, chunked
):
    generator = SimpleTIRGenerator(
        module_name=module_name,
        target_python=(3, 14),
        module_chunking=chunked,
        module_chunk_max_ops=1,
    )
    generator.visit(
        generator.prepare_source("""
marker = "lexical"
generated_lambda = lambda value: ("generated-lambda", value)
generated_expression = (value for value in (1, 2))
def lambda_1(value):
    return "source-lambda", value
def genexpr_1(value):
    return "source-genexpr", value
class MethodOwner:
    def probe(self, value):
        return "method", value
def MethodOwner_probe(value):
    return "module", value
def molt_init_probe(value):
    global marker
    marker = value
    del marker
    return globals(), locals()["value"]
def molt_module_chunk_1(value):
    raise ValueError(value)
def __molt_module_chunk_1(value):
    class Annotated:
        if value:
            field: int = 1
    return Annotated
""")
    )
    functions = generator.to_json()["functions"]
    selected = {
        "molt_init_probe",
        "molt_module_chunk_1",
        "__molt_module_chunk_1",
        "lambda_1",
        "genexpr_1",
    }
    checked = set()
    for function in functions:
        name = function["name"]
        if name == "molt_main" or name in generator.module_chunk_symbols:
            continue
        assert not any(op["kind"] == "module_cache_del" for op in function["ops"]), (
            "Python function failure must not unpublish its defining module",
            name,
        )
        source_name = generator.func_symbol_names.get(name)
        if source_name in selected:
            assert any(op["kind"] == "trace_enter_slot" for op in function["ops"]), name
            checked.add(source_name)
    assert checked == selected
    assert (
        sum(
            generator.func_symbol_names.get(function["name"]) == "<lambda>"
            for function in functions
        )
        == 1
    )
    assert (
        sum(
            generator.func_symbol_names.get(function["name"]) == "MethodOwner_probe"
            for function in functions
        )
        == 2
    )


@pytest.mark.parametrize("kind", ["async", "generator", "async_generator"])
@pytest.mark.parametrize("stateful_first", [False, True])
def test_stateful_poll_symbols_do_not_overwrite_source_functions(kind, stateful_first):
    definitions = {
        "async": "async def probe(value): return value",
        "generator": "def probe(value): yield value",
        "async_generator": "async def probe(value): yield value",
    }
    stateful = definitions[kind]
    ordinary = "def probe_poll(value): return ('ordinary', value)"
    source = "\n".join((stateful, ordinary) if stateful_first else (ordinary, stateful))
    generator = SimpleTIRGenerator(module_name="symbol_ownership")
    generator.visit(generator.prepare_source(source))
    functions = generator.to_json()["functions"]
    ordinary_bodies = [
        function
        for function in functions
        if generator.func_symbol_names.get(function["name"]) == "probe_poll"
    ]
    stateful_bodies = [
        function
        for function in functions
        if generator.funcs_map[function["name"]].get("stateful_frame_plan") is not None
    ]
    assert len(ordinary_bodies) == len(stateful_bodies) == 1
    assert ordinary_bodies[0]["name"] != stateful_bodies[0]["name"]
    assert ordinary_bodies[0]["params"] == ["value"]
    assert stateful_bodies[0]["params"] == ["self"]


def test_repeated_source_definition_retains_each_callable_body():
    generator = SimpleTIRGenerator(module_name="symbol_redefinition")
    generator.visit(
        generator.prepare_source("""
async def probe(value):
    return "first", value
saved = probe
def probe_poll(value):
    return "ordinary-poll", value
def probe(value):
    return "second", value
""")
    )
    functions = generator.to_json()["functions"]
    assert (
        sum(
            generator.func_symbol_names.get(function["name"]) == "probe"
            for function in functions
        )
        == 2
    )
    assert (
        sum(
            generator.func_symbol_names.get(function["name"]) == "probe_poll"
            for function in functions
        )
        == 1
    )


def test_namespace_inplace_update_keeps_frontend_relative_transaction() -> None:
    prefix = "exposed = globals()\nexposed |= {'__package__': 'other'}\n"
    namespace = {"__package__": "pkg"}
    exec(compile(prefix, "<inplace-import-anchor-oracle>", "exec"), namespace)
    assert namespace["__package__"] == "other"
    generator = SimpleTIRGenerator(module_name="pkg.entry", target_python=(3, 12))
    generator.visit(generator.prepare_source(prefix + "from .child import value\n"))
    main_ops = next(
        function["ops"]
        for function in generator.to_json()["functions"]
        if function["name"] == "molt_main"
    )
    assert ("child", ("value",), 1) in _import_transaction_details(main_ops)
    assert ("pkg.child", ("value",), 0) not in _import_transaction_details(main_ops)


@pytest.mark.parametrize(
    "prefix",
    [
        "g = ((__package__ := 'other') for _ in (0,))\nlist(g)\n",
        "exposed = globals()\ndef rebind():\n    exposed['__package__'] = 'other'\nrebind()\n",
        "exposed = (globals(),)\nconsume(*exposed)\n",
        "consume(*[globals()])\n",
    ],
)
def test_deferred_and_starred_mutation_keep_frontend_relative_transaction(prefix):
    def consume(namespace):
        namespace["__package__"] = "other"

    namespace = {"__package__": "pkg", "consume": consume}
    exec(compile(prefix, "<deferred-frontend-oracle>", "exec"), namespace)
    assert namespace["__package__"] == "other"
    generator = SimpleTIRGenerator(module_name="pkg.entry", target_python=(3, 12))
    generator.visit(generator.prepare_source(prefix + "from .child import value\n"))
    main_ops = next(
        function["ops"]
        for function in generator.to_json()["functions"]
        if function["name"] == "molt_main"
    )
    assert ("child", ("value",), 1) in _import_transaction_details(main_ops)
    assert ("pkg.child", ("value",), 0) not in _import_transaction_details(main_ops)


@pytest.mark.parametrize("name", ["sorted", "enumerate", "format", "compile"])
def test_public_builtin_parameter_roles_match_cpython(name: str) -> None:
    import inspect

    signature = inspect.signature(getattr(builtins, name))
    expected = [(p.name, p.kind) for p in signature.parameters.values()]
    if name == "compile":
        # Existing six-slot compile ABI does not yet admit _feature_version.
        expected = [p for p in expected if p[0] != "_feature_version"]
    spec = BUILTIN_FUNC_SPECS[name]
    actual = (
        [(p, inspect.Parameter.POSITIONAL_ONLY) for p in spec.params]
        + [(p, inspect.Parameter.POSITIONAL_OR_KEYWORD) for p in spec.pos_or_kw_params]
        + [(p, inspect.Parameter.KEYWORD_ONLY) for p in spec.kwonly_params]
    )
    assert actual == expected


@pytest.mark.parametrize(
    "source,runtime_name",
    [
        ("sorted([2, 1], reverse=True)", "molt_sorted_builtin"),
        ("sorted([2, 1], None, True)", "molt_sorted_builtin"),
        ("enumerate(iterable=[2], start=4)", "molt_enumerate_builtin"),
        ("format(12, format_spec='x')", "molt_format_builtin"),
        ("compile(source='1', filename='x', mode='eval')", "molt_compile_builtin"),
    ],
)
def test_public_builtin_role_calls_use_live_binder(
    source: str, runtime_name: str
) -> None:
    # A keyword stack call is one call_keywords; the runtime binds both forms
    # on the live builtin (HF-670).
    expected = "call_keywords" if "=" in source else "call_bind"
    assert _first_builtin_call_kind(source, runtime_name) == expected


@pytest.mark.parametrize(
    "body",
    [
        "async for value in values: pass",
        "result = [value async for value in values]",
        "result = {value async for value in values}",
        "result = {value: value async for value in values}",
        "result = (value async for value in values)",
    ],
)
def test_async_iteration_inside_handler_keeps_only_lexical_stack_owners(
    body: str,
) -> None:
    source = (
        "async def probe(values):\n"
        "    try:\n        raise RuntimeError('outer')\n"
        "    except RuntimeError:\n"
        "        try:\n" + indent(body, "            ") + "\n"
        "        finally:\n            await cleanup()\n"
    )
    # CPython admits the source and its existing differential companion proves
    # handled identity across immediate/awaited termination and failure.
    compile(source, "<iteration-custody>", "exec")
    ir = compile_to_tir(source)
    pushes = 0
    for function in ir["functions"]:
        ops = function["ops"]
        for index, op in enumerate(ops):
            if op["kind"] == "exception_push":
                pushes += 1
                # A level opens a lexical region or, zero-cost, a handler or
                # failure continuation right after its region end.
                assert (
                    ops[index + 1]["kind"] == "try_start"
                    or ops[index - 1]["kind"] == "try_end"
                ), function["name"]
    assert pushes > 0


@pytest.mark.parametrize("prefix", ["def", "async def"])
def test_except_star_captures_and_clears_replacement_before_cleanup(
    prefix: str,
) -> None:
    source = (
        f"{prefix} probe():\n"
        "    try:\n        raise ExceptionGroup('group', [ValueError(), TypeError()])\n"
        "    except* ValueError as caught:\n        raise RuntimeError('replacement')\n"
        "    except* TypeError as caught:\n        consume(caught)\n"
    )
    compile(source, "<except-star-custody>", "exec")
    ir = compile_to_tir(source)
    captured = 0
    for function in ir["functions"]:
        ops = function["ops"]
        positions = {
            op.get("out"): index for index, op in enumerate(ops) if op.get("out")
        }
        for op in ops:
            if op["kind"] != "list_append":
                continue
            position = positions.get(op["args"][1])
            if position is None:
                continue
            pending = ops[position]
            if pending["kind"] == "binding_alias":
                pending = ops[positions[pending["args"][0]]]
                assert ops[position - 1] is pending
            if pending["kind"] != "exception_last_pending":
                continue
            # The observation owns its result before clear; no potentially
            # raising cleanup/append may see the old pending replacement.
            assert ops[position + 1]["kind"] == "exception_clear"
            captured += 1
    assert captured == 2


def test_known_anext_default_acquires_through_runtime_call_before_await() -> None:
    gen = SimpleTIRGenerator(module_name="main")
    result = gen._try_emit_named_builtin_iter_call(
        _call_expr("anext(1, 2)"), PythonIdentity.BUILTIN_ANEXT, False
    )
    ops = gen.current_ops
    call_index = next(
        i
        for i, op in enumerate(ops)
        if op.kind == "CALL" and op.args[0] == "molt_anext_builtin"
    )
    assert ops[call_index].result is result
    assert len(ops[call_index].args) == 3
    assert ops[call_index + 1].kind == "CHECK_EXCEPTION"
    assert not any(op.kind == "CALL_ASYNC" for op in ops)


def test_iter_overload_uses_one_public_callable_declaration() -> None:
    spec = BUILTIN_FUNC_SPECS["iter"]
    assert spec.runtime == "molt_iter_builtin"
    assert spec.params == ("obj", "sentinel")
    assert len(spec.defaults) == 1
    assert isinstance(spec.defaults[0], ast.Name)
    assert spec.defaults[0].id == "__molt_missing__"
    ir = compile_to_tir("result = iter(lambda: None, None)\n")
    ops = [op for function in ir["functions"] for op in function["ops"]]
    assert not any(op.get("s_value") == "molt_iter_sentinel" for op in ops)
    assert any(op.get("s_value") == spec.runtime for op in ops)


@pytest.mark.parametrize("source", ["iter()", "iter(1, 2, 3)", "iter(1, sentinel=2)"])
def test_invalid_iter_shape_defers_to_argument_binding(source: str) -> None:
    from molt.frontend.visitors.call_dispatch_common import CALL_NOT_HANDLED

    gen = SimpleTIRGenerator(module_name="main")
    initial_ops = list(gen.current_ops)
    result = gen._try_emit_named_builtin_iter_call(
        _call_expr(source), PythonIdentity.BUILTIN_ITER, False
    )
    assert result is CALL_NOT_HANDLED
    assert gen.current_ops == initial_ops


@pytest.mark.parametrize(
    "source, name",
    [
        ("iter(1, 2)", PythonIdentity.BUILTIN_ITER),
        ("next(1, 2)", PythonIdentity.BUILTIN_NEXT),
        ("getattr(1, 2, 3)", PythonIdentity.BUILTIN_GETATTR),
    ],
)
def test_positional_diagnostic_policy_does_not_force_call_packing(
    source: str, name: PythonIdentity
) -> None:
    # A proven positional-range builtin is one direct call of its runtime
    # entry: no function object, no packing, no generic dispatch.
    gen = SimpleTIRGenerator(module_name="main")
    gen._try_emit_named_builtin_fallback_call(_call_expr(source), name, False)
    runtime = BUILTIN_FUNC_SPECS[BUILTIN_NAMES_BY_IDENTITY[name]].runtime
    assert any(
        op.kind == "CALL" and op.args and op.args[0] == runtime
        for op in gen.current_ops
    )
    assert not any(
        op.kind in {"CALL_BIND", "CALL_FUNC", "BUILTIN_FUNC"} for op in gen.current_ops
    )
