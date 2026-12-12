"""Typed class identity in the frontend (HF-203).

Class facts are keyed by ``ClassId`` (module, qualname, occurrence), never by a
class's spelling. These tests pin the identity rules; the differential tests in
``tests/differential/basic/class_*`` pin the runtime behavior against CPython.
"""

from __future__ import annotations

import ast

import pytest

from tests.namespace_summary_test_support import rust_own_namespace_writes

from molt.compiler_analysis.python_namespace_graph import PythonNamespacePremise
from molt.compiler_analysis.python_source_keys import python_node_source_key
from molt.compiler_analysis.python_identity_catalog_generated import ALL_INVALID_MEMBERS

from molt.frontend._types import SimpleIROp
from molt.frontend import (
    BoundMethodHint,
    BuiltinClass,
    ClassId,
    DeclaredClass,
    MoltOp,
    ReceiverKind,
    SimpleTIRGenerator,
)
from molt.frontend.class_model import namespace_closed

pytestmark = pytest.mark.usefixtures("host_syntax_facts")

_REGISTERED_CLASSES = """\
REGISTRY = []
class A:
    class B:
        pass
    REGISTRY.append(B)
REGISTRY.append(A)
def outer():
    class Local:
        pass
    REGISTRY.append(Local)
    def inner():
        global Promoted
        class Promoted:
            pass
        REGISTRY.append(Promoted)
    inner()
outer()
class P:
    pass
REGISTRY.append(P)
class P:
    class Inner:
        pass
    REGISTRY.append(Inner)
REGISTRY.append(P)
"""


def _lower(source: str, module_name: str = "mod") -> SimpleTIRGenerator:
    generator = SimpleTIRGenerator(module_name=module_name)
    generator.visit(generator.prepare_source(source))
    return generator


def _ops(generator: SimpleTIRGenerator) -> list[MoltOp]:
    return [op for function in generator.funcs_map.values() for op in function["ops"]]


@pytest.mark.parametrize("base", ["ValueError", "list", "object"])
def test_builtin_base_identity_requires_the_binding_proof(base: str) -> None:
    source = (
        "import builtins\n"
        "class Replacement: pass\n"
        f"builtins.{base} = Replacement\n"
        f"class Child({base}): pass\n"
    )
    generator = _lower(source)
    info = generator.classes[ClassId("mod", "Child")]
    assert BuiltinClass(base) not in info.linearization
    assert not generator._class_is_exception_subclass(ClassId("mod", "Child"))


def test_implicit_object_base_is_not_a_source_builtin_read() -> None:
    generator = _lower("import builtins\nbuiltins.object = int\nclass Child: pass\n")
    assert generator.classes[ClassId("mod", "Child")].bases == (BuiltinClass("object"),)


@pytest.mark.parametrize("method", ["__init__", "value"])
def test_method_code_mutation_rejects_class_body_folding(method):
    source = (
        "class C:\n"
        "    def __init__(self): self.x = 1\n"
        "    def value(self): return self.x\n"
        "def replacement(self):\n"
        "    self.x = 2\n"
        f"    return {'None' if method == '__init__' else 'self.x'}\n"
        f"C.{method}.__code__ = replacement.__code__\n"
    )
    namespace = {}
    exec(compile(source, "<method-code-mutation>", "exec"), namespace)
    assert namespace["C"]().value() == 2
    tree = ast.parse(source)
    changed = next(item for item in tree.body[0].body if item.name == method)
    premise = PythonNamespacePremise((), 0, 0, (), (python_node_source_key(changed),))
    generator = SimpleTIRGenerator(
        module_name="mod",
        namespace_premise=premise,
    )
    generator.namespace_own_writes = rust_own_namespace_writes(source)
    generator.visit(generator.prepare_source(source))
    info = generator.classes[ClassId("mod", "C")]
    assert info.definition_exposed
    assert not namespace_closed(info)
    assert not info.binding_proven


_EXPOSED_LAYOUT = """\
class Point:
    def __init__(self, x):
        self.x = x
class Child(Point):
    pass
def use():
    p = Point(1)
    p.x = 2
    return p.x
print(use())
"""


def test_exposed_definition_keeps_its_layout_but_no_unguarded_fact() -> None:
    """Exposure is an identity fact, not a layout fact (HF-812).

    A mutation of a class or of its bases advances its layout version, so an
    exposed class keeps its field offsets behind its guard. Its allocation
    protocol is unproved, so a fresh instance takes the generic path, and a
    subclass inherits members that unseen code may rebind on the exposed base.
    """

    def lower(opaque: tuple[str, ...]) -> SimpleTIRGenerator:
        premise = PythonNamespacePremise((), 0, 0, (), opaque)
        generator = SimpleTIRGenerator(
            module_name="mod",
            namespace_premise=premise,
        )
        generator.namespace_own_writes = rust_own_namespace_writes(_EXPOSED_LAYOUT)
        generator.visit(generator.prepare_source(_EXPOSED_LAYOUT))
        return generator

    def use_kinds(generator: SimpleTIRGenerator) -> set[str]:
        return _function_kinds(generator, "py.mod.use")

    def offset_tables(generator: SimpleTIRGenerator) -> int:
        return sum(
            op.kind == "CONST_STR" and op.args == ["__molt_field_offsets__"]
            for op in _ops(generator)
        )

    tree = ast.parse(_EXPOSED_LAYOUT)
    closed = lower(())
    assert namespace_closed(closed.classes[ClassId("mod", "Point")])
    assert offset_tables(closed) == 2
    # No `__class__` writer: the constructor's result is exact for its life.
    assert {"store", "load"} <= use_kinds(closed)
    assert not use_kinds(closed) & {"guarded_field_set", "guarded_field_get"}

    exposed = lower((python_node_source_key(tree.body[0]),))
    point = exposed.classes[ClassId("mod", "Point")]
    child = exposed.classes[ClassId("mod", "Child")]
    assert point.definition_exposed and point.layout.static
    assert not namespace_closed(point)
    assert not child.layout.static and not child.definition_exposed
    assert offset_tables(exposed) == 1
    kinds = use_kinds(exposed)
    assert {"set_attr_generic_obj", "get_attr_generic_obj"} <= kinds
    assert not kinds & {"guarded_field_set", "guarded_field_get", "store", "load"}


_EXPOSURE_CONSUMERS = """\
class Point:
    def __init__(self, x):
        self.x = x
    def get(self):
        return self.x
def construct():
    return Point(1)
def read_exact():
    p = Point(3)
    p.x = 4
    return p.x
"""


def _lower_exposing_first_class(source: str, exposed: bool) -> SimpleTIRGenerator:
    tree = ast.parse(source)
    opaque = (python_node_source_key(tree.body[0]),) if exposed else ()
    premise = PythonNamespacePremise((), 0, 0, (), opaque)
    generator = SimpleTIRGenerator(
        module_name="mod",
        namespace_premise=premise,
    )
    generator.namespace_own_writes = rust_own_namespace_writes(source)
    generator.visit(generator.prepare_source(source))
    return generator


def _function_kinds(generator: SimpleTIRGenerator, symbol: str) -> set[str]:
    return {op["kind"] for op in _function_ops(generator, symbol)}


def _function_ops(generator: SimpleTIRGenerator, symbol: str) -> list[SimpleIROp]:
    return next(
        function["ops"]
        for function in generator.to_json()["functions"]
        if function["name"] == symbol
    )


@pytest.mark.parametrize("exposed", [False, True])
def test_exposure_keeps_guarded_layout_and_declines_each_unguarded_fact(
    exposed: bool,
) -> None:
    """One assertion per consumer of the class facts (HF-812).

    Layout consumers read ``dynamic`` and stay on for an exposed class:
    guarded field access in its methods and its statement stamp. Consumers of
    unguarded facts read ``namespace_closed`` and decline: constructor
    folding with inline ``__init__``, the unguarded store of a layout-stable
    exact instance, the default allocation protocol that types the result,
    """
    generator = _lower_exposing_first_class(_EXPOSURE_CONSUMERS, exposed)
    point = generator.classes[ClassId("mod", "Point")]
    assert point.layout.static
    assert point.definition_exposed is exposed
    assert "guarded_field_set" in _function_kinds(generator, "py.mod.Point___init__")
    assert "guarded_field_get" in _function_kinds(generator, "py.mod.Point_get")
    assert any(op.kind == "CLASS_SET_DEFINITION" for op in _ops(generator))
    construct = _function_kinds(generator, "py.mod.construct")
    assert ("object_new_bound" in construct) is not exposed
    assert ("store" in construct) is not exposed
    assert ("call_class_candidate" in construct) is exposed
    assert "call_bind" not in construct
    read = _function_kinds(generator, "py.mod.read_exact")
    assert ("load" in read) is not exposed
    assert ("get_attr_generic_obj" in read) is exposed
    # Exact instances come only from a folded constructor, which an exposed
    # class never gets, so these unguarded predicates are pinned directly.
    point_id = ClassId("mod", "Point")
    assert generator._class_layout_stable(point_id) is not exposed
    assert generator._class_new_policy(point_id, point) == (exposed, exposed)


@pytest.mark.parametrize("exposed", [False, True])
def test_exposure_withdraws_the_instance_data_descriptor_proof(exposed: bool) -> None:
    """Unseen code could give an exposed class ``__set__`` or ``__new__``."""
    source = (
        "class Point:\n"
        "    def __init__(self, x):\n"
        "        self.x = x\n"
        "class Holder:\n"
        "    point = Point(0)\n"
    )
    generator = _lower_exposing_first_class(source, exposed)
    holder = generator.classes[ClassId("mod", "Holder")]
    assert ("point" in holder.possible_data_descriptors) is exposed


@pytest.mark.parametrize("exposed", [False, True])
def test_exposure_leaves_decorator_descriptor_kinds_unproved(exposed: bool) -> None:
    source = (
        "class Point:\n"
        "    def __init__(self, x):\n"
        "        self.x = x\n"
        "    @staticmethod\n"
        "    def make():\n"
        "        return 1\n"
    )
    generator = _lower_exposing_first_class(source, exposed)
    point = generator.classes[ClassId("mod", "Point")]
    assert point.layout.static
    assert point.member("make").kind.value == (
        "decorated" if exposed else "staticmethod"
    )


def test_non_none_initializer_requires_runtime_constructor_validation():
    source = "class C:\n    def __init__(self): return 9\n"
    namespace = {}
    exec(compile(source, "<initializer-return>", "exec"), namespace)
    with pytest.raises(TypeError, match="__init__.*return None"):
        namespace["C"]()
    generator = SimpleTIRGenerator(
        module_name="mod",
        namespace_premise=PythonNamespacePremise((), 0, 0, (), ()),
    )
    generator.namespace_own_writes = rust_own_namespace_writes(source + "C()\n")
    generator.visit(generator.prepare_source(source + "C()\n"))
    assert not any(op.kind == "OBJECT_NEW_BOUND" for op in _ops(generator))
    assert generator.constructor_fallbacks["molt_main"] == [
        "mod:3 C(): runtime class call: __init__ may return a value other than None"
    ]


def test_unknown_foreign_namespace_cannot_certify_constructor_identity():
    source = "class C:\n    def __init__(self, value): self.value = value\nC(3)\n"
    generator = SimpleTIRGenerator(
        module_name="mod",
        namespace_premise=PythonNamespacePremise(
            None, ALL_INVALID_MEMBERS, ALL_INVALID_MEMBERS, (), ()
        ),
    )
    generator.namespace_own_writes = rust_own_namespace_writes(source)
    generator.visit(generator.prepare_source(source))
    assert not generator.classes[ClassId("mod", "C")].binding_proven
    assert not any(op.kind == "OBJECT_NEW_BOUND" for op in _ops(generator))


@pytest.mark.parametrize(
    "prefix,decorator",
    [
        ("def dataclass(cls): return cls\n", "dataclass"),
        (
            "from dataclasses import dataclass\ndef dataclass(cls): return cls\n",
            "dataclass",
        ),
        (
            "class dataclasses:\n    @staticmethod\n    def dataclass(cls): return cls\n",
            "dataclasses.dataclass",
        ),
        (
            "def dataclass(**options):\n    return lambda cls: cls\n",
            "dataclass(custom='value')",
        ),
    ],
)
def test_user_decorator_spelling_never_supplies_dataclass_identity(prefix, decorator):
    source = prefix + f"@{decorator}\nclass C:\n    x: int\n"
    namespace = {}
    exec(compile(source, "<decorator-binding>", "exec"), namespace)
    assert not hasattr(namespace["C"], "__dataclass_fields__")
    generator = _lower(source)
    assert generator.classes[ClassId("mod", "C")].dataclass is None


@pytest.mark.parametrize(
    "prefix,decorator",
    [
        ("from dataclasses import dataclass as record\n", "record"),
        ("import dataclasses as records\n", "records.dataclass"),
        ("from dataclasses import dataclass\nrecord = dataclass\n", "record"),
    ],
)
def test_dataclass_identity_survives_import_and_value_aliases(prefix, decorator):
    source = prefix + f"@{decorator}\nclass C:\n    x: int\n"
    namespace = {}
    exec(compile(source, "<decorator-binding>", "exec"), namespace)
    assert namespace["C"](7).x == 7
    generator = _lower(source)
    assert generator.classes[ClassId("mod", "C")].dataclass is not None


@pytest.mark.parametrize("name", ["overload", "kernel"])
def test_user_function_decorator_keeps_its_runtime_function(name):
    source = f"def {name}(fn): return fn\n@{name}\ndef f(): return 7\n"
    namespace = {}
    exec(compile(source, "<decorator-binding>", "exec"), namespace)
    assert namespace["f"]() == 7
    generator = _lower(source)
    assert "py.mod.f" in generator.funcs_map
    assert all(
        op.kind != "CALL" or op.args[0] != "molt_gpu_kernel_descriptor_set"
        for op in _ops(generator)
    )


def test_source_callable_guard_is_reserved_before_its_definition_body():
    generator = _lower(
        "def caller():\n    return target(3)\n"
        "def target(value):\n    return value + 1\n"
        "print(caller())\n"
    )
    assert any(
        op["kind"] == "call_guarded" and op["s_value"] == "py.mod.target"
        for op in _function_ops(generator, "py.mod.caller")
    )


def test_static_attributes_follow_cpython_syntax_not_descriptor_identity():
    # CPython 3.13.17's class metadata is syntactic: decorated/nested bodies
    # count literal self stores; a differently named receiver and annotations
    # do not. This differs from the physical instance-layout proof.
    source = """\
def passthrough(fn): return fn
class C:
    annotation: int
    @classmethod
    def class_method(self): self.class_field = 1
    @staticmethod
    def static_method(self): self.static_field = 1
    @passthrough
    def decorated(self): self.decorated_field = 1
    def other(first): first.not_literal_self = 1
    def nested(self):
        def inner(): self.inner_field = 1
    def unpack(self): self.z, self.a = 1, 2
    class Inner:
        def inner(self): self.belongs_to_inner = 1
"""
    generator = SimpleTIRGenerator(target_python=(3, 13))
    assert generator._collect_static_attributes(ast.parse(source).body[1]) == (
        "a",
        "class_field",
        "decorated_field",
        "inner_field",
        "static_field",
        "z",
    )


@pytest.mark.parametrize("minor", [13, 14])
@pytest.mark.parametrize(
    "source,expected13,expected14",
    [
        (
            "class C:\n def f(self):\n  self.only: int\n  self.valued: int = 2\n",
            ("valued",),
            ("valued",),
        ),
        (
            "class C:\n f = lambda: [0 for self.lambda_field in []]\n",
            ("lambda_field",),
            ("lambda_field",),
        ),
        (
            "class C:\n def f(x=lambda: [0 for self.default_field in []]): pass\n",
            ("default_field",),
            ("default_field",),
        ),
        (
            "class C:\n xs = [0 for self.class_comp in []]\n",
            (),
            (),
        ),
        (
            "class C:\n xs = (0 for self.generator_field in [])\n",
            ("generator_field",),
            ("generator_field",),
        ),
        (
            "class C:\n x: [0 for self.class_ann in []]\n def f(x: [0 for self.method_ann in []]): pass\n",
            (),
            ("class_ann", "method_ann"),
        ),
        (
            "class C:\n x: (lambda: [0 for self.ann_lambda in []])\n",
            ("ann_lambda",),
            ("ann_lambda",),
        ),
        (
            "from __future__ import annotations\nclass C:\n x: (lambda: [0 for self.ann_lambda in []])\n",
            (),
            (),
        ),
        (
            "class C:\n type Alias = [0 for self.alias_field in []]\n",
            ("alias_field",),
            ("alias_field",),
        ),
    ],
)
def test_static_attributes_match_pinned_cpython_code_scopes(
    minor, source, expected13, expected14
):
    # Independent CPython 3.13.17/3.14.9 compiler oracles, including PEP 649's
    # annotation code units. Physical instance layout is a separate contract.
    tree = ast.parse(source)
    generator = SimpleTIRGenerator(target_python=(3, minor))
    generator.future_annotations = generator._module_has_future_annotations(tree)
    node = next(item for item in tree.body if isinstance(item, ast.ClassDef))
    assert generator._collect_static_attributes(node) == (
        expected13 if minor == 13 else expected14
    )


def test_class_ids_carry_cpython_qualnames_and_separate_repeats() -> None:
    namespace: dict[str, object] = {}
    exec(compile(_REGISTERED_CLASSES, "<hf203>", "exec"), namespace)
    registry = namespace["REGISTRY"]
    assert isinstance(registry, list)
    expected = sorted(cls.__qualname__ for cls in registry)

    generator = _lower(_REGISTERED_CLASSES)
    class_ids = generator.local_class_ids
    # Function-local classes publish their namespace in the Rust body.
    # Follow its __qualname__ store, including a promoted global binding.
    qualified = [class_id.qualname for class_id in class_ids]
    for function in generator.to_json()["functions"]:
        if function["name"] == "molt_main":
            continue
        strings = {
            op["out"]: op["s_value"]
            for op in function["ops"]
            if op["kind"] == "const_str"
        }
        for op in function["ops"]:
            if (
                op["kind"] == "store_index"
                and strings.get(op["args"][1]) == "__qualname__"
            ):
                qualified.append(strings[op["args"][2]])
    assert sorted(qualified) == expected
    assert all(class_id.module == "mod" for class_id in class_ids)
    repeated = [class_id for class_id in class_ids if class_id.qualname == "P"]
    assert len(repeated) == 2 and repeated[0] != repeated[1]
    assert all(class_id.occurrence is not None for class_id in repeated)
    unique = [class_id for class_id in class_ids if class_id.qualname != "P"]
    assert all(class_id.occurrence is None for class_id in unique)
    assert len(generator.classes) == len(class_ids)


def test_builtin_classes_never_equal_same_named_user_classes() -> None:
    assert BuiltinClass("Exception") != ClassId("mod", "Exception")
    assert BuiltinClass("list") != ClassId("mod", "list")
    with pytest.raises(ValueError):
        BuiltinClass("Point")


def test_each_field_op_carries_the_class_statement_that_emitted_it() -> None:
    generator = _lower(
        "class P:\n"
        "    def __init__(self):\n"
        "        self.a = 1\n"
        "        self.b = 2\n"
        "class P:\n"
        "    def __init__(self):\n"
        "        self.z = 0\n"
        "        self.a = 2\n"
    )
    first, second = generator.local_class_ids
    assert (
        generator.classes[first].layout.fields
        != generator.classes[second].layout.fields
    )
    for class_id, symbol_suffix in ((first, 0), (second, 1)):
        init_symbols = sorted(
            name for name in generator.funcs_map if name.startswith("py.mod.P___init__")
        )
        ops = _function_ops(generator, init_symbols[symbol_suffix])
        stores = [op for op in ops if op["kind"] == "guarded_field_set"]
        assert [
            (op["s_value"], op["value"], op["class_definition"]) for op in stores
        ] == [
            (field.name, field.offset, class_id.definition_symbol)
            for field in generator.classes[class_id].layout.fields
        ]


def test_layout_guards_name_their_own_class_statement() -> None:
    # HF-220: a layout guard trusts the class statement whose layout facts it
    # carries, never a namespace binding. Two statements that bind ``P`` stamp
    # distinct identities, each method's guards name its own statement, and no
    # guard reads the class through the module namespace.
    redefined = _lower(
        "class P:\n"
        "    def get(self):\n"
        "        return self.a\n"
        "    def __init__(self):\n"
        "        self.a = 1\n"
        "class P:\n"
        "    def get(self):\n"
        "        return self.a\n"
        "    def __init__(self):\n"
        "        self.a = 2\n"
    )
    unique = _lower(
        "class P:\n"
        "    def get(self):\n"
        "        return self.a\n"
        "    def __init__(self):\n"
        "        self.a = 1\n"
    )

    def stamps(generator: SimpleTIRGenerator) -> list[str]:
        return sorted(
            (op.metadata or {})["class_definition"]
            for op in _ops(generator)
            if op.kind == "CLASS_SET_DEFINITION"
        )

    def guards(generator: SimpleTIRGenerator) -> dict[str, set[str]]:
        named: dict[str, set[str]] = {}
        for function in generator.to_json()["functions"]:
            for op in function["ops"]:
                if op["kind"] in {
                    "guarded_field_get",
                    "guarded_field_set",
                    "guard_layout",
                }:
                    named.setdefault(function["name"], set()).add(
                        op["class_definition"]
                    )
        return named

    first, second = redefined.local_class_ids
    assert first.definition_symbol != second.definition_symbol
    assert stamps(redefined) == sorted(
        [first.definition_symbol, second.definition_symbol]
    )
    for class_id, suffix in ((first, 0), (second, 1)):
        for method in ("get", "__init__"):
            symbol = sorted(
                name
                for name in redefined.funcs_map
                if name.startswith(f"py.mod.P_{method}")
            )[suffix]
            assert guards(redefined)[symbol] == {class_id.definition_symbol}

    (only,) = unique.local_class_ids
    assert only.definition_symbol == "class:mod:P"
    assert stamps(unique) == ["class:mod:P"]
    assert set().union(*guards(unique).values()) == {"class:mod:P"}
    for generator in (redefined, unique):
        assert not any(
            op["kind"] == "dict_get"
            for function in generator.to_json()["functions"]
            for op in function["ops"]
        )


def test_dynamic_classes_stamp_no_identity_and_take_the_generic_path() -> None:
    # A class with several bases builds without published offsets: its
    # statement stamps nothing, so no guard can trust it.
    generator = _lower(
        "class A:\n"
        "    pass\n"
        "class B:\n"
        "    pass\n"
        "class C(A, B):\n"
        "    def __init__(self):\n"
        "        self.x = 1\n"
        "    def get(self):\n"
        "        return self.x\n"
    )
    class_c = next(cid for cid in generator.local_class_ids if cid.name == "C")
    assert not generator.classes[class_c].layout.static
    stamped = {
        (op.metadata or {})["class_definition"]
        for op in _ops(generator)
        if op.kind == "CLASS_SET_DEFINITION"
    }
    assert class_c.definition_symbol not in stamped
    assert not any(
        op["kind"] in {"guarded_field_get", "guarded_field_set", "guard_layout"}
        for function in generator.to_json()["functions"]
        for op in function["ops"]
    )


def test_instance_attribute_store_does_not_mutate_its_class() -> None:
    instance_store = _lower(
        "class C:\n    def __init__(self):\n        self.x = 1\nc = C()\nc.y = 7\n"
    )
    class_store = _lower(
        "class C:\n    def __init__(self):\n        self.x = 1\nC.y = 7\n"
    )
    # A mutated class object builds dynamically; an instance store leaves the
    # class's static layout intact.
    class_id = ClassId("mod", "C")
    assert instance_store.classes[class_id].layout.static
    assert not class_store.classes[class_id].layout.static


@pytest.mark.parametrize(
    "rebuilt_base",
    [
        "def deco(cls):\n    return cls\n@deco\nclass Base:\n    x: int\n",
        "from dataclasses import dataclass\n"
        "@dataclass(slots=True)\nclass Base:\n    x: int\n",
    ],
    ids=["decorated", "slots-dataclass"],
)
def test_rebound_class_statement_is_not_a_static_base(rebuilt_base: str) -> None:
    # The binding holds the decorator's result or the rebuilt class, so the
    # subclass cannot inherit the statement's static layout.
    generator = _lower(rebuilt_base + "class Child(Base):\n    y: int\n")
    child = ClassId("mod", "Child")
    assert not generator.classes[child].layout.static


def test_alias_reads_do_not_inherit_class_binding_custody() -> None:
    generator = _lower(
        "class Point:\n"
        "    def __init__(self):\n"
        "        self.x = 1\n"
        "Alias = Point\n"
        "class Child(Alias):\n"
        "    pass\n"
    )
    assert not generator.classes[ClassId("mod", "Child")].layout.static


def test_method_receivers_are_declared_by_kind() -> None:
    generator = _lower(
        "class Point:\n"
        "    def method(self):\n"
        "        return self\n"
        "    @classmethod\n"
        "    def build(cls):\n"
        "        return cls\n"
    )
    point = ClassId("mod", "Point")
    assert generator._class_method_receiver_hint(point, "function", 0) == DeclaredClass(
        point, ReceiverKind.INSTANCE
    )
    assert generator._class_method_receiver_hint(
        point, "classmethod", 0
    ) == DeclaredClass(point, ReceiverKind.CLASS_OBJECT)


def test_wire_hints_never_spell_a_user_class() -> None:
    project = SimpleTIRGenerator._wire_type_hint
    bound = SimpleTIRGenerator._bound_method_wire
    # A name is not class identity (HF-847 slice 1, D6): a user class travels
    # as no hint, whatever it is called; an allocation names its statement.
    assert project(DeclaredClass(ClassId("mod", "Point"))) is None
    assert project(DeclaredClass(ClassId("mod", "int"))) is None
    assert project(DeclaredClass(ClassId("mod", "Any"))) is None
    assert bound(BoundMethodHint(BuiltinClass("list"), "append")) == (
        "BoundMethod:list:append"
    )
    assert bound(BoundMethodHint(ClassId("mod", "list"), "append")) is None
    assert bound(BoundMethodHint(ClassId("mod", "Point"), "move")) == (
        "BoundMethod:Point:move"
    )


def test_user_class_named_like_a_hint_spelling_is_not_matched_by_spelling() -> None:
    # ``typing`` defines ``class Any``; an untyped value's "Any" hint must not
    # look up that class's layout.
    generator = _lower(
        "class Any:\n"
        "    def __init__(self):\n"
        "        self.keys = 1\n"
        "def read(value):\n"
        "    return value.keys\n"
    )
    read_ops = _function_ops(generator, "py.mod.read")
    assert [op["kind"] for op in read_ops if op.get("s_value") == "keys"] == [
        "get_attr_generic_obj"
    ]
    assert not any(op["kind"] in {"guarded_field_get", "load"} for op in read_ops)


def test_allocation_names_its_class_statement_not_its_name() -> None:
    # The backend's exact class type comes from the statement an allocation
    # names (HF-847 slice 1, D6, C1), so same-named classes stay distinct.
    generator = _lower_exposing_first_class(_EXPOSURE_CONSUMERS, exposed=False)
    ops = [
        op for function in generator.to_json()["functions"] for op in function["ops"]
    ]
    stamped = {
        op["class_definition"] for op in ops if op["kind"] == "class_set_definition"
    }
    allocations = [op for op in ops if op["kind"] == "object_new_bound"]
    assert allocations, "the vanilla constructor folds to an allocation"
    for allocation in allocations:
        assert allocation["class_definition"] in stamped
        assert "type_hint" not in allocation


@pytest.mark.parametrize("writer", [None, "other:7"])
def test_proven_class_call_enters_init_directly_and_guards_later_stores(
    writer: str | None,
) -> None:
    """``C(args)`` with a non-field-assignment ``__init__`` allocates inline
    and calls the compiled ``__init__`` (HF-847, CALL_ALLOC_AND_ENTER_INIT).
    The result stays exact through ``__init__`` and later callbacks only when
    no code in the graph can assign ``__class__`` (``instance_class_writer``);
    otherwise a later store keeps its layout guard and the site names the
    writer. Each refused site names its fact."""
    source = (
        "class Node:\n"
        "    def __init__(self, value):\n"
        "        self.value = value\n"
        "        if value < 0:\n"
        "            return\n"
        "        self.items = [value]\n"
        "class Stated:\n"
        "    def __init__(self):\n"
        "        return 1\n"
        "def build():\n"
        "    n = Node(3)\n"
        "    n.value = 4\n"
        "    Node()\n"
        "    Node(value=1)\n"
        "    Stated()\n"
        "    return n\n"
    )
    generator = SimpleTIRGenerator(
        module_name="mod",
        namespace_premise=PythonNamespacePremise(
            (), 0, 0, (), (), instance_class_writer=writer
        ),
    )
    generator.namespace_own_writes = rust_own_namespace_writes(source)
    generator.visit(generator.prepare_source(source))
    ops = _function_ops(generator, "py.mod.build")
    kinds = [op["kind"] for op in ops]
    [allocated] = [op for op in ops if op["kind"] == "object_new_bound"]
    [call] = [
        op
        for op in ops
        if op["kind"] == "call_internal" and op["s_value"] == "py.mod.Node___init__"
    ]
    assert call["args"][0] == allocated["out"]
    assert call["argument_custody"] == ["transferred", "transferred"]
    assert allocated["class_definition"] == "class:mod:Node"
    assert allocated.get("stable_instance_class", False) is (writer is None)
    if writer is None:
        assert "store" in kinds and "guarded_field_set" not in kinds
    else:
        assert "guarded_field_set" in kinds and "store" not in kinds
    assert kinds.count("call_keywords") == 1
    assert [op["s_value"] for op in ops if op["kind"] == "call_class_candidate"] == [
        "py.mod.Node___init__",
        "py.mod.Stated___init__",
    ]
    declared = (
        []
        if writer is None
        else [
            "mod:11 Node(): result declared, not exact: __class__ may be "
            "assigned at other:7"
        ]
    )
    assert generator.constructor_fallbacks["py.mod.build"] == declared + [
        "mod:13 Node(): runtime class call: the call passes 0 positional "
        "arguments and __init__ takes 1 (defaults are not bound inline)",
        "mod:14 Node(): runtime class call: the call passes keywords or "
        "unpacked arguments",
        "mod:15 Stated(): runtime class call: __init__ may return a value "
        "other than None",
    ]


_EXACT_SELF = """\
class Counter:
    def __init__(self):
        self.count = 0
    def bump(self, k):
        self.count += k
        return self.count
    def rebind(self, other):
        self = other
        return self.count
"""


@pytest.mark.parametrize("proven", [False, True])
def test_exact_receiver_premise_drops_the_field_guard(proven: bool) -> None:
    """A method the closed graph proves always receives an instance of its
    own class reads and stores fields with no layout guard (design 78, 5.6);
    without the proof, or when the body rebinds `self`, the guard stays."""
    tree = ast.parse(_EXACT_SELF)
    counter = tree.body[0]
    assert isinstance(counter, ast.ClassDef)
    rows = (
        tuple(
            sorted(
                (python_node_source_key(method), python_node_source_key(counter))
                for method in counter.body[1:]
            )
        )
        if proven
        else ()
    )
    premise = PythonNamespacePremise((), 0, 0, (), (), exact_receivers=rows)
    generator = SimpleTIRGenerator(
        module_name="mod",
        namespace_premise=premise,
    )
    generator.namespace_own_writes = rust_own_namespace_writes(_EXACT_SELF)
    generator.visit(generator.prepare_source(_EXACT_SELF))
    bump = _function_kinds(generator, "py.mod.Counter_bump")
    assert ("guarded_field_get" in bump) is not proven
    assert ("guarded_field_set" in bump) is not proven
    assert ("load" in bump) is proven
    rebind = _function_kinds(generator, "py.mod.Counter_rebind")
    assert "load" not in rebind


_STATIC_SUPER = """\
class Base:
    def compute(self, x):
        return x + 1
class Leaf(Base):
    def compute(self, x):
        return super().compute(x) * 2
"""


@pytest.mark.parametrize(
    "case", ["proven", "no_exact_receiver", "cell_writer", "rebound_cell"]
)
def test_static_super_needs_its_cell_and_an_exact_receiver(case: str) -> None:
    """Zero-argument `super()` on an exact receiver selects its member at
    compile time only while the `__class__` cell provably holds its class:
    no reflective cell writer in the graph and no `nonlocal __class__` in the
    class body (design 78, 5.10 step 4). Every other case keeps the runtime
    `load_super_method` and its loaded call."""
    source = _STATIC_SUPER
    if case == "rebound_cell":
        source += "    def rebind(self):\n        nonlocal __class__\n"
        source += "        __class__ = Base\n"
    tree = ast.parse(source)
    leaf = tree.body[1]
    assert isinstance(leaf, ast.ClassDef)
    rows = (
        ()
        if case == "no_exact_receiver"
        else ((python_node_source_key(leaf.body[0]), python_node_source_key(leaf)),)
    )
    premise = PythonNamespacePremise(
        (),
        0,
        0,
        (),
        (),
        exact_receivers=rows,
        cell_writer="other:3" if case == "cell_writer" else None,
    )
    generator = SimpleTIRGenerator(
        module_name="mod",
        namespace_premise=premise,
    )
    generator.namespace_own_writes = rust_own_namespace_writes(source)
    generator.visit(generator.prepare_source(source))
    ops = generator.funcs_map["py.mod.Leaf_compute"]["ops"]
    (load,) = [op for op in ops if op.kind == "LOAD_SUPER_METHOD"]
    proven = (load.metadata or {}).get("proven_target") is True
    assert proven is (case == "proven")
    calls = [op for op in ops if op.kind == "CALL_GUARDED"]
    if proven:
        (call,) = calls
        assert call.metadata["target"] == "py.mod.Base_compute"
        assert call.args[0] is load.result
    else:
        assert not calls
        assert "CALL_LOADED_METHOD" in {op.kind for op in ops}


def test_exact_method_publication_uses_the_final_binding_and_graph_premise() -> None:
    source = """class Plain:
    def read(self, index): return index
    def default(self, value=0): return value
    @property
    def property(self): return 1
class Rebound:
    def rebound(self): return 1
    rebound = 1
    def repeated(self): return 1
    def repeated(self): return 2
class Shadow:
    def __init__(self): self.shadow = 2
    def shadow(self): return 1
class Hook:
    def read(self): return 1
    def __getattribute__(self, key): return 2
"""
    for code_writer, class_writer, exposed, expected in (
        (False, None, False, {"read"}),
        (True, None, False, set()),
        (False, "callback:1", False, set()),
        (False, None, True, set()),
    ):
        tree = ast.parse(source)
        premise = PythonNamespacePremise(
            (),
            0,
            0,
            (),
            (python_node_source_key(tree.body[0]),) if exposed else (),
            code_rebinding=code_writer,
            instance_class_writer=class_writer,
        )
        generator = SimpleTIRGenerator(
            module_name="mod",
            namespace_premise=premise,
        )
        generator.namespace_own_writes = rust_own_namespace_writes(source)
        generator.visit(generator.prepare_source(source))
        publications = {
            (tuple(op["exact_method"]), op["s_value"], op["value"])
            for function in generator.to_json()["functions"]
            for op in function["ops"]
            if "exact_method" in op and op["exact_method"][1] != "__init__"
        }
        assert publications == {
            (("class:mod:Plain", name), f"py.mod.Plain_{name}", 2) for name in expected
        }


_LATER_SUPER = """\
class Base:
    def compute(self, x):
        return x
class Mid(Base):
    def compute(self, x):
        return super().compute(x) + 1
class Leaf(Mid):
    def compute(self, x):
        return super().compute(x) * 2
class Shadow(Mid):
    compute = 3
"""


@pytest.mark.parametrize("case", ["resolved", "cell_writer", "code_rebinding"])
def test_super_load_publishes_owners_for_later_subclasses(case: str) -> None:
    """A `super()` load in `Mid.compute` may run on an exact `Leaf`, which the
    frontend has not modeled when it lowers `Mid`. Serialization resolves the
    selection for every class of the module under the final model and
    publishes `[receiver, owner]` pairs for the type flow (design 78, S4 step
    3). The receiver-independent premises gate the whole table; a receiver
    whose own namespace shadows the name with data (`Shadow`) still resolves
    past `Mid`, since `super()` starts after the defining class."""
    premise = PythonNamespacePremise(
        (),
        0,
        0,
        (),
        (),
        cell_writer="other:3" if case == "cell_writer" else None,
        code_rebinding=case == "code_rebinding",
    )
    generator = SimpleTIRGenerator(module_name="mod", namespace_premise=premise)
    generator.namespace_own_writes = rust_own_namespace_writes(_LATER_SUPER)
    generator.visit(generator.prepare_source(_LATER_SUPER))
    owners = {
        function["name"]: op.get("super_owners")
        for function in generator.to_json()["functions"]
        for op in function["ops"]
        if op["kind"] == "load_super_method"
    }
    if case != "resolved":
        assert owners == {"py.mod.Mid_compute": None, "py.mod.Leaf_compute": None}
        return
    assert owners == {
        "py.mod.Mid_compute": {
            "defining": "class:mod:Mid",
            "owners": [
                ["class:mod:Leaf", "class:mod:Base"],
                ["class:mod:Mid", "class:mod:Base"],
                ["class:mod:Shadow", "class:mod:Base"],
            ],
        },
        "py.mod.Leaf_compute": {
            "defining": "class:mod:Leaf",
            "owners": [["class:mod:Leaf", "class:mod:Mid"]],
        },
    }
