from __future__ import annotations

import ast

import pytest

from tests.host_tool_fixtures import host_ir_verifier as host_ir_verifier

from tests.compiled_declaration_support import compiled_declaration

from molt.frontend import SimpleTIRGenerator, compile_to_tir
from tools.check_ir_structure import verify_frontend_tir

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


def _function_names(source: str, target: tuple[int, int] | None = None) -> list[str]:
    if target is None:
        ir = compile_to_tir(source)
    else:
        gen = SimpleTIRGenerator(target_python=target)
        gen.visit(gen.prepare_source(source))
        ir = gen.to_json()
    return [func["name"] for func in ir["functions"]]


def test_eager_function_annotations_do_not_emit_dead_annotate_function() -> None:
    source = """
def f(value: int) -> str:
    return "ok"
"""

    # Eager annotations (before PEP 649, targets 3.12 and 3.13) need no
    # __annotate__ function.
    names = _function_names(source, (3, 13))

    assert not any("__annotate__" in name for name in names)


@pytest.mark.parametrize("minor", [12, 13, 14, 15])
def test_future_function_annotations_emit_evaluator_on_deferred_targets(
    minor: int,
) -> None:
    source = """
from __future__ import annotations

def f(value: int) -> str:
    return "ok"
"""

    names = _function_names(source, (3, minor))

    assert any("__annotate__" in name for name in names) is (minor >= 14)


@pytest.mark.parametrize("minor", [12, 13])
def test_eager_function_annotations_still_materialize_annotations_dict(
    minor: int,
) -> None:
    source = """
from __future__ import annotations

def f(value: int) -> str:
    return "ok"
"""
    generator = SimpleTIRGenerator(target_python=(3, minor))
    generator.visit(generator.prepare_source(source))
    ir = generator.to_json()
    main_ops = next(
        func["ops"] for func in ir["functions"] if func["name"] == "molt_main"
    )

    assert any(
        op.get("kind") == "set_attr_generic_obj"
        and op.get("s_value") == "__annotations__"
        for op in main_ops
    )


def _compile_for_python_314(source: str) -> dict[str, object]:
    generator = SimpleTIRGenerator(target_python=(3, 14))
    generator.visit(generator.prepare_source(source))
    return generator.to_json()


def _class_namespace_values(ops: list[dict[str, object]]) -> dict[str, object]:
    """Read the namespace actually passed to the authored class constructor:
    the static ``class_def`` pairs of a closed namespace, else the live
    mapping passed to ``molt_class_def_namespace``."""
    strings = {op["out"]: op["s_value"] for op in ops if op.get("kind") == "const_str"}
    static = [op for op in ops if op.get("kind") == "class_def"]
    if static:
        (definition,) = static
        args = definition["args"]
        assert isinstance(args, list)
        return {strings[key]: value for key, value in zip(args[2::2], args[3::2])}
    (constructor,) = [
        op
        for op in ops
        if op.get("kind") == "call" and op.get("s_value") == "molt_class_def_namespace"
    ]
    namespace = constructor["args"][2]
    strings = {op["out"]: op["s_value"] for op in ops if op.get("kind") == "const_str"}
    return {
        strings[op["args"][1]]: op["args"][2]
        for op in ops
        if op.get("kind") == "store_index"
        and op["args"][0] == namespace
        and op["args"][1] in strings
    }


@pytest.mark.parametrize(
    ("target", "eager_annotations"),
    [((3, 12), True), ((3, 13), True), ((3, 14), False), ((3, 15), False)],
)
def test_frontend_preserves_supported_target_python_feature_versions(
    target: tuple[int, int], eager_annotations: bool
) -> None:
    generator = SimpleTIRGenerator(target_python=target)
    assert generator.target_python == target
    assert generator.eager_annotations is eager_annotations


@pytest.mark.parametrize("target", [(3, 11), (3, 16), (3, 99), (4, 12)])
def test_frontend_rejects_unsupported_target_python_feature_version(
    target: tuple[int, int],
) -> None:
    with pytest.raises(
        ValueError,
        match=(
            rf"CPython {target[0]}\.{target[1]} is outside the supported target set: "
            r"3\.12, 3\.13, 3\.14, 3\.15"
        ),
    ):
        SimpleTIRGenerator(target_python=target)


def test_frontend_admission_uses_the_canonical_catalog(monkeypatch) -> None:
    import molt.target_python_policy as target_python_policy

    # Synthetic admission only: this does not claim Python 3.11 semantics.
    monkeypatch.setattr(
        target_python_policy, "SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS", ("3.14", "3.11")
    )
    for target, eager in (((3, 11), True), ((3, 14), False)):
        generator = SimpleTIRGenerator(target_python=target)
        assert generator.target_python == target
        assert generator.eager_annotations is eager
    for target in ((3, 12), (3, 13)):
        with pytest.raises(
            ValueError, match=r"outside the supported target set: 3\.11, 3\.14"
        ):
            SimpleTIRGenerator(target_python=target)


@pytest.mark.usefixtures("host_ir_verifier")
def test_python_314_class_annotations_have_one_lazy_execution_authority() -> None:
    ir = _compile_for_python_314(
        """
class C:
    value = 7
    observed: marker()
    captured: value
"""
    )
    verification = verify_frontend_tir(ir)
    assert verification.ok, verification.errors
    functions = {function["name"]: function for function in ir["functions"]}
    annotate_name = next(name for name in functions if "__annotate__" in name)
    annotate_ops = functions[annotate_name]["ops"]
    main_ops = functions["molt_main"]["ops"]

    child_defs = {op["out"]: op for op in annotate_ops if "out" in op}
    (namespace_lookup,) = [
        op
        for op in annotate_ops
        if op.get("s_value") == "molt_namespace_get"
        and child_defs[op["args"][1]].get("s_value") == "marker"
    ]
    (global_lookup,) = [
        op
        for op in annotate_ops
        if op["kind"] == "module_get_global"
        and child_defs[op["args"][1]].get("s_value") == "marker"
    ]

    def identity_source(value):
        while child_defs[value]["kind"] in {"identity_alias", "binding_alias"}:
            value = child_defs[value]["args"][0]
        return value

    (callee,) = [
        op
        for op in annotate_ops
        if op["kind"] == "phi"
        and [identity_source(value) for value in op["args"]]
        == [global_lookup["out"], namespace_lookup["out"]]
    ]
    (marker_call,) = [
        op
        for op in annotate_ops
        if op["kind"] == "call_func" and op["args"] == [callee["out"]]
    ]
    assert any(
        op["kind"] == "store_index"
        and child_defs[op["args"][1]].get("s_value") == "observed"
        and op["args"][2] == marker_call["out"]
        for op in annotate_ops
    )
    assert not any(op.get("s_value") == "marker" for op in main_ops)

    class_values = _class_namespace_values(main_ops)
    class_attr_names = set(class_values)
    assert "__annotate_func__" in class_attr_names
    assert "__annotate__" not in class_attr_names
    assert "__annotations__" not in class_attr_names
    assert not any(
        str(op.get("s_value", "")).startswith("__molt_annotations_exec_C_")
        for op in main_ops
    )
    definitions = {op["out"]: op for op in main_ops if "out" in op}
    constructor = next(
        op
        for op in main_ops
        if op.get("kind") == "func_new_closure" and op.get("s_value") == annotate_name
    )
    captures = definitions[constructor["args"][0]]["args"]
    assert class_values["__annotate_func__"] == constructor["out"]
    reads = [op for op in annotate_ops if op.get("kind") == "dict_get"]
    assert len(reads) == 2
    assert len({read["args"][0] for read in reads}) == 1
    loaded_map = child_defs[reads[0]["args"][0]]
    assert loaded_map["kind"] == "call" and loaded_map["s_value"] == "molt_cell_get"
    (loaded_cell_name,) = loaded_map["args"]
    capture = child_defs[loaded_cell_name]
    assert capture["kind"] == "call" and capture["s_value"] == "molt_closure_cell"
    closure, slot = capture["args"]
    assert closure == "__molt_closure__"
    capture_slot = child_defs[slot]["value"]
    execution_cell = definitions[captures[capture_slot]]
    assert execution_cell["kind"] == "call"
    assert execution_cell["s_value"] == "molt_cell_new"
    (execution_map,) = execution_cell["args"]
    assert definitions[execution_map]["kind"] == "dict_new"
    marks = [
        op
        for op in main_ops
        if op.get("kind") == "store_index" and op["args"][0] == execution_map
    ]
    assert len(marks) == 2
    assert (
        {definitions[mark["args"][1]]["value"] for mark in marks}
        == {child_defs[read["args"][1]]["value"] for read in reads}
        == {0, 1}
    )
    for mark in marks:
        flag = definitions[mark["args"][2]]
        assert flag["kind"] == "const_bool"
        assert type(flag["value"]) is int and flag["value"] == 1
    assert not any(execution_map == value for value in captures)


def test_python_314_module_annotation_execution_state_is_globally_resolvable() -> None:
    ir = _compile_for_python_314("observed: marker()\n")
    functions = {function["name"]: function for function in ir["functions"]}
    main_ops = functions["molt_main"]["ops"]
    annotate = next(
        function
        for name, function in functions.items()
        if name != "molt_main" and "__annotate__" in name
    )
    exec_map_keys = {
        op["out"]
        for op in main_ops
        if op.get("kind") == "const_str"
        and str(op.get("s_value", "")).startswith("__molt_annotations_exec___main___")
    }

    assert exec_map_keys
    assert any(
        op.get("kind") == "module_set_attr"
        and len(op.get("args", ())) >= 2
        and op["args"][1] in exec_map_keys
        for op in main_ops
    )
    assert any(op.get("kind") == "module_get_global" for op in annotate["ops"])


@pytest.mark.usefixtures("host_ir_verifier")
def test_python_314_type_parameter_annotations_capture_parent_frame_values() -> None:
    ir = _compile_for_python_314(
        """
class Box[T]:
    item: T
"""
    )
    annotate = next(
        function for function in ir["functions"] if "__annotate__" in function["name"]
    )

    # As CPython's compiler, the evaluator's argument zero lowers as the
    # hidden `.format` slot, so a source binding named `format` gets its own
    # home; the published code object names it `format` (co_varnames and the
    # signature; differential basic/annotate_format_parameter.py).
    assert annotate["params"] == ["__molt_closure__", ".format"]
    owner_ops, initializer = next(
        (function["ops"], op)
        for function in ir["functions"]
        for op in function["ops"]
        if op["kind"] == "function_init_compiled" and op["s_value"] == annotate["name"]
    )
    definitions = {op["out"]: op for op in owner_ops if op.get("out")}
    declaration = compiled_declaration(
        bytes(definitions[initializer["args"][4]]["bytes"])
    )
    assert declaration.varnames == ("format",)
    assert declaration.positional_count == declaration.posonly_count == 1
    assert any(
        op.get("kind") == "func_new_closure" and op.get("s_value") == annotate["name"]
        for function in ir["functions"]
        for op in function["ops"]
    )
    verification = verify_frontend_tir(ir)
    assert verification.ok, verification.errors


@pytest.mark.parametrize("explicit", ["__annotate__", "__annotations__"])
def test_python_314_generated_class_evaluator_preserves_explicit_metadata(
    explicit,
) -> None:
    ir = _compile_for_python_314(f"class C:\n    {explicit} = 42\n    item: int\n")
    main = next(func["ops"] for func in ir["functions"] if func["name"] == "molt_main")
    values = _class_namespace_values(main)
    assert {explicit, "__annotate_func__"} <= values.keys()
    definitions = {op["out"]: op for op in main if "out" in op}
    assert definitions[values[explicit]]["value"] == 42


@pytest.mark.parametrize(
    ("source", "open_namespace", "expected"),
    [
        # Names the body never binds resolve as in any function (PEP 649).
        ("class P:\n    def f(self, x: int) -> None: ...\n", False, False),
        # A name the body binds is read from the class mapping.
        ("class P:\n    T = int\n    def f(self, x: T): ...\n", False, True),
        ("class P:\n    T = int\n    y: T\n", False, True),
        # Implicit class-namespace dunders live only in the mapping.
        ("class P:\n    def f(self) -> __qualname__: ...\n", False, True),
        # __prepare__, a callback or reflection may add any name.
        ("class P:\n    def f(self, x: int): ...\n", True, True),
    ],
)
def test_class_annotation_evaluators_need_the_mapping_only_for_its_names(
    source: str, open_namespace: bool, expected: bool
) -> None:
    from molt.frontend.visitors.classes import class_annotations_need_namespace

    node = ast.parse(source).body[0]
    assert isinstance(node, ast.ClassDef)
    assert (
        class_annotations_need_namespace(
            node,
            analysis_requires=True,
            open_namespace=open_namespace,
            eager_annotations=False,
        )
        is expected
    )
    assert not class_annotations_need_namespace(
        node,
        analysis_requires=False,
        open_namespace=open_namespace,
        eager_annotations=False,
    )
