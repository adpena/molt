"""Stable identity bits and one acquisition/mutation authority."""

from __future__ import annotations

import ast
import hashlib
import json
from pathlib import Path

import pytest

from molt.compiler_analysis import python_identity_catalog_generated as catalog
from molt.compiler_analysis.python_binding_flow import (
    PythonBindingPolicy,
    python_canonical_member_writes,
)
from molt.compiler_analysis.python_string_facts import (
    PythonStringBound,
    python_string_spelling,
)
from molt.compiler_analysis.python_value_identity import (
    canonical_import_binding_write_mask,
    possible_runtime_import_call_identities,
)
from tests.namespace_summary_test_support import analyze_source_bindings
from tools import gen_python_identity_catalog as gen

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


@pytest.mark.parametrize(
    ("name", "invalidates_imports"),
    [(None, True), ("typing", True), ("sys", True), ("os.path", False), ("", False)],
)
def test_import_cache_entry_mutation_preserves_the_cache_object(
    name: str | None, invalidates_imports: bool
) -> None:
    mask = canonical_import_binding_write_mask(name)
    assert bool(mask & int(catalog.PythonMember.IMPORT_HOOKS)) is invalidates_imports
    assert not mask & int(catalog.PythonMember.SYS_MODULES)


@pytest.mark.parametrize(
    ("expression", "expected"),
    [
        ('"typing"', "typing"),
        ('"os.path"', "os.path"),
        ('f"os.path"', "os.path"),
        ('f""', ""),
        ('f"{name}.path"', PythonStringBound("", ".path", 5)),
        ('f"typ{name}ing"', PythonStringBound("typ", "ing", 6)),
        ('"encodings." + name', None),
        ('name + ".io"', None),
        ('"encodings." + "ascii"', "encodings.ascii"),
        ("left + right", None),
        ("format_key()", None),
        ("1", None),
    ],
)
def test_import_key_bounds_keep_unknown_expressions_conservative(
    expression: str, expected: str | PythonStringBound | None
) -> None:
    node = ast.parse(expression, mode="eval").body
    assert python_string_spelling(node) == expected


def test_long_literal_addition_keeps_a_single_spelling_proof() -> None:
    parts = 1_500
    node = ast.parse("+".join(['"x"'] * parts), mode="eval").body
    assert python_string_spelling(node) == "x" * parts


@pytest.mark.parametrize(
    ("bound", "invalidates_imports"),
    [
        (PythonStringBound("", ".path", 5), False),
        (PythonStringBound("typ", "ing", 6), True),
        (PythonStringBound("sys", "sys", 6), False),
    ],
)
def test_bounded_cache_key_invalidates_only_admitted_providers(
    bound: PythonStringBound, invalidates_imports: bool
) -> None:
    mask = canonical_import_binding_write_mask(bound)
    assert bool(mask & int(catalog.PythonMember.IMPORT_HOOKS)) is invalidates_imports


def test_formatted_key_bound_admits_every_value_it_can_format() -> None:
    effects: list[str] = []

    class Key:
        def __format__(self, spec: str) -> str:
            effects.append(spec)
            return "typing"

    expression = 'f"{key:provider}.path"'
    assert eval(expression, {"key": Key()}) == "typing.path"
    assert effects == ["provider"]
    bound = python_string_spelling(ast.parse(expression, mode="eval").body)
    assert isinstance(bound, PythonStringBound)
    assert bound.admits("typing.path")
    assert not bound.admits("typing")


def test_generated_catalog_is_current() -> None:
    for path, text in gen.render_all(gen.load_schema()).items():
        assert path.read_bytes() == text.encode()


def test_target_property_callable_catalog_has_exact_manifest_producers() -> None:
    schema = gen.load_schema()
    assert schema.target_properties == (
        ("SYS_PLATFORM", "sys_platform"),
        ("OS_NAME", "os_name"),
        ("SYS_VERSION_INFO", "sys_version_info"),
    )
    assert tuple(row for row in schema.intrinsic_callables if row.target_property) == (
        gen.IntrinsicCallable(
            "molt_sys_platform",
            "INTRINSIC_SYS_PLATFORM",
            0,
            (),
            target_property="SYS_PLATFORM",
        ),
        gen.IntrinsicCallable(
            "molt_os_name", "INTRINSIC_OS_NAME", 0, (), target_property="OS_NAME"
        ),
        gen.IntrinsicCallable(
            "molt_sys_version_info",
            "INTRINSIC_SYS_VERSION_INFO",
            0,
            (),
            target_property="SYS_VERSION_INFO",
        ),
    )
    assert catalog.INTRINSIC_CALLABLE_IDENTITIES["molt_sys_platform"] is (
        catalog.PythonIdentity.INTRINSIC_SYS_PLATFORM
    )
    assert (
        catalog.INTRINSIC_TARGET_PROPERTIES[
            int(catalog.PythonIdentity.INTRINSIC_OS_NAME)
        ]
        is catalog.PythonTargetProperty.OS_NAME
    )


@pytest.mark.parametrize(
    "identity,minimum",
    [
        (catalog.PythonIdentity.INTRINSIC_MODULE_IMPORT, 1),
        (catalog.PythonIdentity.INTRINSIC_IMPORTLIB_IMPORT_OR_FALLBACK, 2),
        (catalog.PythonIdentity.INTRINSIC_IMPORTLIB_IMPORT_TRANSACTION, 5),
    ],
)
def test_intrinsic_binding_rejects_too_few_arguments_before_import(
    identity: catalog.PythonIdentity, minimum: int
) -> None:
    assert not possible_runtime_import_call_identities(int(identity), minimum - 1)
    assert possible_runtime_import_call_identities(int(identity), minimum) == int(
        identity
    )
    assert possible_runtime_import_call_identities(int(identity), None) == int(identity)


def test_runtime_import_arity_projection_tracks_manifest_defaults(
    tmp_path: Path,
) -> None:
    source = gen.INTRINSIC_MANIFEST.read_text(encoding="utf-8")
    declaration = "def molt_module_import(name: str) -> Any: ..."
    assert source.count(declaration) == 1
    manifest = tmp_path / "manifest.pyi"
    manifest.write_text(
        source.replace(
            declaration, "def molt_module_import(name: str = None) -> Any: ..."
        ),
        encoding="utf-8",
    )
    projected: dict[str, object] = {}
    exec(gen.render_python(gen.load_schema(intrinsic_manifest=manifest)), projected)
    masks = projected["INTRINSIC_RUNTIME_IMPORT_MIN_ARGUMENT_MASKS"]
    assert isinstance(masks, tuple)
    assert masks[0] == int(catalog.PythonIdentity.INTRINSIC_MODULE_IMPORT)
    assert catalog.INTRINSIC_RUNTIME_IMPORT_MIN_ARGUMENT_MASKS[0] == 0


@pytest.mark.parametrize(
    "before,after,expected",
    [
        (
            'target_property = "SYS_PLATFORM"',
            'target_property = "SYS_PLATFROM"',
            "unknown target property",
        ),
        (
            'name = "molt_sys_platform"',
            'name = "molt_missing_target_property"',
            "no manifest producer",
        ),
        (
            'name = "molt_sys_platform"',
            'name = "molt_locale_setlocale"',
            "must take no arguments",
        ),
        (
            'identity = "INTRINSIC_OS_NAME"',
            'identity = "INTRINSIC_SYS_PLATFORM"',
            "ambiguous intrinsic identity",
        ),
        (
            'identity = "INTRINSIC_OS_NAME"',
            'identity = "BUILTIN_INT"',
            "ambiguous intrinsic identity",
        ),
        (
            'OS_NAME = "os_name"',
            'OS_NAME = "sys_platform"',
            "duplicate target property value",
        ),
        (
            'OS_NAME = "os_name"',
            'OS_NAME = "os_name"\nUNUSED = "unused"',
            "orphan target properties",
        ),
    ],
)
def test_target_property_catalog_rejects_unproven_declarations(
    tmp_path: Path, before: str, after: str, expected: str
) -> None:
    source = gen.SOURCE.read_text(encoding="utf-8")
    assert before in source
    path = tmp_path / "invalid.toml"
    path.write_text(source.replace(before, after, 1), encoding="utf-8")
    with pytest.raises(gen.SchemaError, match=expected):
        gen.load_schema(path)


def test_target_property_catalog_rejects_duplicate_intrinsic_row(
    tmp_path: Path,
) -> None:
    path = tmp_path / "duplicate.toml"
    path.write_text(
        gen.SOURCE.read_text(encoding="utf-8")
        + '\n[[intrinsic_callable]]\nname = "molt_sys_platform"\n'
        'identity = "INTRINSIC_SYS_PLATFORM"\ntarget_property = "SYS_PLATFORM"\n',
        encoding="utf-8",
    )
    with pytest.raises(gen.SchemaError, match="duplicate intrinsic callable"):
        gen.load_schema(path)


@pytest.mark.parametrize(
    "before,after,expected",
    [
        (
            'import_behavior = "LEAF"',
            'import_behavior = "MISSING"',
            "unknown import behavior",
        ),
        (
            'import_behavior = "LEAF"',
            'import_behavior = "LEAF"\ntarget_property = "SYS_PLATFORM"',
            "one explicit semantic facet",
        ),
        (
            'name = "molt_module_import"',
            'name = "molt_missing_import_entry"',
            "no manifest producer",
        ),
        (
            'acquisition = "required"',
            'acquisition = ["required"]',
            "required or optional",
        ),
    ],
)
def test_intrinsic_protocol_catalog_rejects_unproven_declarations(
    tmp_path, before, after, expected
):
    source = gen.SOURCE.read_text(encoding="utf-8")
    path = tmp_path / "invalid.toml"
    assert before in source
    path.write_text(source.replace(before, after, 1), encoding="utf-8")
    with pytest.raises(gen.SchemaError, match=expected):
        gen.load_schema(path)


def test_target_property_catalog_detects_removed_manifest_producer(
    tmp_path: Path,
) -> None:
    source = gen.INTRINSIC_MANIFEST.read_text(encoding="utf-8")
    declaration = "def molt_sys_platform() -> str: ..."
    assert declaration in source
    manifest = tmp_path / "manifest.pyi"
    manifest.write_text(source.replace(declaration, "", 1), encoding="utf-8")
    with pytest.raises(gen.SchemaError, match="no manifest producer"):
        gen.load_schema(intrinsic_manifest=manifest)


def test_existing_identity_and_member_bits_remain_stable() -> None:
    # Pin the complete pre-migration prefixes, including both identity
    # sentinels. Higher-bit additions do not change these independent hashes.
    for enum, width, expected in (
        (
            catalog.PythonIdentity,
            49,
            "2166f7ce86a539acfceb2cd5cad65ad892285a4441ad9762973e30d29524e255",
        ),
        (
            catalog.PythonMember,
            34,
            "77af2bf22160345d0b83d53c3cd74cabde62877d47a95aa0990c0d7b7017b9be",
        ),
    ):
        actual = {item.name: int(item) for item in enum}
        # Exercise append tolerance as data, without registering an unused
        # identity in the production catalog.
        for assignments in (actual, actual | {"future_append": 1 << width}):
            prefix = {
                name: mask for name, mask in assignments.items() if mask < 1 << width
            }
            assert (
                hashlib.sha256(json.dumps(prefix, sort_keys=True).encode()).hexdigest()
                == expected
            )


@pytest.mark.parametrize(
    ("change", "expected"),
    [
        (("BUILTIN_OPEN = 48", "BUILTIN_OPEN = 47"), "duplicate identity bit"),
        (("IMPORTLIB_MODULE = 0", "IMPORTLIB_MODULE = true"), "bit must be"),
        (("schema_version = 3", "schema_version = 3\nunknown = 1"), "top-level keys"),
        (('guard = "BUILTINS_IMPORT"', 'guard = "MISSING"'), "unknown builtin guard"),
        (
            ('owner = "IMPORTLIB_MODULE"', 'owner = "MISSING"'),
            "unknown acquisition owner",
        ),
        (("shape = false", 'shape = "false"'), "shape must be boolean"),
        (
            ('guards = ["MODULE_SPEC_CLASS"]', 'guards = ["MISSING"]'),
            "unknown write guard",
        ),
        (
            ('other = ["BUILTIN_DICT"]', 'other = ["MISSING"]'),
            "unknown source_callables.other identity",
        ),
        (
            ('other = ["BUILTIN_DICT"]', 'other = ["BUILTIN_DICT", "BUILTIN_DICT"]'),
            "source_callables.other must list distinct identities",
        ),
    ],
)
def test_catalog_rejects_invalid_declarations(tmp_path: Path, change, expected) -> None:
    before, after = change
    source = gen.SOURCE.read_text(encoding="utf-8")
    assert before in source
    path = tmp_path / "invalid.toml"
    path.write_text(source.replace(before, after, 1), encoding="utf-8")
    with pytest.raises(gen.SchemaError, match=expected):
        gen.load_schema(path)


def test_catalog_rejects_ambiguous_shape_identity_and_orphan_guard(
    tmp_path: Path,
) -> None:
    source = gen.SOURCE.read_text(encoding="utf-8")
    ambiguous = tmp_path / "ambiguous.toml"
    ambiguous.write_text(
        source.replace('identity = "BUILTIN_INT"', 'identity = "BUILTIN_BOOL"', 1),
        encoding="utf-8",
    )
    with pytest.raises(gen.SchemaError, match="ambiguous shape identity"):
        gen.load_schema(ambiguous)
    orphan = tmp_path / "orphan.toml"
    unused_bit = max(bit for _, bit in gen.load_schema().member_bits) + 1
    orphan.write_text(
        source.replace("[member_bits]", f"[member_bits]\nORPHAN = {unused_bit}", 1),
        encoding="utf-8",
    )
    with pytest.raises(gen.SchemaError, match="orphan member guards"):
        gen.load_schema(orphan)


def test_catalog_rejects_duplicate_and_contradictory_acquisitions(
    tmp_path: Path,
) -> None:
    source = gen.SOURCE.read_text(encoding="utf-8")
    for guard in ("IMPORTLIB_IMPORT_MODULE", "BUILTINS_IMPORT"):
        path = tmp_path / f"{guard}.toml"
        path.write_text(
            source
            + (
                '\n[[acquisition]]\nowner = "IMPORTLIB_MODULE"\nname = "import_module"\n'
                f'identity = "IMPORTLIB_IMPORT_MODULE"\nguard = "{guard}"\n'
            ),
            encoding="utf-8",
        )
        with pytest.raises(
            gen.SchemaError, match="duplicate or contradictory acquisition"
        ):
            gen.load_schema(path)


@pytest.mark.parametrize(
    ("module", "member", "identity", "guard"),
    [
        (
            "builtins",
            "len",
            catalog.PythonIdentity.BUILTIN_LEN,
            catalog.PythonMember.BUILTINS_LEN,
        ),
        (
            "importlib",
            "import_module",
            catalog.PythonIdentity.IMPORTLIB_IMPORT_MODULE,
            catalog.PythonMember.IMPORTLIB_IMPORT_MODULE,
        ),
        (
            "typing_extensions",
            "TYPE_CHECKING",
            catalog.PythonIdentity.STATIC_FALSE,
            catalog.PythonMember.TYPING_TYPE_CHECKING,
        ),
    ],
)
def test_real_acquisition_and_named_replacement_share_the_guard(
    module, member, identity, guard
) -> None:
    source = (
        f"import {module} as owner\nbefore = owner.{member}\n"
        f"owner.{member} = replacement\nafter = owner.{member}\n"
    )
    index = analyze_source_bindings(
        source,
        policy=PythonBindingPolicy(
            foreign_namespace_writes=(), callback_member_writes=0
        ),
    )
    # Source-line facts select actual attribute reads on either side of the
    # assignment. They do not query a rendered table to decide the answer.
    reads = {
        fact.node[0]: fact for fact in index.expressions if fact.node[-1] == "Attribute"
    }
    assert reads[2].identities & int(identity)
    assert not reads[4].identities & int(identity)
    assert python_canonical_member_writes(module, member) & int(guard)


def test_retained_descriptor_catalog_uses_exact_manifest_producers() -> None:
    assert gen.load_schema().builtin_return_captures == (
        (
            "BUILTIN_CLASSMETHOD",
            "RETAINED_CALLABLE_WRAPPER",
            "class_method",
            "molt_classmethod_new",
        ),
        (
            "BUILTIN_STATICMETHOD",
            "RETAINED_CALLABLE_WRAPPER",
            "static_method",
            "molt_staticmethod_new",
        ),
        (
            "BUILTIN_PROPERTY",
            "RETAINED_CALLABLE_WRAPPER",
            "property",
            "molt_property_new",
        ),
    )
    assert catalog.BUILTIN_RETURN_CAPTURES == {
        int(catalog.PythonIdentity.BUILTIN_CLASSMETHOD): (
            catalog.PythonIdentity.RETAINED_CALLABLE_WRAPPER,
            "class_method",
        ),
        int(catalog.PythonIdentity.BUILTIN_STATICMETHOD): (
            catalog.PythonIdentity.RETAINED_CALLABLE_WRAPPER,
            "static_method",
        ),
        int(catalog.PythonIdentity.BUILTIN_PROPERTY): (
            catalog.PythonIdentity.RETAINED_CALLABLE_WRAPPER,
            "property",
        ),
    }


@pytest.mark.parametrize(
    "before,after,expected",
    [
        (
            'producer = "molt_classmethod_new"',
            'producer = "molt_tk_do_one_event"',
            "manifest producer of the wrapper's arity",
        ),
        (
            'producer = "molt_classmethod_new"',
            'producer = "missing_producer"',
            "manifest producer of the wrapper's arity",
        ),
        (
            'protocol = "class_method"',
            'protocol = "subscript"',
            "callable wrapper protocol",
        ),
        (
            'protocol = "class_method"',
            'protocol = "unknown_wrapper"',
            "unknown builtin retained protocol",
        ),
        (
            'guard = "BUILTINS_CLASSMETHOD"\nshape = false',
            'guard = "BUILTINS_CLASSMETHOD"\nshape = true',
            "must not declare a shape",
        ),
    ],
)
def test_retained_descriptor_catalog_rejects_unproven_capture(
    tmp_path, before, after, expected
):
    source = gen.SOURCE.read_text(encoding="utf-8")
    assert before in source
    path = tmp_path / "invalid.toml"
    path.write_text(source.replace(before, after, 1), encoding="utf-8")
    with pytest.raises(gen.SchemaError, match=expected):
        gen.load_schema(path)


def test_synthetic_intrinsic_from_catalog_owns_all_native_producers():
    expected = {
        "require_intrinsic": (
            catalog.PythonIdentity.INTRINSICS_REQUIRE,
            "molt_require_intrinsic_runtime",
        ),
        "_require_intrinsic": (
            catalog.PythonIdentity.INTRINSICS_REQUIRE,
            "molt_require_intrinsic_runtime",
        ),
        "load_intrinsic": (
            catalog.PythonIdentity.INTRINSICS_LOAD,
            "molt_load_intrinsic_runtime",
        ),
        "_load_intrinsic": (
            catalog.PythonIdentity.INTRINSICS_LOAD,
            "molt_load_intrinsic_runtime",
        ),
        "runtime_active": (
            catalog.PythonIdentity.INTRINSICS_RUNTIME_ACTIVE,
            "molt_runtime_active_runtime",
        ),
    }
    assert dict(catalog.COMPILER_INTRINSIC_CALLABLES) == expected
    producers = {
        entry.name
        for entry in gen.parse_intrinsic_manifest(
            gen.INTRINSIC_MANIFEST.read_text(encoding="utf-8")
        )
    }
    assert {name for _, name in expected.values()} <= producers


@pytest.mark.parametrize(
    "before,after",
    [
        ('compiler_from = ["runtime_active"]', "compiler_from = []"),
        (
            'compiler_from = ["runtime_active"]',
            'compiler_from = ["runtime_active", "runtime_active"]',
        ),
        ('compiler_from = ["runtime_active"]', 'compiler_from = ["require_intrinsic"]'),
        ('compiler_from = ["runtime_active"]', "compiler_from = [1]"),
    ],
)
def test_synthetic_intrinsic_from_catalog_rejects_unclosed_producer(
    tmp_path, before, after
):
    source = tmp_path / "catalog.toml"
    text = gen.SOURCE.read_text(encoding="utf-8")
    assert before in text
    source.write_text(text.replace(before, after), encoding="utf-8")
    with pytest.raises(gen.SchemaError):
        gen.load_schema(source)


def test_every_guarded_builtin_needs_a_catalog_identity(tmp_path: Path) -> None:
    """A guard's fast arm proves a name; named lowering keys on its identity."""
    guards = tmp_path / "builtin_binding_guards.toml"
    guards.write_text(
        gen.BINDING_GUARDS.read_text(encoding="utf-8").replace(
            '    "zip",\n', '    "zip",\n    "input",\n', 1
        ),
        encoding="utf-8",
    )
    with pytest.raises(gen.SchemaError, match=r"\['input'\]"):
        gen.load_schema(binding_guards=guards)


def test_catalog_covers_every_builtin_the_frontend_lowers_by_name() -> None:
    """HF-776: a builtin without a row can never be proved, so it loses speed.

    The rows cover both builtin tables, less the names with no named lowering,
    and exactly the exception spellings bound on every supported target. Each
    catalogued name is bound in the running interpreter's builtins.
    """
    import builtins

    from molt.builtin_callables import BUILTIN_FUNC_SPECS
    from molt.frontend._types import BUILTIN_TYPE_TAGS
    from molt.frontend.exception_kinds_generated import BUILTIN_EXCEPTION_NAMES

    catalogued = set(catalog.BUILTIN_IDENTITIES)
    # The catalog grants target-independent identities. CPython 3.15
    # adds a declaration hook, a public exception and an immutable mapping.
    target_gated = {
        "PythonFinalizationError",
        "WindowsError",
        "ImportCycleError",
        "frozendict",
    }
    assert "__lazy_import__" not in catalogued
    assert set(BUILTIN_FUNC_SPECS) - {"pow", "round", "__lazy_import__"} <= catalogued
    assert BUILTIN_TYPE_TAGS["frozendict"] == 20
    assert set(BUILTIN_TYPE_TAGS) - {"memoryview", "frozendict"} <= catalogued
    exceptions = set(BUILTIN_EXCEPTION_NAMES) - target_gated
    assert exceptions <= catalogued and not target_gated & catalogued
    assert {"NotImplemented", "Ellipsis"} <= catalogued
    assert all(hasattr(builtins, name) for name in catalogued)


def test_builtin_roles_match_cpython_semantics() -> None:
    """The exception role is derived from runtime/exception_kinds.toml; the
    running interpreter is the independent oracle: exactly the catalogued
    names bound to a BaseException subclass. Caller-frame readers follow
    CPython's bltinmodule.c and super_init_without_args."""
    import builtins

    def names(mask: int) -> set[str]:
        return {
            name
            for name, (identity, _member) in catalog.BUILTIN_IDENTITIES.items()
            if int(identity) & mask
        }

    exceptions = {
        name
        for name in catalog.BUILTIN_IDENTITIES
        if isinstance(value := getattr(builtins, name), type)
        and issubclass(value, BaseException)
    }
    assert names(catalog.BUILTIN_EXCEPTION_CLASS_IDENTITIES) == exceptions
    assert names(catalog.BUILTIN_CALLER_FRAME_IDENTITIES) == {
        "locals",
        "vars",
        "eval",
        "exec",
        "super",
    }
    assert not (
        catalog.BUILTIN_EXCEPTION_CLASS_IDENTITIES
        & catalog.BUILTIN_CALLER_FRAME_IDENTITIES
    )


@pytest.mark.parametrize(
    ("before", "after", "expected"),
    [
        (
            'name = "locals"\nidentity = "BUILTIN_LOCALS"\nguard = "BUILTINS_LOCALS"\nshape = false\nrole = "caller_frame"\n',
            'name = "locals"\nidentity = "BUILTIN_LOCALS"\nguard = "BUILTINS_LOCALS"\nshape = false\nrole = "frame"\n',
            "unknown role",
        ),
        (
            'name = "AttributeError"\nidentity = "BUILTIN_ATTRIBUTEERROR"\nguard = "BUILTINS_ATTRIBUTEERROR"\nshape = false\n',
            'name = "AttributeError"\nidentity = "BUILTIN_ATTRIBUTEERROR"\nguard = "BUILTINS_ATTRIBUTEERROR"\nshape = false\nrole = "caller_frame"\n',
            "comes from exception_kinds.toml",
        ),
        (
            'name = "len"\nidentity = "BUILTIN_LEN"\nguard = "BUILTINS_LEN"\nshape = true\nrole = "observes_arguments"\n',
            'name = "len"\nidentity = "BUILTIN_LEN"\nguard = "BUILTINS_LEN"\nshape = true\nrole = "exception_class"\n',
            "comes from exception_kinds.toml",
        ),
    ],
)
def test_catalog_rejects_undeclarable_builtin_roles(
    tmp_path: Path, before, after, expected
) -> None:
    source = gen.SOURCE.read_text(encoding="utf-8")
    assert before in source
    path = tmp_path / "invalid.toml"
    path.write_text(source.replace(before, after, 1), encoding="utf-8")
    with pytest.raises(gen.SchemaError, match=expected):
        gen.load_schema(path)
