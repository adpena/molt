from __future__ import annotations

import ast
from pathlib import Path

import pytest

from tests.host_tool_fixtures import host_ir_verifier as host_ir_verifier

from tests.namespace_summary_test_support import rust_own_namespace_writes

from molt.frontend.class_model import (
    ClassModel,
    ConstructorRefusal,
    DataclassSpec,
    Field,
    InstanceLayout,
    LayoutRefusal,
)
from molt.frontend import (
    ClassId,
    DeclaredClass,
    MoltOp,
    MoltValue,
    SimpleTIRGenerator,
)
from molt.frontend.lowering.serialization_context import SerializationContext

pytestmark = pytest.mark.usefixtures("host_syntax_facts")

POINT = ClassId("exact_class_authority", "Point")
RECORD = ClassId("exact_class_authority", "Record")
ELSEWHERE_POINT = ClassId("elsewhere", "Point")


def _class_model(
    class_id: ClassId,
    *,
    binding_name: str,
    fields: dict[str, int],
    layout_version: int = 0,
    module_level: bool = False,
    dataclass: bool = False,
    exposed: bool = False,
    dynamic: bool = False,
) -> ClassModel:
    """A sealed class model with only the facts a test sets."""
    return ClassModel(
        class_id=class_id,
        binding_name=binding_name,
        bases=(),
        linearization=(class_id,),
        layout=InstanceLayout(
            tuple(Field(name, offset, None) for name, offset in fields.items()),
            8 * (len(fields) + 1),
            LayoutRefusal.MULTIPLE_BASES if dynamic else None,
        ),
        module_level=module_level,
        definition_exposed=exposed,
        binding_proven=False,
        custom_metaclass=False,
        decorated=False,
        layout_version=layout_version,
        members=(),
        possible_data_descriptors=frozenset(),
        dataclass=DataclassSpec((), None) if dataclass else None,
        constructor=ConstructorRefusal("test"),
    )


@pytest.mark.parametrize("kind", ["GETATTR", "GUARDED_GETATTR", "GETATTR_GENERIC_PTR"])
def test_attribute_serialization_is_independent_of_global_cache_allocation(
    kind: str,
) -> None:
    owner = MoltValue("owner")
    args = {
        "GETATTR": [owner, "x", POINT],
        "GUARDED_GETATTR": [owner, MoltValue("version"), "x", POINT],
        "GETATTR_GENERIC_PTR": [owner, "x"],
    }[kind]
    generators = [SimpleTIRGenerator(), SimpleTIRGenerator()]
    for generator in generators + generators[::-1]:
        context = SerializationContext([], set(), None)
        assert generator._serialize_object_attr_op(
            MoltOp(kind, args, MoltValue("result")), context
        )
        assert context.json_ops == [
            {
                "kind": "get_attr_generic_ptr",
                "args": ["owner"],
                "s_value": "x",
                "out": "result",
            }
        ]


def test_guarded_field_serialization_uses_only_class_layout_authority() -> None:
    # The op carries the ClassId bound at emission; serialization reads that
    # class's offsets, and the wire names the class statement the guard trusts
    # (HF-220), never a class operand.
    generator = SimpleTIRGenerator()
    generator.classes[POINT] = _class_model(
        POINT,
        fields={"x": 8},
        binding_name="Point",
    )
    context = SerializationContext([], set(), None)
    assert generator._serialize_object_attr_op(
        MoltOp(
            "GUARDED_GETATTR",
            [MoltValue("owner"), MoltValue("version"), "x", POINT],
            MoltValue("result"),
            metadata={"class_definition": POINT.definition_symbol},
        ),
        context,
    )
    assert context.json_ops == [
        {
            "kind": "guarded_field_get",
            "args": ["owner", "version"],
            "s_value": "x",
            "value": 8,
            "class_definition": "class:exact_class_authority:Point",
            "out": "result",
        }
    ]


def _ops(source: str, *, function: str | None = None) -> list[MoltOp]:
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    generator.visit(generator.prepare_source(source))
    if function is not None:
        return generator.funcs_map[function]["ops"]
    return [
        op
        for function in generator.funcs_map.values()
        for op in function.get("ops", [])
    ]


def _serialized_body(source: str, name: str) -> list[dict]:
    # Inspect the emitted owner. A Rust function has no Python visitor ops.
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    generator.visit(generator.prepare_source(source))
    return next(
        body["ops"]
        for body in generator.to_json()["functions"]
        if body["name"] == f"py.exact_class_authority.{name}"
    )


def _attribute_ops(ops: list[MoltOp], attr: str) -> list[MoltOp]:
    result = []
    for op in ops:
        position = 2 if op.kind in {"GUARDED_GETATTR", "GUARDED_SETATTR"} else 1
        if len(op.args) > position and op.args[position] == attr:
            result.append(op)
    return result


def test_deferred_constructor_call_does_not_publish_lexical_class_as_exact() -> None:
    ops = _serialized_body(
        "class Point:\n"
        "    x: int\n"
        "\n"
        "def mutate():\n"
        "    point = Point()\n"
        "    point.x = 1\n",
        "mutate",
    )
    stores = [op for op in ops if op.get("s_value") == "x"]
    assert any(
        op["kind"] in {"set_attr_generic_obj", "set_attr_generic_ptr"} for op in stores
    )
    assert not any(op["kind"] in {"set_attr", "object_new_bound"} for op in ops)
    assert not any(
        op.get("proven_target") for op in ops if op["kind"].startswith("call")
    )


@pytest.mark.parametrize(
    "source",
    [
        (
            "class Point:\n"
            "    x: int\n"
            "    def __new__(cls):\n"
            "        return object()\n"
            "point = Point()\n"
            "point.x = 1\n"
        ),
        (
            "class Meta(type):\n"
            "    def __call__(cls):\n"
            "        return object()\n"
            "class Point(metaclass=Meta):\n"
            "    x: int\n"
            "point = Point()\n"
            "point.x = 1\n"
        ),
        (
            "def replace(cls):\n"
            "    return object\n"
            "@replace\n"
            "class Point:\n"
            "    x: int\n"
            "point = Point()\n"
            "point.x = 1\n"
        ),
        ("class Point:\n    x: int\nAlias = Point\npoint = Alias()\npoint.x = 1\n"),
        (
            "class Point:\n"
            "    x: int\n"
            "def dishonest() -> Point:\n"
            "    return object()\n"
            "point = dishonest()\n"
            "point.x = 1\n"
        ),
        (
            "class Base:\n"
            "    x: int\n"
            "class Point(Base):\n"
            "    def __new__(cls):\n"
            "        return Base()\n"
            "point = Point()\n"
            "point.x = 1\n"
        ),
        (
            "class Other:\n"
            "    x: int\n"
            "class Point:\n"
            "    x: int\n"
            "    def __init__(self):\n"
            "        self.__class__ = Other\n"
            "point = Point()\n"
            "point.x = 1\n"
        ),
        (
            "class Other:\n"
            "    x: int\n"
            "def replace_class(value):\n"
            "    value.__class__ = Other\n"
            "class Point:\n"
            "    x: int\n"
            "    def __init__(self):\n"
            "        replace_class(self)\n"
            "point = Point()\n"
            "point.x = 1\n"
        ),
    ],
    ids=[
        "custom-new",
        "custom-metaclass",
        "decorated-replacement",
        "class-alias",
        "dishonest-annotation",
        "subclass-custom-new",
        "init-class-reassignment",
        "init-callback-class-reassignment",
    ],
)
def test_runtime_selected_constructor_shapes_never_authorize_fixed_layout(
    source: str,
) -> None:
    ops = _ops(source)
    stores = _attribute_ops(ops, "x")
    assert any(
        op.kind in {"SETATTR_GENERIC_OBJ", "SETATTR_GENERIC_PTR"} for op in stores
    )
    assert all(
        op.result.exact_class is None
        for op in ops
        if op.kind in {"CALL_BIND", "CALL_FUNC", "CALL_GUARDED"}
    )


def test_exact_binding_alias_and_lowered_value_drive_direct_field_consumers() -> None:
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    first_field_op = len(generator.current_ops)
    generator.classes[POINT] = _class_model(
        POINT,
        fields={"x": 24},
        layout_version=7,
        module_level=True,
        binding_name="Point",
    )
    allocated = generator._stamp_exact_class(
        MoltValue("allocated_point", type_hint=DeclaredClass(POINT)), POINT
    )
    generator._update_exact_local("point", None, allocated)
    alias = generator._stamp_exact_class(
        MoltValue("alias_value", type_hint=DeclaredClass(POINT)), POINT
    )
    generator._update_exact_local("alias", ast.Name(id="point", ctx=ast.Load()), alias)
    generator._emit_guarded_getattr(alias, "x", POINT, obj_name="alias")
    exact_alias = generator._stamp_exact_class(
        MoltValue("exact_alias", type_hint=DeclaredClass(POINT)), POINT
    )
    generator._emit_guarded_setattr(
        exact_alias,
        "x",
        MoltValue("one", type_hint="int"),
        POINT,
    )

    assert [op.kind for op in generator.current_ops[first_field_op:]] == [
        "GETATTR",
        "CHECK_EXCEPTION",
        "SETATTR",
        "CHECK_EXCEPTION",
    ]


def test_rebinding_an_exact_alias_clears_layout_authority() -> None:
    ops = _ops(
        "class Point:\n"
        "    x: int\n"
        "def replacement():\n"
        "    return object()\n"
        "point = Point()\n"
        "alias = point\n"
        "alias = replacement()\n"
        "alias.x = 1\n"
    )

    stores = _attribute_ops(ops, "x")
    assert any(
        op.kind in {"SETATTR_GENERIC_OBJ", "SETATTR_GENERIC_PTR"} for op in stores
    )
    assert all(op.kind != "SETATTR" for op in stores)


@pytest.mark.parametrize(
    ("name", "expected"),
    [('f"field_{key}"', "GETATTR"), ('f"__{key}__"', "GUARDED_GETATTR")],
)
def test_computed_member_name_that_excludes_class_preserves_direct_field_access(
    name: str, expected: str
) -> None:
    from molt.compiler_analysis.python_namespace_graph import (
        graph_python_namespace_writes,
    )
    from tests.namespace_summary_test_support import (
        rust_namespace_summary,
        rust_own_namespace_writes,
    )

    writes = rust_namespace_summary(f"setattr(obj, {name}, value)").foreign_writes
    premise = graph_python_namespace_writes(
        writes, lambda _name: None, writer=("patch", Path("patch.py"))
    ).premise(Path("point.py"), frozenset(), opaque_activation_sources=())
    source = (
        "class Point:\n"
        "    x: int\n"
        "    def __init__(self, x):\n"
        "        assert x >= 0\n"
        "        self.x = x\n"
        "print(Point(1).x)\n"
    )
    generator = SimpleTIRGenerator(
        module_name="exact_class_authority",
        namespace_premise=premise,
        namespace_own_writes=rust_own_namespace_writes(source),
    )
    generator.visit(generator.prepare_source(source))
    entry = generator.funcs_map["molt_main"]["ops"]
    assert any(op.kind == "OBJECT_NEW_BOUND" for op in entry)
    assert [op.kind for op in _attribute_ops(entry, "x")] == [expected]


def test_arbitrary_callback_expires_reachable_exact_instance_fact() -> None:
    ops = _ops(
        "class Point:\n"
        "    x: int\n"
        "def mutate(value):\n"
        "    value.__class__ = object\n"
        "point = Point()\n"
        "mutate(point)\n"
        "point.x = 1\n"
    )

    stores = _attribute_ops(ops, "x")
    assert stores[-1].kind in {
        "SETATTR_GENERIC_OBJ",
        "SETATTR_GENERIC_PTR",
        "GUARDED_SETATTR",
    }


@pytest.mark.parametrize(
    "flow",
    [
        "if flag:\n    point = Point()\n",
        "if flag:\n    point = Point()\nelse:\n    point = replacement()\n",
        "while flag:\n    point = Point()\n    break\n",
        "for unused in values:\n    point = Point()\n",
        "try:\n    point = Point()\n    replacement()\nexcept Exception:\n    pass\n",
        "match flag:\n    case True:\n        point = Point()\n    case _:\n        pass\n",
    ],
    ids=["if-only", "if-else", "while", "for", "try", "match"],
)
def test_non_taken_paths_cannot_publish_exact_class_after_join(flow: str) -> None:
    ops = _ops(
        "class Point:\n    x: int\n"
        "def replacement():\n    return object()\n"
        "flag = replacement()\nvalues = replacement()\npoint = replacement()\n"
        + flow
        + "point.x = 13\n"
    )
    stores = _attribute_ops(ops, "x")
    assert stores
    assert stores[-1].kind in {
        "SETATTR_GENERIC_OBJ",
        "SETATTR_GENERIC_PTR",
        "GUARDED_SETATTR",
    }


def test_method_self_is_not_an_exact_receiver_identity() -> None:
    ops = _serialized_body(
        "class Point:\n    x: int\n    def mutate(self):\n        self.x = 19\n",
        "Point_mutate",
    )
    (guard,) = [op for op in ops if op["kind"] == "guarded_field_set"]
    assert guard["s_value"] == "x"
    assert (
        guard["class_definition"]
        == ClassId("exact_class_authority", "Point").definition_symbol
    )
    assert not any(op["kind"] == "store" for op in ops)


def test_lowered_exact_result_is_the_binding_publication_authority() -> None:
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    lowered = generator._stamp_exact_class(
        MoltValue("lowered_record", type_hint=DeclaredClass(RECORD)), RECORD
    )
    generator._update_exact_local(
        "record",
        ast.Call(func=ast.Name(id="factory", ctx=ast.Load()), args=[], keywords=[]),
        lowered,
    )

    assert generator.exact_locals["record"].class_id == RECORD
    assert generator._exact_class_for_value(lowered) == RECORD
    loaded_record = generator._stamp_exact_class(
        MoltValue("loaded_record", type_hint=DeclaredClass(RECORD)), RECORD
    )
    assert generator._exact_class_for_value(loaded_record, "record") == RECORD


def test_expired_named_and_temporary_facts_cannot_resurrect() -> None:
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    lowered = generator._stamp_exact_class(
        MoltValue("lowered_point", type_hint=DeclaredClass(POINT)), POINT
    )
    generator._update_exact_local("point", None, lowered)

    generator._expire_exact_class_facts()

    assert generator._exact_class_for_value(lowered) is None
    assert generator._exact_class_for_value(lowered, "point") is None


def test_old_receiver_cannot_borrow_same_name_republished_fact() -> None:
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    old_receiver = generator._stamp_exact_class(
        MoltValue("old_point", type_hint=DeclaredClass(POINT)), POINT
    )
    generator._update_exact_local("point", None, old_receiver)

    generator._expire_exact_class_facts()
    fresh_receiver = generator._stamp_exact_class(
        MoltValue("fresh_point", type_hint=DeclaredClass(POINT)), POINT
    )
    generator._update_exact_local("point", None, fresh_receiver)

    assert generator._exact_class_for_value(fresh_receiver, "point") == POINT
    assert generator._exact_class_for_value(old_receiver, "point") is None


def test_comprehension_scope_does_not_restore_fact_across_callback_epoch() -> None:
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    generator._publish_exact_local("point", POINT)
    restore = generator._mask_exact_binding_projection({"point"})

    generator._expire_exact_class_facts()
    restore()

    assert generator._exact_class_for_name("point") is None


def test_hoisted_layout_assumption_expires_with_its_exact_fact() -> None:
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    generator._publish_exact_local("point", POINT)
    generator.loop_guard_assumptions.append(
        {"point": (POINT, True, generator.exact_class_token)}
    )
    assert generator._loop_guard_assumption("point", POINT) is True

    generator._expire_exact_class_facts()

    assert generator._loop_guard_assumption("point", POINT) is None


def test_loop_callback_cannot_reuse_pre_callback_access_on_next_iteration() -> None:
    ops = _serialized_body(
        "from dataclasses import dataclass\n"
        "@dataclass\n"
        "class Other:\n"
        "    x: int\n"
        "@dataclass\n"
        "class Point:\n"
        "    x: int\n"
        "def mutate(value):\n"
        "    value.__class__ = Other\n"
        "def read():\n"
        "    point = Point(0)\n"
        "    index = 0\n"
        "    while index < 2:\n"
        "        before = point.x\n"
        "        mutate(point)\n"
        "        index += 1\n"
        "    return before\n",
        "read",
    )
    assert any(
        op["kind"] == "get_attr_generic_obj" and op.get("s_value") == "x" for op in ops
    )
    assert not any(op["kind"] in {"dataclass_get", "get_attr"} for op in ops)


def test_matching_branch_facts_publish_one_live_join_authority() -> None:
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    generator._publish_exact_local("point", POINT)
    left = generator._snapshot_live_exact_bindings()
    left_token = generator.exact_class_token
    generator._advance_exact_class_token()
    generator._publish_exact_local("point", POINT)
    right = generator._snapshot_live_exact_bindings()
    right_token = generator.exact_class_token

    generator.exact_locals = generator._join_exact_binding_states(
        left, left_token, right, right_token
    )

    assert generator._exact_class_for_name("point") == POINT


def test_exact_dataclass_value_uses_the_attribute_protocol() -> None:
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    generator.classes[RECORD] = _class_model(
        RECORD,
        fields={"value": 0},
        dataclass=True,
        binding_name="Record",
    )
    record = generator._stamp_exact_class(
        MoltValue("record", type_hint=DeclaredClass(RECORD)), RECORD
    )
    node = ast.Attribute(
        value=ast.Name(id="record", ctx=ast.Load()),
        attr="value",
        ctx=ast.Load(),
    )

    generator._emit_attribute_load(node, record, None, RECORD)

    assert any(op.kind == "GETATTR_GENERIC_OBJ" for op in generator.current_ops)


@pytest.mark.parametrize("options, offsets", [("", (0, 8)), ("(slots=True)", ())])
def test_required_dataclass_layout(options: str, offsets: tuple[int, ...]) -> None:
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    generator.visit(
        generator.prepare_source(
            "from dataclasses import dataclass\n"
            f"@dataclass{options}\nclass Record:\n    x: int\n    y: int\n"
        )
    )
    record = generator.classes[RECORD]
    assert record.dataclass is not None
    assert tuple(field.offset for field in record.layout.fields) == offsets
    assert all(field.hint is None for field in record.layout.fields)
    assert isinstance(record.constructor, ConstructorRefusal)


def test_dataclass_type_hint_does_not_authorize_direct_field_storage() -> None:
    ops = _serialized_body(
        "from dataclasses import dataclass\n"
        "@dataclass\n"
        "class Record:\n"
        "    value: int\n"
        "def touch(record: Record):\n"
        "    before = record.value\n"
        "    record.value = 2\n"
        "    setattr(record, 'value', 3)\n"
        "    return getattr(record, 'value')\n",
        "touch",
    )
    kinds = {op["kind"] for op in ops}
    assert not kinds & {"dataclass_get", "dataclass_set"}
    assert {"get_attr_generic_obj", "set_attr_generic_obj"} <= kinds


@pytest.mark.parametrize(
    ("default", "default_kind"),
    [("fallback()", "CALL_GUARDED"), ("1 // 0", "FLOORDIV")],
    ids=["callback", "raising-primitive"],
)
def test_getattr_default_dataflow_preserves_evaluation_order(
    default: str, default_kind: str
) -> None:
    ops = _ops(
        "class Point:\n"
        "    x: int\n"
        "def fallback():\n"
        "    return 3\n"
        "def read(point: Point):\n"
        "    def receiver(): return point\n"
        f"    return getattr(receiver(), 'x', {default})\n",
        function="py.exact_class_authority.read",
    )
    strings = {op.result.name: op.args[0] for op in ops if op.kind == "CONST_STR"}
    callee = next(
        op
        for op in ops
        if op.kind == "MODULE_GET_GLOBAL" and strings.get(op.args[1].name) == "getattr"
    )
    access = next(
        op for op in ops if op.kind == "CALL_FUNC" and op.args[0] is callee.result
    )
    assert len(access.args) == 4
    assert strings[access.args[2].name] == "x"
    default_op = next(op for op in ops if op.result is access.args[3])
    assert default_op.kind == default_kind
    if default_kind == "CALL_GUARDED":
        # The guard checks the live global read, not a cached callable.
        fallback = next(op for op in ops if op.result is default_op.args[0])
        assert fallback.kind == "MODULE_GET_GLOBAL"
        assert strings[fallback.args[1].name] == "fallback"
        assert default_op.metadata["target"] == "py.exact_class_authority.fallback"
    assert ops.index(callee) < ops.index(default_op) < ops.index(access)


@pytest.mark.parametrize(
    "declaration",
    [
        "class Native(list):\n    value: int\n",
        "class Base(list):\n    value: int\nclass Native(Base):\n    extra: int\n",
        "class Native(list):\n    __slots__ = ('value',)\n",
    ],
)
def test_native_base_layout_never_publishes_inferred_prefix_offsets(
    declaration: str,
) -> None:
    generator = SimpleTIRGenerator(module_name="native_base_layout")
    generator.visit(generator.prepare_source(declaration))
    assert not generator.classes[ClassId("native_base_layout", "Native")].layout.static
    ops = [
        op
        for function in generator.funcs_map.values()
        for op in function.get("ops", [])
    ]
    assert not any(
        op.kind == "CONST_STR" and op.args == ["__molt_field_offsets__"] for op in ops
    )


def _emit_guard(
    generator: SimpleTIRGenerator, operation: str, class_id: ClassId
) -> list[MoltOp]:
    first_op = len(generator.current_ops)
    owner = MoltValue("owner", type_hint=DeclaredClass(class_id))
    if operation == "read":
        generator._emit_guarded_getattr(owner, "x", class_id)
    elif operation == "write":
        generator._emit_guarded_setattr(owner, "x", MoltValue("value"), class_id)
    else:
        generator._emit_layout_guard(owner, class_id)
    return generator.current_ops[first_op:]


def _assert_guard_names_statement(ops: list[MoltOp], class_id: ClassId) -> None:
    """One guard names ``class_id``'s statement and reads no class binding."""
    guards = [
        op
        for op in ops
        if op.kind in {"GUARDED_GETATTR", "GUARDED_SETATTR", "GUARD_LAYOUT"}
    ]
    assert len(guards) == 1
    assert (guards[0].metadata or {}) == {
        "class_definition": class_id.definition_symbol
    }
    assert not any(
        op.kind
        in {
            "DICT_GET",
            "LOAD_VAR",
            "CLOSURE_LOAD",
            "MODULE_GET_GLOBAL",
            "MODULE_IMPORT",
            "MODULE_CACHE_GET",
            "RAISE",
        }
        for op in ops
    )


@pytest.mark.parametrize("operation", ["read", "write", "loop"])
def test_synthesized_layout_guards_name_their_class_statement(operation: str) -> None:
    # HF-220: a guard outside the defining scope trusts the class statement,
    # not the module binding, so rebinding the name cannot redirect it.
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    generator.current_func_name = "retained_method"
    generator.classes[POINT] = _class_model(
        POINT,
        fields={"x": 8},
        module_level=True,
        binding_name="Point",
    )
    _assert_guard_names_statement(_emit_guard(generator, operation, POINT), POINT)


def test_optional_layout_identity_does_not_change_explicit_source_name() -> None:
    source = "class Point:\n    x: int\n    def read(self):\n        return self.x, Point, __class__\n"
    ops = _ops(source, function="py.exact_class_authority.Point_read")
    strings = {op.result.name: op.args[0] for op in ops if op.kind == "CONST_STR"}
    assert any(
        op.kind == "MODULE_GET_GLOBAL" and strings.get(op.args[1].name) == "Point"
        for op in ops
    )
    # The guard names the statement; only the explicit source read loads it.
    # (The class's PEP 649 ``__annotate__`` reads its own namespace for
    # ``int``; that evaluator is not this method's guard.)
    assert not any(op.kind == "DICT_GET" for op in ops)
    assert any(
        (op.metadata or {}).get("class_definition") == POINT.definition_symbol
        for op in ops
        if op.kind == "GUARDED_GETATTR"
    )


@pytest.mark.parametrize("operation", ["read", "write", "loop"])
def test_external_layout_identity_does_not_import_or_read_module(
    operation: str,
) -> None:
    # An imported class's guard names the exporting statement directly: no
    # import, module read or binding is needed to construct it.
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    generator.current_func_name = "retained_method"
    generator.classes[ELSEWHERE_POINT] = _class_model(
        ELSEWHERE_POINT,
        fields={"x": 8},
        module_level=True,
        binding_name="Point",
    )
    ops = _emit_guard(generator, operation, ELSEWHERE_POINT)
    _assert_guard_names_statement(ops, ELSEWHERE_POINT)
    assert ELSEWHERE_POINT.definition_symbol == "class:elsewhere:Point"


@pytest.mark.parametrize("target_minor", [12, 15])
def test_retained_layout_differential_capsule_uses_the_live_receiver(
    target_minor: int,
) -> None:
    source = (
        Path(__file__).parent / "differential/basic/attribute_lookup_transactions.py"
    )
    gen = SimpleTIRGenerator(target_python=(3, target_minor))
    gen.visit(gen.prepare_source(source.read_text(encoding="utf-8")))
    functions = gen.to_json()["functions"]
    from tests.test_frontend_builtin_call_lowering import _binding_reads, _local_reads

    # A method can guard the original statement. A backedge may replace
    # the entry operand. Neither path may resolve the class binding again.
    for method, kind in (
        ("read", "guarded_field_get"),
        ("write", "guarded_field_set"),
        ("loop", "get_attr_generic_obj"),
    ):
        ops = next(
            function["ops"]
            for function in functions
            if function["name"].endswith(f".RetainedLayoutOwner_{method}")
        )
        (access,) = [
            op for op in ops if op["kind"] == kind and op["s_value"] == "value"
        ]
        if method != "loop":
            assert (
                access["class_definition"]
                == ClassId(gen.module_name, "RetainedLayoutOwner").definition_symbol
            )
        assert access["args"][0] in _binding_reads(ops, _local_reads(ops, "self"))
        assert not any(
            op["kind"] == "dict_get" or op.get("s_value") == "RetainedLayoutOwner"
            for op in ops
        )
        if method == "loop" and target_minor >= 13:
            # A loop-carried callback may write to self through a live frame.
            loads = {
                op["out"]
                for op in ops
                if op["kind"] == "frame_home_load" and op["value"] == 0
            }
            assert access["args"][0] in {
                op["out"]
                for op in ops
                if op["kind"] == "binding_alias" and op["args"][0] in loads
            }


@pytest.mark.parametrize("local", [False, True], ids=["global-alias", "local-alias"])
def test_external_layout_identity_ignores_imported_aliases(local: bool) -> None:
    # Aliases of an imported class are bindings; the guard names the class
    # statement and reads none of them.
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    generator.current_func_name = "retained_method"
    generator.funcs_map["retained_method"] = generator.funcs_map["molt_main"].copy()
    generator.classes[ELSEWHERE_POINT] = _class_model(
        ELSEWHERE_POINT,
        fields={"x": 8},
        module_level=True,
        binding_name="Point",
    )
    generator.global_imported_names["Point"] = "unrelated"
    if local:
        generator.imported_names["Alias"] = "elsewhere"
        generator.imported_attr_names["Alias"] = "Point"
        generator.local_imported_names.add("Alias")
        generator.locals["Alias"] = MoltValue("imported_alias", type_hint="type")
    else:
        generator.global_imported_names["Alias"] = "elsewhere"
        generator.global_imported_attr_names["Alias"] = "Point"
    ops = _emit_guard(generator, "read", ELSEWHERE_POINT)
    _assert_guard_names_statement(ops, ELSEWHERE_POINT)


@pytest.mark.parametrize("operation", ["read", "write", "loop"])
@pytest.mark.parametrize("storage", ["local", "cell", "global"])
def test_local_class_guard_reads_no_class_storage(operation: str, storage: str) -> None:
    # A function-local class statement's guard names the statement wherever
    # its binding lives; the binding may be rebound or unbound.
    generator = SimpleTIRGenerator(module_name="exact_class_authority")
    generator.current_func_name = "retained_method"
    generator.funcs_map["retained_method"] = generator.funcs_map["molt_main"].copy()
    generator.classes[POINT] = _class_model(
        POINT,
        fields={"x": 8},
        binding_name="Point",
    )
    generator.unbound_check_names.add("Point")
    if storage == "global":
        generator.global_decls.add("Point")
    elif storage == "cell":
        generator.boxed_locals["Point"] = MoltValue("point_cell", type_hint="cell")
    else:
        generator.locals["Point"] = MoltValue("point_binding", type_hint="type")
        generator.scope_assigned.add("Point")
    ops = _emit_guard(generator, operation, POINT)
    _assert_guard_names_statement(ops, POINT)
    assert not any(
        arg == MoltValue("point_cell", type_hint="cell")
        for op in ops
        for arg in op.args
    )


@pytest.mark.parametrize(
    "returned",
    [
        "None",
        "True",
        "7",
        "1.5",
        "'sentinel'",
        "{'marker': 23}",
        "type('Existing', (), {'marker': 'original'})",
    ],
)
@pytest.mark.parametrize("metaclass_is_type", [False, True])
def test_metaclass_return_does_not_authorize_layout_mutation(
    returned: str, metaclass_is_type: bool
) -> None:
    if metaclass_is_type:
        factory = (
            "class Meta(type):\n"
            "    def __new__(cls, name, bases, namespace):\n"
            "        events.append(namespace['marker'])\n"
            "        return result\n"
        )
    else:
        factory = (
            "def Meta(name, bases, namespace):\n"
            "    events.append(namespace['marker'])\n"
            "    return result\n"
        )
    source = (
        f"result = {returned}\nevents = []\n"
        + factory
        + "class Subject(metaclass=Meta):\n"
        "    marker = 42\n"
        "    def method(self):\n"
        "        return (__class__, self.marker)\n"
    )
    reference: dict = {}
    try:
        exec(compile(source, "metaclass_return.py", "exec"), reference)
    except RuntimeError as exc:
        # A returned type still has CPython's original-cell obligation; an
        # arbitrary non-type return deliberately bypasses that check.
        assert isinstance(reference["result"], type)
        assert str(exc).startswith("__class__ not set defining 'Subject'")
        assert "Subject" not in reference
    else:
        assert reference["Subject"] is reference["result"]
    assert reference["events"] == [42]
    if isinstance(reference["result"], type):
        assert reference["result"].marker == "original"

    # The native constructor owns storage. A class statement cannot infer
    # ownership from the type of an arbitrary metaclass return value.
    ops = _ops(source)
    assert all(
        op.kind not in {"CLASS_MERGE_LAYOUT", "CLASS_SET_LAYOUT_VERSION"} for op in ops
    )
    assert all(
        op.kind not in {"GUARDED_GETATTR", "GETATTR"}
        for op in _attribute_ops(ops, "marker")
    )


def test_generated_initializer_candidates_use_their_nested_declarations() -> None:
    from molt.frontend.class_model import guarded_initializer_candidate

    generator = SimpleTIRGenerator(module_name="generated")
    source = """from dataclasses import dataclass
def __init__(unrelated): return unrelated
@dataclass
class Pair:
    left: int
    right: int
@dataclass
class Single:
    item: int
@dataclass(init=False)
class NoInit:
    item: int
"""
    generator.visit(generator.prepare_source(source))
    functions = {f["name"]: f for f in generator.to_json()["functions"]}
    entry = functions["molt_main"]["ops"]
    stamps = {
        op["class_definition"] for op in entry if op["kind"] == "class_set_definition"
    }
    pairs = {}
    for owner, fields in (("Pair", ["left", "right"]), ("Single", ["item"])):
        model = generator.classes[ClassId("generated", owner)]
        assert isinstance(model, ClassModel)
        candidate = guarded_initializer_candidate(model)
        assert candidate is not None
        assert candidate.class_definition == model.class_id.definition_symbol
        assert candidate.class_definition in stamps
        assert isinstance(model.constructor, ConstructorRefusal)
        assert model.member("__init__") is None
        declaration = generator.callable_declarations[candidate.initializer_code]
        assert declaration["execution_kind"] == "sync"
        assert declaration["positional_or_keyword"] == ["self", *fields]
        assert declaration["freevars"] == []
        stores = [
            op["s_value"]
            for op in functions[candidate.initializer_code]["ops"]
            if op["kind"].startswith("set_attr")
        ]
        assert stores == fields
        make = [
            func
            for func in functions.values()
            if any(
                op["kind"] == "func_new"
                and op.get("s_value") == candidate.initializer_code
                for op in func["ops"]
            )
        ]
        assert len(make) == 1
        assert make[0]["params"] == ["captures"]
        assert (
            guarded_initializer_candidate(
                ClassModel.from_cache_record(model.cache_record())
            )
            == candidate
        )
        legacy = model.cache_record()
        del legacy["initializer_code_candidate"]
        assert (
            guarded_initializer_candidate(ClassModel.from_cache_record(legacy)) is None
        )
        pairs[owner] = candidate
    assert pairs["Pair"].initializer_code != pairs["Single"].initializer_code
    assert (
        guarded_initializer_candidate(generator.classes[ClassId("generated", "NoInit")])
        is None
    )


def test_generated_initializer_is_a_candidate_on_the_captured_class_call_in_a_closure() -> (
    None
):
    from molt.compiler_analysis.python_identity_catalog_generated import (
        ALL_INVALID_MEMBERS,
    )
    from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
    from molt.compiler_analysis.python_source_keys import python_node_source_key

    source = """from dataclasses import dataclass
@dataclass
class Record:
    value: int
def make(argument):
    def retry(): return argument()
    return Record(argument()), retry
"""
    tree = ast.parse(source)
    premise = PythonNamespacePremise(
        None,
        ALL_INVALID_MEMBERS,
        ALL_INVALID_MEMBERS,
        (),
        tuple(
            python_node_source_key(node)
            for node in ast.walk(tree)
            if isinstance(node, ast.ClassDef)
        ),
    )
    generator = SimpleTIRGenerator(
        module_name="generated",
        namespace_premise=premise,
        namespace_own_writes=rust_own_namespace_writes((source)),
    )
    generator.visit(generator.prepare_source(source))
    functions = {f["name"]: f for f in generator.to_json()["functions"]}
    ops = functions["py.generated.make"]["ops"]
    (call,) = [op for op in ops if op["kind"] == "call_class_candidate"]
    (argument,) = [op for op in ops if op["kind"] == "call_func"]
    assert call["args"][1] == argument["out"]
    assert ops.index(argument) < ops.index(call)
    assert call["class_definition"] == "class:generated:Record"
    assert functions[call["s_value"]]["params"] == ["self", "value"]
    from molt.cli.function_references import FunctionReferenceIndex

    target = call["s_value"]
    references = FunctionReferenceIndex(
        [{"name": "candidate", "ops": [call]}, functions[target]]
    )
    assert target in references.closure().functions
    assert call["argument_custody"] == ["transferred", "transferred"]
    assert not call.get("proven_target")


def test_generated_initializer_with_captures_retains_its_closure_declaration() -> None:
    from molt.frontend.class_model import guarded_initializer_candidate

    generator = SimpleTIRGenerator(module_name="generated")
    generator.visit(
        generator.prepare_source("""from dataclasses import dataclass, field
@dataclass
class Captured:
    items: list = field(default_factory=list)
""")
    )
    model = generator.classes[ClassId("generated", "Captured")]
    code = model.initializer_code_candidate
    assert code is not None
    declaration = generator.callable_declarations[code]
    assert declaration["freevars"]
    functions = {f["name"]: f for f in generator.to_json()["functions"]}
    assert functions[code]["params"][0] == "__molt_closure__"
    assert any(
        op["kind"] == "func_new_closure" and op.get("s_value") == code
        for f in functions.values()
        for op in f["ops"]
    )
    assert not model.layout.static
    assert guarded_initializer_candidate(model) is None


@pytest.mark.parametrize(
    "writer",
    [
        "",
        "obj.read = lambda n: n - 10",
        "obj.__dict__['read'] = lambda n: n - 10",
        "Base.read = property(lambda self: lambda n: n + 7)",
        "Base.__getattribute__ = lambda self, name: lambda n: n + 42",
    ],
    ids=["closed", "instance-shadow", "instance-dict", "descriptor", "lookup-hook"],
)
@pytest.mark.usefixtures("host_ir_verifier")
def test_closure_method_receiver_uses_only_the_captured_exact_value(
    tmp_path: Path, writer: str
) -> None:
    from molt.cli.module_graph import _namespace_premise
    from molt.cli.module_resolution import _stdlib_root_path
    from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION
    from tests.namespace_summary_test_support import discover_filesystem
    from tools.check_ir_structure import verify_frontend_tir

    source = (
        """class Base:
    def read(self, n):
        return n + 1
class Subject(Base):
    pass
def use(argument):
    def retry(): return argument()
    return Subject().read(argument()), retry
obj = Subject()
"""
        + writer
        + "\nprint(use(lambda: 3))\n"
    )
    entry = tmp_path / "subject.py"
    entry.write_text(source, encoding="utf-8")
    graph = discover_filesystem(
        _DEFAULT_TARGET_PYTHON_VERSION,
        entry,
        [("program", tmp_path), ("stdlib", _stdlib_root_path())],
    )
    assert graph is not None
    (selected,) = graph.entries
    assert selected.module is not None
    premise = graph.modules[selected.module].premise
    assert premise is not None
    compiler = SimpleTIRGenerator(
        module_name="mod",
        namespace_premise=_namespace_premise(premise, 0),
        namespace_own_writes=rust_own_namespace_writes(source),
    )
    compiler.visit(compiler.prepare_source(source))
    ir = compiler.to_json()
    verified = verify_frontend_tir(ir)
    assert verified.ok, verified.errors
    ops = next(f["ops"] for f in ir["functions"] if f["name"] == "py.mod.use")
    (load,) = [op for op in ops if op["kind"] == "load_method"]
    if writer:
        assert not load.get("proven_target")
        assert not any(
            op["kind"] == "call_guarded" and op.get("proven_target") for op in ops
        )
        (fallback,) = [op for op in ops if op["kind"] == "call_loaded_method"]
        assert fallback["args"][:2] == [load["var"], load["out"]]
    else:
        (allocation,) = [op for op in ops if op["kind"] == "object_new_bound"]
        (argument,) = [op for op in ops if op["kind"] == "call_func"]
        (fast,) = [op for op in ops if op["kind"] == "call_guarded"]
        assert load["proven_target"] and fast["proven_target"]
        assert load["args"] == [allocation["out"]]
        assert fast["s_value"] == "py.mod.Base_read"
        assert fast["args"] == [load["var"], allocation["out"], argument["out"]]
        assert fast["argument_custody"] == ["transferred"] * 3
        assert ops.index(load) < ops.index(argument) < ops.index(fast)
