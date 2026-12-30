#!/usr/bin/env python3
"""Generate compiler-only Python identities and their acquisition/write tables."""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import json
import re
import sys
import tomllib
from enum import StrEnum
from typing import Final, NamedTuple, NewType, cast

_REPO_ROOT = Path(__file__).resolve().parents[1]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from tools.gen_runtime_names import load_names as load_runtime_names  # noqa: E402
from tools.generator_io import generator_main, rustfmt_source  # noqa: E402
from tools.intrinsic_manifest import parse_intrinsic_manifest  # noqa: E402
from tools.public_objects import (  # noqa: E402
    PublicConstructor,
    PublicObjectProducer,
    load_public_objects,
)

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "src/molt/compiler_analysis/python_identity_catalog.toml"
INTRINSIC_MANIFEST = ROOT / "runtime/molt-runtime/src/intrinsics/manifest.pyi"
BINDING_GUARDS = ROOT / "runtime/builtin_binding_guards.toml"
EXCEPTION_KINDS = ROOT / "runtime/exception_kinds.toml"
OUT_PYTHON = ROOT / "src/molt/compiler_analysis/python_identity_catalog_generated.py"
OUT_DISCOVERY = ROOT / "runtime/molt-discovery/src/catalog_generated.rs"
OUT_IDENTITY = ROOT / "runtime/molt-python-identity/src/identity_generated.rs"
OUT_INIT_SPEC = (
    ROOT
    / "runtime/molt-runtime/src/builtins/types/dataclasses/initializer_spec_generated.rs"
)
OUTPUTS = (OUT_PYTHON, OUT_INIT_SPEC)

# Validated source vocabulary used to generate both language types.
DemandPhaseName = NewType("DemandPhaseName", str)


class SchemaError(ValueError):
    """The identity authority contains an ambiguous or invalid declaration."""


class BuiltinRole(StrEnum):
    """What the binding analysis may assume about a builtin's call.

    ``exception_class`` constructs an exception without running Python or
    reading its arguments as names; it is derived from the exception identity
    authority (``runtime/exception_kinds.toml``), never declared. ``caller_frame``
    is declared: the builtin reads the calling frame's local bindings
    (CPython ``bltinmodule.c``: ``locals``, ``vars`` and ``eval``/``exec``
    without explicit mappings; ``super_init_without_args`` in
    ``typeobject.c``). ``observes_arguments`` is declared: the call reads its
    arguments and neither keeps one nor returns a bound member of one, so a
    namespace passed to it gains no writer. ``type_test`` is declared: the
    call hands its first argument to the metaclass check of its class operand
    (``__instancecheck__``, ``__subclasscheck__``) and otherwise only reads
    it (CPython ``object_isinstance``/``object_issubclass``), so it observes
    the subject exactly when that check is ``type``'s own.
    """

    EXCEPTION_CLASS = "exception_class"
    CALLER_FRAME = "caller_frame"
    OBSERVES_ARGUMENTS = "observes_arguments"
    TYPE_TEST = "type_test"


class MethodEffect(StrEnum):
    """What a native container descriptor does to its receiver."""

    OBSERVES = "observes"
    WRITES = "writes"
    WRITES_KEY = "writes_key"
    WRITES_UPDATE = "writes_update"
    BINDS = "binds"


_WRITE_SCOPE = {
    MethodEffect.WRITES: "CONTENTS",
    MethodEffect.WRITES_KEY: "KEY",
    MethodEffect.WRITES_UPDATE: "UPDATE",
}


class IteratorPayloadShape(StrEnum):
    ITEM = "item"
    TUPLE = "tuple"
    VALUE = "value"
    FLATTEN = "flatten"


class IteratorPayload(NamedTuple):
    position: int | None
    keyword: str | None
    shape: IteratorPayloadShape


def iterator_payload_slot(
    constructor: PublicConstructor, parameter: object
) -> tuple[int | None, str | None]:
    positions = (*constructor.posonly[1:], *constructor.positional)
    if constructor.vararg is not None and parameter == constructor.vararg:
        if positions:
            raise SchemaError("variadic iterator payload must be the positional tail")
        return None, None
    name = _reference(parameter, set(positions), "iterator parameter")
    return positions.index(name), name if name in constructor.positional else None


class BuiltinRow(NamedTuple):
    name: str
    identity: str
    guard: str
    shape: bool
    role: BuiltinRole | None


@dataclass(frozen=True)
class IntrinsicCallable:
    name: str
    identity: str
    minimum_arguments: int
    parameter_names: tuple[str, ...]
    target_property: str | None = None
    import_behavior: str | None = None
    argument_roles: tuple[str, ...] = ()
    acquisition: str | None = None
    compiler_from: tuple[str, ...] = ()
    attribute_read: tuple[int, str] | None = None
    native_initializer: str | None = None
    namespace_entry_read: tuple[int, int, int] | None = None
    class_value_read: str | None = None
    subclass_check: str | None = None
    none_without_feature: str | None = None
    result_identity: str | None = None
    iterator_payload: IteratorPayload | None = None


@dataclass(frozen=True)
class ImportCallable:
    identity: str
    behavior: str
    parameter_names: tuple[str, ...]
    argument_roles: tuple[str, ...]
    minimum_arguments: int
    target: str | None = None


@dataclass(frozen=True)
class TypingProvider:
    module: str
    parameter: str
    evaluators: str
    alias: str
    unpack: str


@dataclass(frozen=True)
class TemplateProvider:
    module: str
    template: str
    interpolation: str


@dataclass(frozen=True)
class Schema:
    identity_bits: tuple[tuple[str, int], ...]
    member_bits: tuple[tuple[str, int], ...]
    builtins: tuple[BuiltinRow, ...]
    guarded: tuple[str, ...]
    modules: tuple[tuple[str, str], ...]
    acquisitions: tuple[tuple[str, str, str, str], ...]
    writes: tuple[tuple[str, str, tuple[str, ...]], ...]
    target_properties: tuple[tuple[str, str], ...]
    intrinsic_callables: tuple[IntrinsicCallable, ...]
    import_behaviors: tuple[tuple[str, str], ...]
    import_argument_roles: tuple[tuple[str, str], ...]
    import_callables: tuple[ImportCallable, ...]
    builtin_return_captures: tuple[tuple[str, str, str, str], ...]
    native_initializers: tuple[tuple[str, tuple[str, ...]], ...]
    iterator_members: tuple[tuple[str, str, str, IteratorPayload], ...]
    import_spec_attributes: tuple[str, ...]
    typing_provider: TypingProvider
    template_provider: TemplateProvider
    import_spec_initializing: str
    # (variant name, attribute): the attributes whose write changes an
    # instance's type or a closure cell's contents.
    identity_writes: tuple[tuple[str, str], ...]
    # (container kind, ((method, effect on the receiver), ...)), in catalog order.
    builtin_methods: tuple[tuple[str, tuple[tuple[str, MethodEffect], ...]], ...]
    # The catalog's `source_callables` table: builtins whose call values a
    # source scan follows as iterations, the operator selector
    # constructors, and the other followed callables.
    source_iteration_callables: tuple[str, ...]
    native_selector_constructors: tuple[str, ...]
    source_callables: tuple[str, ...]
    # The catalog's `demand_phase` table: why a source value's deferred code
    # may run (`SourceDemandPhase`), its context-manager phases last
    # (`ContextExecutionPhase`), in catalog order.
    demand_phases: tuple[DemandPhaseName, ...]
    context_phases: tuple[DemandPhaseName, ...]
    # The catalog's `identity_groups` table: named identity masks
    # (`<NAME>_IDENTITIES`), in catalog order.
    identity_groups: tuple[tuple[str, tuple[str, ...]], ...]
    # The catalog's `element_protocol` table (`PythonElementProtocol`), in
    # catalog order.
    element_protocols: tuple[str, ...]
    # The catalog's `implicit_module_names`: module slots every table holds.
    implicit_module_names: tuple[str, ...]

    def identity_group_mask(self, identities: tuple[str, ...]) -> int:
        bits = dict(self.identity_bits)
        mask = 0
        for identity in identities:
            mask |= 1 << bits[identity]
        return mask

    def native_iterator_payloads(self) -> tuple[tuple[str, IteratorPayload], ...]:
        """Each native iterator's result identity and its payload."""
        return tuple(
            (row.result_identity, payload)
            for row in self.intrinsic_callables
            if (payload := row.iterator_payload) is not None
            and row.result_identity is not None
        ) + tuple(
            (identity, payload) for _, _, identity, payload in self.iterator_members
        )

    def source_iteration_identities(self) -> tuple[str, ...]:
        """`SOURCE_ITERATION_CALLABLES`: the listed builtins and every
        native iterator."""
        return tuple(
            dict.fromkeys(
                (
                    *self.source_iteration_callables,
                    *(identity for identity, _ in self.native_iterator_payloads()),
                )
            )
        )

    def source_callable_identities(self) -> tuple[str, ...]:
        """`SOURCE_CALLABLE_IDENTITIES`: the callables whose call values a
        source scan follows by call site: every intrinsic callable, every
        public import callable, every source iteration callable, the
        selector constructors and the listed others, in bit order."""
        bits = dict(self.identity_bits)
        names = {
            *(row.identity for row in self.intrinsic_callables),
            *(row.identity for row in self.import_callables if row.target is not None),
            *self.source_iteration_identities(),
            *self.native_selector_constructors,
            *self.source_callables,
        }
        return tuple(sorted(names, key=bits.__getitem__))


# The exact builtin container kinds whose native descriptors the catalog
# describes, and their Rust variants.
_BUILTIN_METHOD_KINDS: Final = {
    "list": "List",
    "dict": "Dict",
    "tuple": "Tuple",
    "str": "Str",
    "bytes": "Bytes",
    "bytearray": "Bytearray",
}


def _builtin_methods(
    raw: object,
) -> tuple[tuple[str, tuple[tuple[str, MethodEffect], ...]], ...]:
    if not isinstance(raw, dict) or set(raw) != set(_BUILTIN_METHOD_KINDS):
        raise SchemaError("builtin_method must describe exactly the container kinds")
    rows = []
    for kind in _BUILTIN_METHOD_KINDS:
        methods = raw[kind]
        if not isinstance(methods, dict) or not methods:
            raise SchemaError(f"builtin_method.{kind} must be a nonempty table")
        if any(
            re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name) is None
            or effect not in tuple(MethodEffect)
            or (
                kind != "dict"
                and effect in (MethodEffect.WRITES_KEY, MethodEffect.WRITES_UPDATE)
            )
            for name, effect in methods.items()
        ):
            raise SchemaError(f"builtin_method.{kind} maps identifiers to effects")
        rows.append(
            (
                kind,
                tuple((name, MethodEffect(effect)) for name, effect in methods.items()),
            )
        )
    return tuple(rows)


def _bits(raw: object, label: str) -> tuple[tuple[str, int], ...]:
    if not isinstance(raw, dict) or not raw:
        raise SchemaError(f"{label} must be a nonempty table")
    used: set[int] = set()
    rows: list[tuple[str, int]] = []
    for name, bit in raw.items():
        if re.fullmatch(r"[A-Z][A-Z0-9_]*", name) is None:
            raise SchemaError(f"invalid {label} name {name!r}")
        if type(bit) is not int or bit < 0:
            raise SchemaError(f"{label}.{name} bit must be a nonnegative integer")
        if bit in used:
            raise SchemaError(f"duplicate {label} bit {bit}")
        used.add(bit)
        rows.append((name, bit))
    return tuple(sorted(rows, key=lambda row: row[1]))


def _rows(
    raw: object, label: str, keys: set[str], optional: frozenset[str] = frozenset()
) -> list[dict[str, object]]:
    if not isinstance(raw, list) or not raw:
        raise SchemaError(f"{label} must be a nonempty array of tables")
    if any(
        not isinstance(row, dict)
        or not keys <= set(row)
        or not set(row) <= keys | optional
        for row in raw
    ):
        raise SchemaError(f"{label} rows require exactly {sorted(keys)}")
    return cast(list[dict[str, object]], raw)


def _reference(raw: object, names: set[str], label: str) -> str:
    if not isinstance(raw, str) or raw not in names:
        raise SchemaError(f"unknown {label} {raw!r}")
    return raw


def _name(raw: object, label: str, *, dotted: bool = False) -> str:
    if not isinstance(raw, str) or not all(
        part.isidentifier() for part in (raw.split(".") if dotted else (raw,))
    ):
        raise SchemaError(f"invalid {label} {raw!r}")
    return raw


def _semantic_enum_rows(raw: object, label: str) -> tuple[tuple[str, str], ...]:
    if not isinstance(raw, dict) or not raw:
        raise SchemaError(f"{label} must be a nonempty table")
    rows: list[tuple[str, str]] = []
    values: set[str] = set()
    for key, value in raw.items():
        if not isinstance(key, str) or re.fullmatch(r"[A-Z][A-Z0-9_]*", key) is None:
            raise SchemaError(f"invalid {label} member {key!r}")
        checked = _name(value, f"{label} value")
        if checked in values:
            raise SchemaError(f"duplicate {label} value {checked!r}")
        rows.append((key, checked))
        values.add(checked)
    return tuple(rows)


def _import_argument_roles(
    raw: object, names: set[str], parameters: tuple[str, ...]
) -> tuple[str, ...]:
    if not isinstance(raw, list) or len(raw) != len(parameters):
        raise SchemaError("import argument roles must match the producer signature")
    roles = tuple(_reference(value, names, "import argument role") for value in raw)
    if len(set(roles)) != len(roles) or roles.count("NAME") != 1:
        raise SchemaError("import argument roles need one name and no duplicates")
    return roles


def load_schema(
    path: Path = SOURCE,
    *,
    intrinsic_manifest: Path = INTRINSIC_MANIFEST,
    binding_guards: Path = BINDING_GUARDS,
    exception_kinds: Path = EXCEPTION_KINDS,
) -> Schema:
    from tools import gen_exception_kinds

    exception_names = gen_exception_kinds.builtin_bound_names(
        gen_exception_kinds.load_table(exception_kinds)
    )
    try:
        data = tomllib.loads(path.read_text(encoding="utf-8"))
    except tomllib.TOMLDecodeError as exc:
        raise SchemaError(str(exc)) from exc
    if set(data) != {
        "schema_version",
        "identity_bits",
        "member_bits",
        "builtin",
        "module",
        "acquisition",
        "write",
        "target_property",
        "intrinsic_callable",
        "import_behavior",
        "import_argument_role",
        "import_callable",
        "native_initializer",
        "iterator_member",
        "typing_provider",
        "template_provider",
        "import_spec_attributes",
        "import_spec_initializing",
        "identity_write",
        "builtin_method",
        "source_callables",
        "demand_phase",
        "identity_groups",
        "element_protocol",
        "implicit_module_names",
    }:
        raise SchemaError("unknown or missing identity-catalog top-level keys")
    if type(data["schema_version"]) is not int or data["schema_version"] != 3:
        raise SchemaError("schema_version must be integer 3")
    raw_initializers = data["native_initializer"]
    if not isinstance(raw_initializers, dict) or not raw_initializers:
        raise SchemaError("native_initializer must be a nonempty table")
    native_initializers = []
    for name, fields in raw_initializers.items():
        if name != "DATACLASS":
            raise SchemaError("native initializer has no implementation")
        if (
            re.fullmatch(r"[A-Z][A-Z0-9_]*", name) is None
            or not isinstance(fields, list)
            or not fields
        ):
            raise SchemaError("invalid native initializer layout")
        if any(
            not isinstance(field, str)
            or re.fullmatch(r"[A-Z][A-Z0-9_]*", field) is None
            for field in fields
        ) or len(set(fields)) != len(fields):
            raise SchemaError("native initializer fields must be unique closed names")
        native_initializers.append((name, tuple(fields)))
    identities = _bits(data["identity_bits"], "identity")
    members = _bits(data["member_bits"], "member")
    identity_names, member_names = set(dict(identities)), set(dict(members))
    element_protocols = _element_protocols(data["element_protocol"])
    if not {"OTHER", "UNBOUND"} <= identity_names:
        raise SchemaError("identity sentinels OTHER and UNBOUND are required")
    builtins: list[BuiltinRow] = []
    builtin_return_captures = []
    builtin_names: set[str] = set()
    shape_identities: set[str] = set()
    for row in _rows(
        data["builtin"],
        "builtin",
        {"name", "identity", "guard", "shape"},
        frozenset({"return_capture", "role"}),
    ):
        name = _name(row["name"], "builtin name")
        if name in builtin_names:
            raise SchemaError(f"duplicate builtin {name!r}")
        builtin_names.add(name)
        if type(row["shape"]) is not bool:
            raise SchemaError(f"builtin {name!r} shape must be boolean")
        identity = _reference(row["identity"], identity_names, "builtin identity")
        shape = row["shape"]
        if shape:
            if identity in shape_identities:
                raise SchemaError(f"ambiguous shape identity {identity!r}")
            shape_identities.add(identity)
        if "return_capture" in row:
            capture = row["return_capture"]
            if shape:
                raise SchemaError("builtin retained wrapper must not declare a shape")
            if not isinstance(capture, dict) or set(capture) != {
                "producer",
                "result",
                "protocol",
            }:
                raise SchemaError(
                    "builtin return_capture requires producer, result and protocol"
                )
            protocol = capture["protocol"]
            if protocol not in element_protocols:
                raise SchemaError("unknown builtin retained protocol")
            if protocol not in {"class_method", "static_method", "property"}:
                raise SchemaError("builtin capture requires callable wrapper protocol")
            builtin_return_captures.append(
                (
                    identity,
                    _reference(
                        capture["result"], identity_names, "builtin capture result"
                    ),
                    protocol,
                    _name(capture["producer"], "builtin capture producer"),
                )
            )
        role = BuiltinRole.EXCEPTION_CLASS if name in exception_names else None
        if "role" in row:
            try:
                declared = BuiltinRole(row["role"])
            except (TypeError, ValueError) as error:
                raise SchemaError(f"builtin {name!r} has an unknown role") from error
            if declared is BuiltinRole.EXCEPTION_CLASS or role is not None:
                raise SchemaError(
                    f"builtin {name!r}: exception_class comes from exception_kinds.toml"
                )
            role = declared
        builtins.append(
            BuiltinRow(
                name,
                identity,
                _reference(row["guard"], member_names, "builtin guard"),
                shape,
                role,
            )
        )
    # A guard's fast arm proves a builtin by name; every named lowering keys on
    # the proved identity (HF-776), so each guarded name needs a catalog row.
    guarded = tomllib.loads(binding_guards.read_text(encoding="utf-8")).get("names")
    if not isinstance(guarded, list):
        raise SchemaError("builtin binding guard table has no names array")
    if missing := sorted(set(guarded) - builtin_names):
        raise SchemaError(f"guarded builtins without a catalog identity: {missing}")
    modules: list[tuple[str, str]] = []
    module_names: set[str] = set()
    for row in _rows(data["module"], "module", {"name", "identity"}):
        name = _name(row["name"], "module name", dotted=True)
        if name in module_names:
            raise SchemaError(f"duplicate module {name!r}")
        module_names.add(name)
        modules.append(
            (name, _reference(row["identity"], identity_names, "module identity"))
        )
    module_map = dict(modules)
    if "builtins" not in module_map:
        raise SchemaError("the builtin acquisition owner is missing")
    acquisition_keys = {(module_map["builtins"], name) for name in builtin_names}
    acquisitions: list[tuple[str, str, str, str]] = []
    for row in _rows(
        data["acquisition"], "acquisition", {"owner", "name", "identity", "guard"}
    ):
        owner = _reference(row["owner"], set(module_map.values()), "acquisition owner")
        name = _name(row["name"], "acquisition member")
        if (owner, name) in acquisition_keys:
            raise SchemaError(
                f"duplicate or contradictory acquisition {(owner, name)!r}"
            )
        acquisition_keys.add((owner, name))
        acquisitions.append(
            (
                owner,
                name,
                _reference(row["identity"], identity_names, "acquisition identity"),
                _reference(row["guard"], member_names, "acquisition guard"),
            )
        )
    writes: list[tuple[str, str, tuple[str, ...]]] = []
    write_keys: set[tuple[str, str]] = set()
    for row in _rows(data["write"], "write", {"owner", "name", "guards"}):
        owner = _reference(row["owner"], identity_names, "write owner")
        name = "*" if row["name"] == "*" else _name(row["name"], "write member")
        if (owner, name) in write_keys:
            raise SchemaError(f"duplicate write {(owner, name)!r}")
        write_keys.add((owner, name))
        guards = row["guards"]
        if not isinstance(guards, list) or not guards:
            raise SchemaError("write guards must be a nonempty array")
        checked = tuple(
            _reference(guard, member_names, "write guard") for guard in guards
        )
        if len(set(checked)) != len(checked):
            raise SchemaError("duplicate write guard")
        writes.append((owner, name, checked))
    used_guards = {row.guard for row in builtins}
    used_guards.update(guard for _, _, _, guard in acquisitions)
    used_guards.update(guard for _, _, guards in writes for guard in guards)
    if used_guards != member_names:
        raise SchemaError(f"orphan member guards: {sorted(member_names - used_guards)}")
    properties = data["target_property"]
    if not isinstance(properties, dict) or not properties:
        raise SchemaError("target_property must be a nonempty table")
    target_properties: list[tuple[str, str]] = []
    property_values: set[str] = set()
    for name, value in properties.items():
        if re.fullmatch(r"[A-Z][A-Z0-9_]*", name) is None:
            raise SchemaError(f"invalid target property {name!r}")
        checked = _name(value, "target property value")
        if checked in property_values:
            raise SchemaError(f"duplicate target property value {checked!r}")
        property_values.add(checked)
        target_properties.append((name, checked))
    import_behaviors = _semantic_enum_rows(data["import_behavior"], "import behavior")
    import_roles = _semantic_enum_rows(
        data["import_argument_role"], "import argument role"
    )
    behavior_names = set(dict(import_behaviors))
    role_names = set(dict(import_roles))
    owner_modules = {identity: name for name, identity in modules}
    public_targets = {row.name: row.identity for row in builtins}
    public_targets.update(
        (owner_modules[owner] + "." + name, identity)
        for owner, name, identity, _guard in acquisitions
    )
    import_callables: list[ImportCallable] = []
    import_identities: set[str] = set()
    import_targets: set[str] = set()
    for row in _rows(
        data["import_callable"],
        "import callable",
        {
            "identity",
            "target",
            "behavior",
            "parameter_names",
            "argument_roles",
            "minimum_arguments",
        },
    ):
        identity = _reference(
            row["identity"], identity_names, "import callable identity"
        )
        target = row["target"]
        if not isinstance(target, str) or public_targets.get(target) != identity:
            raise SchemaError(
                "public import callable has no matching acquisition producer"
            )
        if identity in import_identities or target in import_targets:
            raise SchemaError("duplicate public import callable")
        parameters_raw = row["parameter_names"]
        if not isinstance(parameters_raw, list):
            raise SchemaError("import parameter names must be an array")
        parameters = tuple(_name(value, "import parameter") for value in parameters_raw)
        if len(set(parameters)) != len(parameters):
            raise SchemaError("duplicate import parameter")
        minimum = row["minimum_arguments"]
        if type(minimum) is not int or not 0 <= minimum <= len(parameters):
            raise SchemaError("invalid minimum import argument count")
        import_callables.append(
            ImportCallable(
                identity,
                _reference(row["behavior"], behavior_names, "import behavior"),
                parameters,
                _import_argument_roles(row["argument_roles"], role_names, parameters),
                minimum,
                target,
            )
        )
        import_identities.add(identity)
        import_targets.add(target)
    producers = {
        entry.name: entry
        for entry in parse_intrinsic_manifest(
            intrinsic_manifest.read_text(encoding="utf-8")
        )
    }
    for _identity, _result, protocol, producer_name in builtin_return_captures:
        # The decorated function is the producer's first argument; property's
        # producer also takes the fset and fdel the decorator form leaves None.
        if (
            producer_name not in producers
            or producers[producer_name].arity != _CAPTURE_PRODUCER_ARITY[protocol]
        ):
            raise SchemaError(
                "builtin capture requires its manifest producer of the wrapper's arity"
            )
    compiler_from_names: set[str] = set()
    intrinsic_callables: list[IntrinsicCallable] = []
    intrinsic_names: set[str] = set()
    intrinsic_identities: set[str] = set()
    used_properties: set[str] = set()
    other_callable_identities = {row.identity for row in builtins}
    other_callable_identities.update(identity for _, identity in modules)
    other_callable_identities.update(identity for _, _, identity, _ in acquisitions)
    other_callable_identities.update(
        {"OTHER", "UNBOUND", "INERT_VALUE", "STATIC_FALSE"}
    )
    rows = data["intrinsic_callable"]
    if not isinstance(rows, list) or not rows:
        raise SchemaError("intrinsic_callable must be a nonempty array of tables")
    runtime_features = tomllib.loads(
        (ROOT / "runtime/molt-runtime/Cargo.toml").read_text(encoding="utf-8")
    )["features"]
    public_objects = load_public_objects()
    iterator_classes: set[str] = set()
    for row in rows:
        if not isinstance(row, dict) or set(row) - {"compiler_from"} not in (
            {"name", "identity", "target_property"},
            {"name", "identity", "result_identity"},
            {"name", "identity", "result_identity", "iterator_payload"},
            {"name", "identity", "import_behavior", "argument_roles"},
            {"name", "identity", "acquisition"},
            {"name", "identity", "attribute_read"},
            {"name", "identity", "namespace_entry_read"},
            {"name", "identity", "class_value_read"},
            {"name", "identity", "subclass_check"},
            {"name", "identity", "none_without_feature"},
            {"name", "identity", "native_initializer"},
            {"name", "identity"},
        ):
            raise SchemaError("intrinsic callable requires one explicit semantic facet")
        if set(row) == {"name", "identity"}:
            raise SchemaError("intrinsic callable requires one explicit semantic facet")
        name = _name(row["name"], "intrinsic callable name")
        identity = _reference(row["identity"], identity_names, "intrinsic identity")
        result_identity = (
            _reference(
                row["result_identity"], identity_names, "intrinsic result identity"
            )
            if "result_identity" in row
            else None
        )
        target_property = (
            _reference(row["target_property"], set(properties), "target property")
            if "target_property" in row
            else None
        )
        import_behavior = (
            _reference(row["import_behavior"], behavior_names, "import behavior")
            if "import_behavior" in row
            else None
        )
        acquisition = row.get("acquisition")
        if "acquisition" in row and (
            not isinstance(acquisition, str)
            or acquisition not in {"required", "optional"}
        ):
            raise SchemaError("intrinsic acquisition must be required or optional")
        if name in intrinsic_names:
            raise SchemaError(f"duplicate intrinsic callable {name!r}")
        shared_acquisition = acquisition is not None and identity in {
            value for owner, _, value, _ in acquisitions if owner == "INTRINSICS_MODULE"
        }
        if identity in intrinsic_identities or (
            identity in other_callable_identities and not shared_acquisition
        ):
            raise SchemaError(f"ambiguous intrinsic identity {identity!r}")
        producer = producers.get(name)
        if producer is None:
            raise SchemaError(f"intrinsic callable {name!r} has no manifest producer")
        iterator_payload = None
        if "iterator_payload" in row:
            record = row["iterator_payload"]
            public = public_objects.get(name)
            if (
                not isinstance(record, dict)
                or set(record) != {"parameter", "shape"}
                or result_identity is None
                or result_identity in iterator_classes
                or producer.arity != 0
                or public is None
                or public.producer is not PublicObjectProducer.INTRINSIC
                or public.constructor is None
            ):
                raise SchemaError(
                    "iterator payload requires a stable native constructor"
                )
            slot = iterator_payload_slot(public.constructor, record["parameter"])
            if public.constructor_312 is not None and slot != iterator_payload_slot(
                public.constructor_312, record["parameter"]
            ):
                raise SchemaError("iterator payload moved between constructor versions")
            try:
                shape = IteratorPayloadShape(record["shape"])
            except (TypeError, ValueError) as error:
                raise SchemaError("unknown iterator payload shape") from error
            iterator_payload = IteratorPayload(*slot, shape)
            iterator_classes.add(result_identity)
        missing_feature = row.get("none_without_feature")
        if "none_without_feature" in row and (
            not isinstance(missing_feature, str)
            or missing_feature not in runtime_features
        ):
            raise SchemaError(
                "conditional normal result requires a runtime Cargo feature"
            )
        attribute_read = row.get("attribute_read")
        if attribute_read is not None:
            if not isinstance(attribute_read, dict) or set(attribute_read) != {
                "argument",
                "member",
            }:
                raise SchemaError("attribute read requires an argument and member")
            if producer.arity != 1:
                raise SchemaError("attribute reader requires one manifest parameter")
            argument = attribute_read["argument"]
            if type(argument) is not int or not 0 <= argument < producer.arity:
                raise SchemaError("attribute read argument has no manifest parameter")
            attribute_read = (
                argument,
                _name(attribute_read["member"], "attribute member"),
            )
        namespace_entry_read = row.get("namespace_entry_read")
        if namespace_entry_read is not None:
            if not isinstance(namespace_entry_read, dict) or set(
                namespace_entry_read
            ) != {"owner", "name", "missing"}:
                raise SchemaError(
                    "namespace entry read requires owner, name and missing"
                )
            positions = tuple(
                namespace_entry_read[role] for role in ("owner", "name", "missing")
            )
            if producer.arity != 3 or sorted(
                position for position in positions if type(position) is int
            ) != [0, 1, 2]:
                raise SchemaError(
                    "namespace entry read maps three distinct manifest parameters"
                )
            namespace_entry_read = positions
        class_value_read = row.get("class_value_read")
        if class_value_read is not None:
            class_value_read = _name(class_value_read, "class value attribute")
            if producer.arity != 1:
                raise SchemaError("class value reader takes exactly the class")
        subclass_check = row.get("subclass_check")
        if subclass_check is not None:
            if subclass_check not in {"SUBCLASS", "ANSWER"}:
                raise SchemaError("subclass check names its result")
            if producer.arity != 2:
                raise SchemaError("subclass check takes exactly two classes")
        native_initializer = row.get("native_initializer")
        if native_initializer is not None:
            _reference(native_initializer, set(raw_initializers), "native initializer")
            if producer.arity != 3:
                raise SchemaError(
                    "native initializer requires class, schema and specification"
                )
        if target_property is not None and producer.arity != 0:
            raise SchemaError(
                f"target property intrinsic {name!r} must take no arguments"
            )
        if acquisition is not None and (not shared_acquisition or producer.arity != 2):
            raise SchemaError(
                "intrinsic acquisition requires its two-argument public producer"
            )
        raw_from = row.get("compiler_from", [])
        if not isinstance(raw_from, list) or ("compiler_from" in row and not raw_from):
            raise SchemaError("compiler_from must be a nonempty array of member names")
        compiler_from = tuple(_name(item, "compiler From member") for item in raw_from)
        if len(set(compiler_from)) != len(
            compiler_from
        ) or compiler_from_names.intersection(compiler_from):
            raise SchemaError("duplicate compiler From member producer")
        for member in compiler_from:
            acquired = next(
                (
                    value
                    for owner, attr, value, _ in acquisitions
                    if owner == "INTRINSICS_MODULE" and attr == member
                ),
                identity,
            )
            if acquired != identity:
                raise SchemaError("compiler From producer contradicts member identity")
        compiler_from_names.update(compiler_from)
        argument_roles = (
            _import_argument_roles(
                row["argument_roles"], role_names, producer.parameter_names
            )
            if import_behavior is not None
            else ()
        )
        if import_behavior is not None:
            if identity in import_identities:
                raise SchemaError("duplicate intrinsic import callable")
            import_callables.append(
                ImportCallable(
                    identity,
                    import_behavior,
                    producer.parameter_names,
                    argument_roles,
                    producer.arity - len(producer.defaults),
                )
            )
            import_identities.add(identity)
        intrinsic_names.add(name)
        intrinsic_identities.add(identity)
        if target_property is not None:
            used_properties.add(target_property)
        intrinsic_callables.append(
            IntrinsicCallable(
                name,
                identity,
                producer.arity - len(producer.defaults),
                producer.parameter_names,
                target_property,
                import_behavior,
                argument_roles,
                acquisition,
                compiler_from,
                attribute_read,
                native_initializer,
                namespace_entry_read,
                class_value_read,
                subclass_check,
                missing_feature,
                result_identity,
                iterator_payload,
            )
        )
    iterator_members = []
    iterator_member_keys: set[tuple[str, str]] = set()
    for row in _rows(
        data["iterator_member"],
        "iterator member",
        {"owner", "member", "identity", "producer", "shape"},
    ):
        owner = _reference(row["owner"], iterator_classes, "iterator owner")
        member = _name(row["member"], "iterator member name")
        identity = _reference(
            row["identity"], identity_names, "iterator member identity"
        )
        producer_name = _name(row["producer"], "iterator member producer")
        entry = producers.get(producer_name)
        if entry is None or entry.arity != 2:
            raise SchemaError("iterator class method requires a class and one iterable")
        if identity in intrinsic_identities or identity in other_callable_identities:
            raise SchemaError(f"ambiguous iterator member identity {identity!r}")
        try:
            shape = IteratorPayloadShape(row["shape"])
        except (TypeError, ValueError) as error:
            raise SchemaError("unknown iterator member payload shape") from error
        key = (owner, member)
        if key in iterator_member_keys:
            raise SchemaError(f"duplicate iterator member {owner}.{member}")
        iterator_member_keys.add(key)
        intrinsic_identities.add(identity)
        iterator_members.append(
            (owner, member, identity, IteratorPayload(0, None, shape))
        )
    if used_properties != set(properties):
        raise SchemaError(
            f"orphan target properties: {sorted(set(properties) - used_properties)}"
        )
    used_behaviors = {row.behavior for row in import_callables}
    used_roles = {role for row in import_callables for role in row.argument_roles}
    if used_behaviors != behavior_names or used_roles != role_names:
        raise SchemaError("orphan import behavior or argument role")
    if {
        row.native_initializer
        for row in intrinsic_callables
        if row.native_initializer is not None
    } != set(raw_initializers):
        raise SchemaError("native initializer has no intrinsic producer")
    return Schema(
        identities,
        members,
        tuple(builtins),
        tuple(guarded),
        tuple(modules),
        tuple(acquisitions),
        tuple(writes),
        tuple(target_properties),
        tuple(intrinsic_callables),
        import_behaviors,
        import_roles,
        tuple(import_callables),
        tuple(builtin_return_captures),
        tuple(native_initializers),
        tuple(iterator_members),
        _import_spec_attributes(data["import_spec_attributes"]),
        _typing_provider(data["typing_provider"]),
        _template_provider(data["template_provider"]),
        _name(data["import_spec_initializing"], "import_spec_initializing"),
        _identity_writes(data["identity_write"]),
        _builtin_methods(data["builtin_method"]),
        *_source_callables(data["source_callables"], identity_names),
        *_demand_phases(data["demand_phase"]),
        _identity_groups(data["identity_groups"], identity_names),
        element_protocols,
        _implicit_module_names(data["implicit_module_names"]),
    )


# The manifest arity of each wrapper protocol's producer.
_CAPTURE_PRODUCER_ARITY: Final = {"class_method": 1, "static_method": 1, "property": 3}


def _implicit_module_names(raw: object) -> tuple[str, ...]:
    if (
        not isinstance(raw, list)
        or not raw
        or len(set(raw)) != len(raw)
        or not all(
            isinstance(name, str) and re.fullmatch(r"__[a-z_]+__", name) for name in raw
        )
    ):
        raise SchemaError("implicit_module_names must list unique dunder names")
    return tuple(raw)


def _element_protocols(raw: object) -> tuple[str, ...]:
    if not isinstance(raw, dict) or set(raw) != {"protocols"}:
        raise SchemaError("element_protocol must name exactly ['protocols']")
    names = raw["protocols"]
    if (
        not isinstance(names, list)
        or not names
        or len(set(names)) != len(names)
        or not all(
            isinstance(name, str) and re.fullmatch(r"[a-z][a-z_]*", name)
            for name in names
        )
    ):
        raise SchemaError("element_protocol.protocols must list snake_case names")
    return tuple(names)


def _identity_groups(
    raw: object, identity_names: set[str]
) -> tuple[tuple[str, tuple[str, ...]], ...]:
    if not isinstance(raw, dict) or not raw:
        raise SchemaError("identity_groups must be a nonempty table")
    groups = []
    for name, identities in raw.items():
        if not re.fullmatch(r"[a-z][a-z_]*", name):
            raise SchemaError(f"identity_groups.{name} must be a snake_case name")
        if (
            not isinstance(identities, list)
            or not identities
            or len(set(identities)) != len(identities)
        ):
            raise SchemaError(f"identity_groups.{name} must list distinct identities")
        groups.append(
            (
                name,
                tuple(
                    _reference(identity, identity_names, f"identity_groups.{name}")
                    for identity in identities
                ),
            )
        )
    return tuple(groups)


def _demand_phases(
    raw: object,
) -> tuple[tuple[DemandPhaseName, ...], tuple[DemandPhaseName, ...]]:
    keys = ("phases", "context")
    if not isinstance(raw, dict) or set(raw) != set(keys):
        raise SchemaError(f"demand_phase must name exactly {list(keys)}")
    lists: list[tuple[DemandPhaseName, ...]] = []
    for key in keys:
        names = raw[key]
        if (
            not isinstance(names, list)
            or not names
            or not all(
                isinstance(name, str) and re.fullmatch(r"[a-z][a-z_]*", name)
                for name in names
            )
        ):
            raise SchemaError(f"demand_phase.{key} must list snake_case phase names")
        lists.append(tuple(DemandPhaseName(name) for name in names))
    phases, context = lists
    if len(set(phases) | set(context)) != len(phases) + len(context):
        raise SchemaError("demand_phase names must be unique")
    return (*phases, *context), context


def _source_callables(
    raw: object, identity_names: set[str]
) -> tuple[tuple[str, ...], tuple[str, ...], tuple[str, ...]]:
    keys = ("iteration", "selector_constructors", "other")
    if not isinstance(raw, dict) or set(raw) != set(keys):
        raise SchemaError(f"source_callables must name exactly {list(keys)}")
    lists = []
    for key in keys:
        names = raw[key]
        if not isinstance(names, list) or not names or len(set(names)) != len(names):
            raise SchemaError(f"source_callables.{key} must list distinct identities")
        lists.append(
            tuple(
                _reference(name, identity_names, f"source_callables.{key} identity")
                for name in names
            )
        )
    return lists[0], lists[1], lists[2]


def _typing_provider(raw: object) -> TypingProvider:
    if not isinstance(raw, dict) or set(raw) != {
        "module",
        "parameter",
        "evaluators",
        "alias",
        "unpack",
    }:
        raise SchemaError("invalid typing provider")
    return TypingProvider(
        _name(raw["module"], "typing module", dotted=True),
        _name(raw["parameter"], "type parameter factory"),
        _name(raw["evaluators"], "type evaluator binding"),
        _name(raw["alias"], "type alias factory"),
        _name(raw["unpack"], "variadic type subscript"),
    )


def _template_provider(raw: object) -> TemplateProvider:
    if not isinstance(raw, dict) or set(raw) != {"module", "template", "interpolation"}:
        raise SchemaError("invalid template provider")
    return TemplateProvider(
        _name(raw["module"], "template module", dotted=True),
        _name(raw["template"], "template constructor"),
        _name(raw["interpolation"], "interpolation constructor"),
    )


def _import_spec_attributes(raw: object) -> tuple[str, ...]:
    if (
        not isinstance(raw, list)
        or not raw
        or any(
            not isinstance(name, str) or re.fullmatch(r"__[a-z_]+__", name) is None
            for name in raw
        )
        or len(set(raw)) != len(raw)
    ):
        raise SchemaError("import_spec_attributes must list distinct dunder names")
    return tuple(raw)


def _identity_writes(raw: object) -> tuple[tuple[str, str], ...]:
    if (
        not isinstance(raw, dict)
        or not raw
        or any(
            re.fullmatch(r"[a-z][a-z_]*", variant) is None
            or not isinstance(attribute, str)
            or re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", attribute) is None
            for variant, attribute in raw.items()
        )
        or len(set(raw.values())) != len(raw)
    ):
        raise SchemaError(
            "identity_write maps snake_case variants to distinct attributes"
        )
    return tuple(raw.items())


def render_python(schema: Schema) -> str:
    lines = [
        "# @generated by tools/gen_python_identity_catalog.py from\n",
        "# src/molt/compiler_analysis/python_identity_catalog.toml,\n",
        "# runtime/exception_kinds.toml, runtime/molt-runtime/src/intrinsics/public_objects.toml and\n",
        "# runtime/molt-runtime/src/intrinsics/manifest.pyi. DO NOT EDIT.\n",
        '"""Closed compiler-only identities, acquisitions and mutation guards."""\n\n',
        "from __future__ import annotations\n\n",
        "from enum import Enum, IntEnum, IntFlag, StrEnum\nfrom types import MappingProxyType\n",
        "from typing import Final, Literal, Mapping, NamedTuple, TypeAlias\n\n\n",
    ]
    context = set(schema.context_phases)
    lines.append("ContextExecutionPhase = Literal[\n")
    lines.extend(f'    "{phase}",\n' for phase in schema.context_phases)
    lines.append("]\nSourceDemandPhase = Literal[\n")
    lines.extend(
        f'    "{phase}",\n' for phase in schema.demand_phases if phase not in context
    )
    lines.append("    ContextExecutionPhase,\n]\n\n\n")
    lines.append(
        "class PythonElementProtocol(StrEnum):\n"
        '    """How a source element is read."""\n\n'
    )
    lines.extend(
        f'    {protocol.upper()} = "{protocol}"\n'
        for protocol in schema.element_protocols
    )
    lines.append("\n\n")
    for name, rows in (
        ("PythonIdentity", schema.identity_bits),
        ("PythonMember", schema.member_bits),
    ):
        lines.append(f"class {name}(IntFlag):\n")
        lines.extend(f"    {member} = 1 << {bit}\n" for member, bit in rows)
        lines.append("\n\n")
    lines.append("class PythonTargetProperty(Enum):\n")
    lines.extend(
        f"    {name} = {value!r}\n" for name, value in schema.target_properties
    )
    lines.append("\n\n")
    lines.append("class PythonNativeInitializer(Enum):\n")
    lines.extend(
        f"    {name} = {name.lower()!r}\n" for name, _ in schema.native_initializers
    )
    lines.append("\n\n")
    for name, fields in schema.native_initializers:
        lines.append(f"class {name.title()}InitSpecField(IntEnum):\n")
        lines.extend(f"    {field} = {index}\n" for index, field in enumerate(fields))
        lines.append("\n\n")
    for name, rows in (
        ("PythonImportBehavior", schema.import_behaviors),
        ("PythonImportArgumentRole", schema.import_argument_roles),
    ):
        lines.append(f"class {name}(Enum):\n")
        lines.extend(f"    {member} = {value!r}\n" for member, value in rows)
        lines.append("\n\n")
    lines.extend(
        [
            "IdentityMask: TypeAlias = int\nMemberMask: TypeAlias = int\n",
            "NO_IDENTITIES: Final[IdentityMask] = 0\n",
            "OTHER_IDENTITY: Final[IdentityMask] = int(PythonIdentity.OTHER)\n",
            "UNBOUND_IDENTITY: Final[IdentityMask] = int(PythonIdentity.UNBOUND)\n",
            "UNKNOWN_IDENTITY: Final[IdentityMask] = OTHER_IDENTITY | UNBOUND_IDENTITY\n",
            "SENTINEL_IDENTITIES: Final[IdentityMask] = UNKNOWN_IDENTITY\n",
            "NO_INVALID_MEMBERS: Final[MemberMask] = 0\n",
            f"ALL_INVALID_MEMBERS: Final[MemberMask] = {sum(1 << bit for _, bit in schema.member_bits)}\n\n",
        ]
    )

    def mapping(
        name: str, key_type: str, value_type: str, rows: list[tuple[str, str]]
    ) -> None:
        lines.append(
            f"{name}: Final[Mapping[{key_type}, {value_type}]] = MappingProxyType(\n    {{\n"
        )
        lines.extend(f"        {key}: {value},\n" for key, value in rows)
        lines.append("    }\n)\n\n")

    lines.extend(
        [
            "class PythonImportCallable(NamedTuple):\n",
            "    behavior: PythonImportBehavior\n",
            "    parameter_names: tuple[str, ...]\n",
            "    argument_roles: tuple[PythonImportArgumentRole, ...]\n",
            "    minimum_arguments: int\n",
            "    positional_only: bool\n\n\n",
        ]
    )

    def import_callable(row: ImportCallable) -> str:
        roles = (
            "("
            + "".join(
                f"PythonImportArgumentRole.{role}, " for role in row.argument_roles
            )
            + ")"
        )
        return (
            f"PythonImportCallable(PythonImportBehavior.{row.behavior}, "
            f"{row.parameter_names!r}, {roles}, {row.minimum_arguments}, {row.target is None})"
        )

    mapping(
        "IMPORT_CALLABLES",
        "IdentityMask",
        "PythonImportCallable",
        [
            (f"int(PythonIdentity.{row.identity})", import_callable(row))
            for row in schema.import_callables
        ],
    )
    mapping(
        "IMPORT_CALLABLES_BY_TARGET",
        "str",
        "PythonImportCallable",
        [
            (repr(row.target), f"IMPORT_CALLABLES[int(PythonIdentity.{row.identity})]")
            for row in schema.import_callables
            if row.target is not None
        ],
    )
    lines.append("PUBLIC_RUNTIME_IMPORT_IDENTITIES: Final[IdentityMask] = (\n")
    lines.extend(
        f"    int(PythonIdentity.{row.identity}) |\n"
        for row in schema.import_callables
        if row.target is not None
    )
    lines.append("    0\n)\n\n")
    for name, identities in (
        ("SOURCE_ITERATION_CALLABLES", schema.source_iteration_identities()),
        ("NATIVE_SELECTOR_CONSTRUCTORS", schema.native_selector_constructors),
    ):
        lines.append(f"{name}: Final[frozenset[PythonIdentity]] = frozenset(\n    {{\n")
        lines.extend(f"        PythonIdentity.{identity},\n" for identity in identities)
        lines.append("    }\n)\n\n")
    for group, identities in schema.identity_groups:
        lines.append(f"{group.upper()}_IDENTITIES: Final[IdentityMask] = (\n")
        lines.extend(
            f"    int(PythonIdentity.{identity}) |\n" for identity in identities
        )
        lines.append("    0\n)\n\n")
    lines.append("SOURCE_CALLABLE_IDENTITIES: Final[IdentityMask] = (\n")
    lines.extend(
        f"    int(PythonIdentity.{identity}) |\n"
        for identity in schema.source_callable_identities()
    )
    lines.append("    0\n)\n\n")

    mapping(
        "INTRINSIC_CALLABLE_IDENTITIES",
        "str",
        "PythonIdentity",
        [
            (repr(row.name), f"PythonIdentity.{row.identity}")
            for row in schema.intrinsic_callables
        ],
    )
    mapping(
        "COMPILER_INTRINSIC_CALLABLES",
        "str",
        "tuple[PythonIdentity, str]",
        [
            (repr(member), f"(PythonIdentity.{row.identity}, {row.name!r})")
            for row in schema.intrinsic_callables
            for member in row.compiler_from
        ],
    )
    mapping(
        "BUILTIN_RETURN_CAPTURES",
        "IdentityMask",
        "tuple[PythonIdentity, str]",
        [
            (
                f"int(PythonIdentity.{identity})",
                f"(PythonIdentity.{result}, {protocol!r})",
            )
            for identity, result, protocol, _producer in schema.builtin_return_captures
        ],
    )
    mapping(
        "INTRINSIC_RESULT_IDENTITIES",
        "PythonIdentity",
        "PythonIdentity",
        [
            (f"PythonIdentity.{row.identity}", f"PythonIdentity.{row.result_identity}")
            for row in schema.intrinsic_callables
            if row.result_identity is not None
        ],
    )
    lines.extend(
        (
            "class PythonIteratorPayloadKind(Enum):\n",
            *[f"    {item.name} = {item.value!r}\n" for item in IteratorPayloadShape],
            "\n\nclass PythonIteratorPayload(NamedTuple):\n",
            "    position: int | None\n",
            "    keyword: str | None\n",
            "    kind: PythonIteratorPayloadKind\n\n\n",
        )
    )
    iterator_payloads = [
        (row.result_identity, payload)
        for row in schema.intrinsic_callables
        if (payload := row.iterator_payload) is not None
    ]
    iterator_payloads.extend(
        (identity, payload) for _, _, identity, payload in schema.iterator_members
    )
    mapping(
        "NATIVE_ITERATOR_PAYLOADS",
        "PythonIdentity",
        "PythonIteratorPayload",
        [
            (
                f"PythonIdentity.{identity}",
                f"PythonIteratorPayload({payload.position!r}, {payload.keyword!r}, "
                f"PythonIteratorPayloadKind.{payload.shape.name})",
            )
            for identity, payload in iterator_payloads
        ],
    )
    mapping(
        "NATIVE_ITERATOR_MEMBERS",
        "tuple[PythonIdentity, str]",
        "PythonIdentity",
        [
            (f"(PythonIdentity.{owner}, {member!r})", f"PythonIdentity.{identity}")
            for owner, member, identity, _ in schema.iterator_members
        ],
    )
    mapping(
        "INTRINSIC_TARGET_PROPERTIES",
        "IdentityMask",
        "PythonTargetProperty",
        [
            (
                f"int(PythonIdentity.{row.identity})",
                f"PythonTargetProperty.{row.target_property}",
            )
            for row in schema.intrinsic_callables
            if row.target_property is not None
        ],
    )
    mapping(
        "INTRINSIC_NONE_WITHOUT_FEATURE",
        "IdentityMask",
        "str",
        [
            (f"int(PythonIdentity.{row.identity})", repr(row.none_without_feature))
            for row in schema.intrinsic_callables
            if row.none_without_feature is not None
        ],
    )
    mapping(
        "INTRINSIC_ATTRIBUTE_READS",
        "IdentityMask",
        "tuple[int, str]",
        [
            (f"int(PythonIdentity.{row.identity})", repr(row.attribute_read))
            for row in schema.intrinsic_callables
            if row.attribute_read is not None
        ],
    )
    mapping(
        "INTRINSIC_NAMESPACE_ENTRY_READS",
        "IdentityMask",
        "tuple[int, int, int]",
        [
            (f"int(PythonIdentity.{row.identity})", repr(row.namespace_entry_read))
            for row in schema.intrinsic_callables
            if row.namespace_entry_read is not None
        ],
    )
    mapping(
        "INTRINSIC_NATIVE_INITIALIZERS",
        "IdentityMask",
        "PythonNativeInitializer",
        [
            (
                f"int(PythonIdentity.{row.identity})",
                f"PythonNativeInitializer.{row.native_initializer}",
            )
            for row in schema.intrinsic_callables
            if row.native_initializer is not None
        ],
    )
    lines.append("INTRINSIC_RUNTIME_IMPORT_IDENTITIES: Final[IdentityMask] = (\n")
    lines.extend(
        f"    int(PythonIdentity.{row.identity}) |\n"
        for row in schema.intrinsic_callables
        if row.import_behavior is not None
    )
    lines.append("    0\n)\n\n")
    protocol_rows = tuple(
        row for row in schema.intrinsic_callables if row.import_behavior is not None
    )
    # Runtime callable argument defaults come from the same manifest as its
    # native/WASM binding. Unknown expansions retain the complete mask; a
    # concrete argument count can only reject an impossible canonical call.
    max_required = max((row.minimum_arguments for row in protocol_rows), default=0)
    lines.append(
        "INTRINSIC_RUNTIME_IMPORT_MIN_ARGUMENT_MASKS: Final[tuple[IdentityMask, ...]] = (\n"
    )
    for count in range(max_required + 1):
        names = [
            f"int(PythonIdentity.{row.identity})"
            for row in protocol_rows
            if row.minimum_arguments <= count
        ]
        if not names:
            lines.append("    0,\n")
        else:
            lines.append("    (\n")
            lines.extend(f"        {name} |\n" for name in names)
            lines.append("        0\n    ),\n")
    lines.append(")\n\n")
    for name, rows in (
        ("ALL_INTRINSIC_CALLABLE_IDENTITIES", schema.intrinsic_callables),
        (
            "INTRINSIC_ACQUISITION_IDENTITIES",
            tuple(row for row in schema.intrinsic_callables if row.acquisition),
        ),
        (
            "OPTIONAL_INTRINSIC_ACQUISITION_IDENTITIES",
            tuple(
                row
                for row in schema.intrinsic_callables
                if row.acquisition == "optional"
            ),
        ),
        *(
            (
                f"BUILTIN_{role.name}_IDENTITIES",
                tuple(row for row in schema.builtins if row.role is role),
            )
            for role in BuiltinRole
        ),
    ):
        lines.append(f"{name}: Final[IdentityMask] = (\n")
        lines.extend(f"    int(PythonIdentity.{row.identity}) |\n" for row in rows)
        lines.append("    0\n)\n\n")
    mapping(
        "BUILTIN_IDENTITIES",
        "str",
        "tuple[PythonIdentity, PythonMember]",
        [
            (
                repr(row.name),
                f"(PythonIdentity.{row.identity}, PythonMember.{row.guard})",
            )
            for row in schema.builtins
        ],
    )
    mapping(
        "BUILTIN_NAMES_BY_IDENTITY",
        "IdentityMask",
        "str",
        [
            (f"int(PythonIdentity.{row.identity})", repr(row.name))
            for row in schema.builtins
        ],
    )
    shape = [row for row in schema.builtins if row.shape]
    lines.append(
        f"BUILTIN_SHAPE_NAMES: Final[frozenset[str]] = frozenset({tuple(row.name for row in shape)!r})\n\n"
    )
    mapping(
        "BUILTIN_SHAPE_IDENTITIES",
        "str",
        "PythonIdentity",
        [(repr(row.name), f"PythonIdentity.{row.identity}") for row in shape],
    )
    mapping(
        "BUILTIN_SHAPE_NAMES_BY_IDENTITY",
        "IdentityMask",
        "str",
        [(f"int(PythonIdentity.{row.identity})", repr(row.name)) for row in shape],
    )
    mapping(
        "CANONICAL_IMPORT_IDENTITIES",
        "str",
        "PythonIdentity",
        [
            (repr(name), f"PythonIdentity.{identity}")
            for name, identity in schema.modules
        ],
    )
    builtin_owner = dict(schema.modules)["builtins"]
    acquisitions = [
        *schema.acquisitions,
        *(
            (builtin_owner, row.name, row.identity, row.guard)
            for row in schema.builtins
        ),
    ]
    mapping(
        "CANONICAL_FROM_IMPORT_IDENTITIES",
        "tuple[str, str]",
        "tuple[PythonIdentity, PythonMember]",
        [
            (repr((module, name)), f"(PythonIdentity.{identity}, PythonMember.{guard})")
            for owner, name, identity, guard in acquisitions
            for module, module_identity in schema.modules
            if owner == module_identity
        ],
    )
    declarations: dict[str, list[str]] = {}
    member_writes: dict[str, dict[str, set[str]]] = {}
    wildcard: dict[str, set[str]] = {}
    for owner, name, identity, guard in acquisitions:
        declarations.setdefault(name, []).append(
            f"(PythonIdentity.{owner}, PythonIdentity.{identity}, PythonMember.{guard})"
        )
        member_writes.setdefault(name, {}).setdefault(owner, set()).add(guard)
    for owner, name, guards in schema.writes:
        target = (
            wildcard.setdefault(owner, set())
            if name == "*"
            else member_writes.setdefault(name, {}).setdefault(owner, set())
        )
        target.update(guards)
    mapping(
        "CANONICAL_MEMBER_IDENTITIES",
        "str",
        "tuple[tuple[PythonIdentity, PythonIdentity, PythonMember], ...]",
        [
            (repr(name), "(" + ", ".join(rows) + ",)")
            for name, rows in declarations.items()
        ],
    )
    masks = {name: 1 << bit for name, bit in schema.member_bits}
    mapping(
        "CANONICAL_MEMBER_WRITES",
        "str",
        "tuple[tuple[PythonIdentity, MemberMask], ...]",
        [
            (
                repr(name),
                "("
                + ", ".join(
                    f"(PythonIdentity.{owner}, {sum(masks[guard] for guard in guards)})"
                    for owner, guards in owners.items()
                )
                + ",)",
            )
            for name, owners in member_writes.items()
        ],
    )
    lines.append(
        "CANONICAL_WILDCARD_WRITES: Final[tuple[tuple[PythonIdentity, MemberMask], ...]] = (\n"
    )
    lines.extend(
        f"    (PythonIdentity.{owner}, {sum(masks[guard] for guard in guards)}),\n"
        for owner, guards in wildcard.items()
    )
    lines.append(")\n\n")
    identity_masks = {name: 1 << bit for name, bit in schema.identity_bits}
    any_module = 0
    for identity in dict(schema.modules).values():
        any_module |= identity_masks[identity]
    lines.append(f"ANY_CANONICAL_MODULE_IDENTITY: Final[IdentityMask] = {any_module}\n")
    lines.append(
        "# The module attributes the import protocol reads on a done module.\n"
        f"TYPING_MODULE: Final[str] = {schema.typing_provider.module!r}\n"
        f"TYPE_PARAMETER_FACTORY: Final[str] = {schema.typing_provider.parameter!r}\n"
        f"TYPE_EVALUATORS: Final[str] = {schema.typing_provider.evaluators!r}\n"
        f"TYPE_ALIAS_FACTORY: Final[str] = {schema.typing_provider.alias!r}\n"
        f"TEMPLATE_MODULE: Final[str] = {schema.template_provider.module!r}\n"
        f"TEMPLATE_TYPE: Final[str] = {schema.template_provider.template!r}\n"
        f"INTERPOLATION_TYPE: Final[str] = {schema.template_provider.interpolation!r}\n"
        f"IMPORT_SPEC_ATTRIBUTES: Final[frozenset[str]] = frozenset({schema.import_spec_attributes!r})\n"
        f"IMPORT_SPEC_INITIALIZING: Final[str] = {schema.import_spec_initializing!r}\n"
        "\n\nclass IdentityWrite(StrEnum):\n"
    )
    lines.extend(
        f"    {variant.upper()} = {attribute!r}\n"
        for variant, attribute in schema.identity_writes
    )
    lines.append(
        "\n\nclass MappingWriteScope(StrEnum):\n"
        '    KEY = "key"\n'
        '    UPDATE = "update"\n'
        '    CONTENTS = "contents"\n\n\n'
        "# Known native descriptors and the scope of their direct writes.\n"
        "BUILTIN_METHODS_BY_KIND: Final[dict[str, dict[str, MappingWriteScope | None]]] = {\n"
    )
    for kind, methods in schema.builtin_methods:
        lines.append(f"    {kind!r}: {{\n")
        for name, effect in methods:
            scope = _WRITE_SCOPE.get(effect)
            value = "None" if scope is None else f"MappingWriteScope.{scope}"
            lines.append(f"        {name!r}: {value},\n")
        lines.append("    },\n")
    lines.append("}\n")
    return "".join(lines)


def _rust_words(mask: int, words: int) -> str:
    return ", ".join(
        f"0x{(mask >> (64 * index)) & (2**64 - 1):016x}" for index in range(words)
    )


def render_discovery_rust(schema: Schema) -> str:
    """The binding analysis's projection of the catalog (runtime/molt-discovery)."""
    identity_words = (max(bit for _, bit in schema.identity_bits) + 64) // 64
    member_words = (max(bit for _, bit in schema.member_bits) + 64) // 64
    lines = [
        "// @generated by tools/gen_python_identity_catalog.py from\n",
        "// src/molt/compiler_analysis/python_identity_catalog.toml. DO NOT EDIT.\n",
        "//! Closed compiler-only identities and members: the same authority as\n",
        "//! `python_identity_catalog_generated.py`.\n\n",
        "use molt_python_identity::{Bits, IdentityMask, MemberMask, PythonIdentity, PythonMember};\n\n",
    ]

    # Catalog symbols: the spellings every module table and every build
    # pre-seeds at the same ids (`crate::symbol`). The demand solve's member
    # protocols use the runtime registry's spellings. Code names the fixed
    # spellings by constant; a builtin is reached through `BUILTINS` by id.
    registry = load_runtime_names()
    named = list(schema.implicit_module_names)
    for role in ("Call", "Getattr", "Init", "Class", "Dict", "Module", "Qualname"):
        spelling = registry["Dunder" + role]
        if spelling not in named:
            named.append(spelling)
    spellings = list(named)
    builtins = {row.name: row for row in schema.builtins}
    spellings.extend(name for name in builtins if name not in spellings)

    def constant(spelling: str) -> str:
        return "DUNDER_" + spelling.strip("_").upper()

    def builtin(spelling: str) -> str:
        row = builtins.get(spelling)
        if row is None:
            return "    None,\n"
        return (
            f"    Some((PythonIdentity::{row.identity}, PythonMember::{row.guard})),\n"
        )

    lines.extend(
        [
            "/// Catalog symbols: the same id in every module table and every build.\n",
            "pub mod sym {\n",
            "use crate::symbol::Symbol;\n",
            "use molt_python_identity::{PythonIdentity, PythonMember};\n",
            "/// The number of catalog symbols (K): part of the compiler fingerprint.\n",
            f"pub const COUNT: usize = {len(spellings)};\n",
            *(
                f"pub const {constant(spelling)}: Symbol = Symbol::catalog({index});\n"
                for index, spelling in enumerate(named)
            ),
            "/// The spelling of each catalog symbol, by id.\n",
            "pub(crate) const SPELLINGS: [&str; COUNT] = [\n",
            *(f'    "{spelling}",\n' for spelling in spellings),
            "];\n",
            "/// The builtin each catalog symbol names, with the `builtins` member\n",
            "/// that guards it (`BUILTIN_IDENTITIES`), by id.\n",
            "pub(crate) const BUILTINS: [Option<(PythonIdentity, PythonMember)>; COUNT] = [\n",
            *(builtin(spelling) for spelling in spellings),
            "];\n",
            "/// The module slots every table holds without a source spelling.\n",
            f"pub const IMPLICIT_MODULE: [Symbol; {len(schema.implicit_module_names)}] = [\n",
            *(f"    {constant(name)},\n" for name in schema.implicit_module_names),
            "];\n}\n",
        ]
    )

    for enum, roles in (
        ("DictLookup", ("Get", "Pop", "Setdefault")),
        ("ContainerMethod", ("Split", "Update", "Join", "Startswith", "Endswith")),
    ):
        lines.extend(
            [
                "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\n",
                f"pub enum {enum} {{\n",
                *(f"    {role},\n" for role in roles),
                f"}}\nimpl {enum} {{\n",
                "pub fn from_source(name: &str) -> Option<Self> { match name {\n",
                *(f'    "{registry[role]}" => Some(Self::{role}),\n' for role in roles),
                "_ => None,\n} }\n}\n",
            ]
        )

    lines.append(
        "/// The member of a dict view that gives the dict again.\n"
        'pub const DICT_VIEW_MAPPING: &str = "mapping";\n'
    )

    # Match the bit order consumed by the runtime's active-frame guard.
    identities = {row.name: row.identity for row in schema.builtins}
    lines.append(
        "pub fn builtin_guard_mask(identity: PythonIdentity) -> Option<i64> {\n"
        "    match identity {\n"
    )
    for bit, name in enumerate(schema.guarded):
        lines.append(
            f"        PythonIdentity::{identities[name]} => Some(1 << {bit}),\n"
        )
    lines.append("        _ => None,\n    }\n}\n")

    # Use the same frame links as the runtime and the same callable identities
    # as the IR frame-introspection effect. Only the source reader sees text.
    operations = tomllib.loads(
        (ROOT / "runtime/molt-ir/src/tir/op_kinds.toml").read_text(encoding="utf-8")
    )
    lines.append(
        f'pub const FRAME_LOCALS: &str = "{registry["FLocals"]}";\n'
        "#[derive(Clone, Copy, PartialEq, Eq, Hash)]\n"
        "pub enum NamespaceSource { Link, Suspension, Factory, Callback, PrivateExecution }\n"
        "pub fn namespace_source(module: Option<&str>, member: &str) -> Option<NamespaceSource> {\n"
        "match (module, member) {\n"
    )
    for link in ("FBack", "TbFrame"):
        lines.append(f'(_, "{registry[link]}") => Some(NamespaceSource::Link),\n')
    for link in ("GiFrame", "CrFrame", "AgFrame"):
        lines.append(f'(_, "{registry[link]}") => Some(NamespaceSource::Suspension),\n')
    # Direct loader execution and qualified execution callables can run a
    # registry body with globals distinct from its ordinary import.
    lines.append(
        f'(_, "{registry["ExecModule"]}") => Some(NamespaceSource::PrivateExecution),\n'
    )
    by_module: dict[str, list[str]] = {}
    for row in operations["simpleir_runtime_qualified_callable"]:
        if "namespace_source" not in row:
            continue
        module, member = row["qualified"].rsplit(".", 1)
        role = row["namespace_source"]
        by_module.setdefault(module, []).append(member)
        lines.append(
            f'(None | Some("{module}"), "{member}") => Some(NamespaceSource::{role}),\n'
        )
    lines.append("_ => None,\n}\n}\n\n")
    lines.append(
        "pub fn namespace_members(module: &str) -> &'static [&'static str] {\n"
        "match module {\n"
    )
    for module, members in sorted(by_module.items()):
        lines.append(f'"{module}" => &{json.dumps(members)},\n')
    lines.append("_ => &[],\n}\n}\n\n")

    def phase_variant(phase: str) -> str:
        return "".join(part.capitalize() for part in phase.split("_"))

    lines.append(
        "/// `SourceDemandPhase`: why a source value's deferred code may run.\n"
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]\n"
        "pub enum DemandPhase {\n"
    )
    lines.extend(f"    {phase_variant(phase)},\n" for phase in schema.demand_phases)
    lines.append(
        "}\n\nimpl DemandPhase {\n"
        "    /// Every phase, in catalog order.\n"
        "    pub const ALL: &[DemandPhase] = &[\n"
    )
    lines.extend(
        f"        DemandPhase::{phase_variant(phase)},\n"
        for phase in schema.demand_phases
    )
    lines.append(
        "    ];\n\n    /// The Python literal.\n"
        "    pub fn name(self) -> &'static str {\n        match self {\n"
    )
    lines.extend(
        f'            Self::{phase_variant(phase)} => "{phase}",\n'
        for phase in schema.demand_phases
    )
    lines.append("        }\n    }\n}\n\n")
    lines.append(
        "/// `PythonElementProtocol`: how a source element is read.\n"
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]\n"
        "pub enum ElementProtocol {\n"
    )
    lines.extend(
        f"    {phase_variant(protocol)},\n" for protocol in schema.element_protocols
    )
    lines.append(
        "}\n\nimpl ElementProtocol {\n"
        "    /// The Python literal.\n"
        "    pub fn name(self) -> &'static str {\n        match self {\n"
    )
    lines.extend(
        f'            Self::{phase_variant(protocol)} => "{protocol}",\n'
        for protocol in schema.element_protocols
    )
    lines.append("        }\n    }\n}\n\n")
    lines.append(
        "/// What calling an exact builtin as a decorator retains the function in\n"
        "/// (`BUILTIN_RETURN_CAPTURES`): the wrapper's identity and how it is read.\n"
        "pub fn builtin_return_capture(identity: PythonIdentity) -> Option<(PythonIdentity, ElementProtocol)> {\n"
        "    Some(match identity {\n"
    )
    lines.extend(
        f"        PythonIdentity::{identity} => (PythonIdentity::{result}, ElementProtocol::{phase_variant(protocol)}),\n"
        for identity, result, protocol, _producer in schema.builtin_return_captures
    )
    lines.append("        _ => return None,\n    })\n}\n\n")
    lines.extend(
        [
            "pub const NO_IDENTITIES: IdentityMask = IdentityMask::EMPTY;\n",
            "pub const OTHER_IDENTITY: IdentityMask = PythonIdentity::OTHER.mask();\n",
            "pub const UNBOUND_IDENTITY: IdentityMask = PythonIdentity::UNBOUND.mask();\n",
            "pub const UNKNOWN_IDENTITY: IdentityMask = OTHER_IDENTITY.union(UNBOUND_IDENTITY);\n",
            "pub const SENTINEL_IDENTITIES: IdentityMask = UNKNOWN_IDENTITY;\n",
            "pub const NO_INVALID_MEMBERS: MemberMask = MemberMask::EMPTY;\n",
        ]
    )
    # The same role fixes both the module registry slot and its member.
    typing = schema.typing_provider
    template = schema.template_provider
    lines.append(
        f'pub const TYPING_MODULE: &str = "{typing.module}";\n'
        f'pub const TEMPLATE_MODULE: &str = "{template.module}";\n'
        f'pub const TYPE_PARAMETERS: &str = "{registry["DunderTypeParams"]}";\n'
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\n"
        "pub enum SyntaxMember { Parameter, Evaluators, Alias, Generic, Unpack, Template, Interpolation }\n"
        "impl SyntaxMember { pub const fn binding(self) -> (&'static str, &'static str) { match self {\n"
        f'Self::Parameter => (TYPING_MODULE, "{typing.parameter}"),\n'
        f'Self::Evaluators => (TYPING_MODULE, "{typing.evaluators}"),\n'
        f'Self::Alias => (TYPING_MODULE, "{typing.alias}"),\n'
        f'Self::Unpack => (TYPING_MODULE, "{typing.unpack}"),\n'
        f'Self::Generic => (TYPING_MODULE, "{registry["Generic"]}"),\n'
        f'Self::Template => (TEMPLATE_MODULE, "{template.template}"),\n'
        f'Self::Interpolation => (TEMPLATE_MODULE, "{template.interpolation}"),\n'
        "} } }\n"
    )
    spec = schema.import_spec_attributes
    lines.append(
        "\n/// The module attributes the import protocol reads on a done module.\n"
        f"pub const IMPORT_SPEC_ATTRIBUTES: [&str; {len(spec)}] = ["
        + ", ".join(f'"{name}"' for name in spec)
        + "];\n\n"
    )
    lines.append(
        f'pub const IMPORT_SPEC_INITIALIZING: &str = "{schema.import_spec_initializing}";\n\n'
    )
    variants = [
        ("".join(part.title() for part in variant.split("_")), attribute)
        for variant, attribute in schema.identity_writes
    ]
    lines.append(
        "/// An attribute whose write changes an instance's type or a closure\n"
        "/// cell's contents (`identity_write`).\n"
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]\n"
        "pub enum IdentityWrite {\n"
        + "".join(f"    {name},\n" for name, _ in variants)
        + "}\n\n"
        "impl IdentityWrite {\n"
        f"    pub const ALL: [Self; {len(variants)}] = ["
        + ", ".join(f"Self::{name}" for name, _ in variants)
        + "];\n\n"
        "    /// The attribute's spelling, for matching source names.\n"
        "    pub const fn attribute(self) -> &'static str {\n"
        "        match self {\n"
        + "".join(
            f'            Self::{name} => "{attribute}",\n'
            for name, attribute in variants
        )
        + "        }\n    }\n}\n\n"
    )
    lines.append(
        "/// An exact builtin container kind with catalogued native descriptors.\n"
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]\n"
        "pub enum BuiltinContainer {\n"
    )
    lines.extend(
        f"    {_BUILTIN_METHOD_KINDS[kind]},\n" for kind, _ in schema.builtin_methods
    )
    lines.append("}\n\n")
    lines.append(
        "/// Which entries a receiver write may change.\n"
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]\n"
        "pub enum MappingWriteScope { Key, Update, Contents }\n\n"
        "/// What a native descriptor does to its receiver.\n"
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]\n"
        "pub enum BuiltinMethodEffect {\n"
        "    /// Reads the receiver.\n"
        "    Observes,\n"
        "    /// Changes the receiver directly.\n"
        "    Writes(MappingWriteScope),\n"
        "    /// Returns the receiver's members, so a bound writer can escape.\n"
        "    Binds,\n"
        "}\n\n"
        "/// The effect of the catalogued native descriptor `method` of `kind`\n"
        "/// (`builtin_method_effect`); `None` when it is not catalogued.\n"
        "pub fn builtin_method_effect(\n"
        "    kind: BuiltinContainer,\n"
        "    method: &str,\n"
        ") -> Option<BuiltinMethodEffect> {\n"
        "    Some(match (kind, method) {\n"
    )
    effect_variants = {
        MethodEffect.OBSERVES: "Observes",
        **{
            effect: f"Writes(MappingWriteScope::{scope.title()})"
            for effect, scope in _WRITE_SCOPE.items()
        },
        MethodEffect.BINDS: "Binds",
    }
    for kind, methods in schema.builtin_methods:
        variant = _BUILTIN_METHOD_KINDS[kind]
        for effect in MethodEffect:
            names = [name for name, value in methods if value is effect]
            if names:
                pattern = " | ".join(f'"{name}"' for name in names)
                lines.append(
                    f"        (BuiltinContainer::{variant}, {pattern}) => "
                    f"BuiltinMethodEffect::{effect_variants[effect]},\n"
                )
    lines.append("        _ => return None,\n    })\n}\n")
    lines.append(
        "\n/// The identity an import of a standard module yields when the import\n"
        "/// system is canonical (`CANONICAL_IMPORT_IDENTITIES`).\n"
        "pub fn canonical_import_identity(module: &str) -> Option<PythonIdentity> {\n"
        "    Some(match module {\n"
    )
    lines.extend(
        f'        "{name}" => PythonIdentity::{identity},\n'
        for name, identity in schema.modules
    )
    lines.append("        _ => return None,\n    })\n}\n")
    lines.append(
        "\n/// The modules `canonical_import_identity` answers, sorted.\n"
        "pub const CANONICAL_IMPORT_MODULES: &[&str] = &["
        + ", ".join(f'"{name}"' for name in sorted(name for name, _ in schema.modules))
        + "];\n"
    )
    builtin_owner = dict(schema.modules)["builtins"]
    lines.append(
        f'pub const BUILTINS_MODULE_NAME: &str = "{next(name for name, owner in schema.modules if owner == builtin_owner)}";\n'
    )
    acquisitions = [
        *schema.acquisitions,
        *(
            (builtin_owner, row.name, row.identity, row.guard)
            for row in schema.builtins
        ),
    ]
    by_member: dict[str, list[tuple[str, str, str]]] = {}
    for owner, name, identity, guard in acquisitions:
        by_member.setdefault(name, []).append((owner, identity, guard))
    lines.append(
        "\n/// The canonical values a member read can select, as (owner, value,\n"
        "/// guard) rows (`CANONICAL_MEMBER_IDENTITIES`): a row applies when the\n"
        "/// receiver may be its owner.\n"
        "pub fn canonical_member_identities(\n"
        "    member: &str,\n"
        ") -> &'static [(PythonIdentity, PythonIdentity, PythonMember)] {\n"
        "    match member {\n"
    )
    for name in sorted(by_member):
        rows = ", ".join(
            f"(PythonIdentity::{owner}, PythonIdentity::{identity}, PythonMember::{guard})"
            for owner, identity, guard in by_member[name]
        )
        lines.append(f'        "{name}" => &[{rows}],\n')
    lines.append("        _ => &[],\n    }\n}\n")
    # The guards a write of each named member may invalidate, per owner
    # (`CANONICAL_MEMBER_WRITES`): every acquisition's guard and every
    # declared write's guards.
    write_guards: dict[str, dict[str, list[str]]] = {}
    for owner, name, _identity, guard in acquisitions:
        write_guards.setdefault(name, {}).setdefault(owner, []).append(guard)
    wildcard_guards: dict[str, list[str]] = {}
    for owner, name, guards in schema.writes:
        if name == "*":
            wildcard_guards.setdefault(owner, []).extend(guards)
        else:
            write_guards.setdefault(name, {}).setdefault(owner, []).extend(guards)
    lines.append(
        "\n/// The members a write of each named member may change, per owner\n"
        "/// (`CANONICAL_MEMBER_WRITES`).\n"
        "pub fn canonical_member_writes(member: &str) -> &'static [(PythonIdentity, &'static [PythonMember])] {\n"
        "    match member {\n"
    )
    for name in sorted(write_guards):
        rows = ", ".join(
            f"(PythonIdentity::{owner}, &["
            + ", ".join(f"PythonMember::{guard}" for guard in dict.fromkeys(guards))
            + "])"
            for owner, guards in write_guards[name].items()
        )
        lines.append(f'        "{name}" => &[{rows}],\n')
    lines.append("        _ => &[],\n    }\n}\n")
    lines.append(
        "\n/// The members a write of any name may change, per owner\n"
        "/// (`CANONICAL_WILDCARD_WRITES`).\n"
        "pub const CANONICAL_WILDCARD_WRITES: &[(PythonIdentity, &[PythonMember])] = &[\n"
    )
    lines.extend(
        f"    (PythonIdentity::{owner}, &["
        + ", ".join(f"PythonMember::{guard}" for guard in dict.fromkeys(guards))
        + "]),\n"
        for owner, guards in wildcard_guards.items()
    )
    lines.append("];\n")
    # The members a write of an unknown name may change, per owner
    # (`CANONICAL_OWNER_WRITES`): every named write's guards and every
    # wildcard guard that owner declares.
    member_bit = dict(schema.member_bits)
    owner_guards: dict[str, int] = {}
    for owners in write_guards.values():
        for owner, guards in owners.items():
            for guard in guards:
                owner_guards[owner] = (
                    owner_guards.get(owner, 0) | 1 << member_bit[guard]
                )
    for owner, guards in wildcard_guards.items():
        for guard in guards:
            owner_guards[owner] = owner_guards.get(owner, 0) | 1 << member_bit[guard]
    lines.append(
        "\n/// The members a write of an unknown name may change, per owner\n"
        "/// (`CANONICAL_OWNER_WRITES`).\n"
        "pub const CANONICAL_OWNER_WRITES: &[(PythonIdentity, MemberMask)] = &[\n"
    )
    lines.extend(
        f"    (PythonIdentity::{owner}, Bits([{_rust_words(mask, member_words)}])),\n"
        for owner, mask in sorted(owner_guards.items())
    )
    lines.append("];\n")
    identity_bit = dict(schema.identity_bits)
    any_module = 0
    for _, identity in schema.modules:
        any_module |= 1 << identity_bit[identity]
    lines.append(
        "\n/// Every canonical module (`ANY_CANONICAL_MODULE_IDENTITY`).\n"
        f"pub const ANY_CANONICAL_MODULE_IDENTITY: IdentityMask = Bits([{_rust_words(any_module, identity_words)}]);\n"
    )
    lines.append(
        "\n/// The callable `require_intrinsic(NAME)` returns\n"
        "/// (`INTRINSIC_CALLABLE_IDENTITIES`).\n"
        "pub fn intrinsic_callable_identity(name: &str) -> Option<PythonIdentity> {\n"
        "    Some(match name {\n"
    )
    lines.extend(
        f'        "{row.name}" => PythonIdentity::{row.identity},\n'
        for row in schema.intrinsic_callables
    )
    lines.append("        _ => return None,\n    })\n}\n")
    for name, rows in (
        ("ALL_INTRINSIC_CALLABLE_IDENTITIES", schema.intrinsic_callables),
        (
            "FEATURE_DEPENDENT_NONE_INTRINSICS",
            tuple(
                row
                for row in schema.intrinsic_callables
                if row.none_without_feature is not None
            ),
        ),
        (
            "INTRINSIC_ACQUISITION_IDENTITIES",
            tuple(row for row in schema.intrinsic_callables if row.acquisition),
        ),
        (
            "OPTIONAL_INTRINSIC_ACQUISITION_IDENTITIES",
            tuple(
                row
                for row in schema.intrinsic_callables
                if row.acquisition == "optional"
            ),
        ),
        *(
            (
                f"BUILTIN_{role.name}_IDENTITIES",
                tuple(row for row in schema.builtins if row.role is role),
            )
            for role in BuiltinRole
        ),
    ):
        mask = 0
        for row in rows:
            mask |= 1 << dict(schema.identity_bits)[row.identity]
        lines.append(
            f"\npub const {name}: IdentityMask = Bits([{_rust_words(mask, identity_words)}]);\n"
        )
    lines.append(
        "\n/// The operator selector constructors (`NATIVE_SELECTOR_CONSTRUCTORS`).\n"
        "pub const NATIVE_SELECTOR_CONSTRUCTORS: IdentityMask = "
        f"Bits([{_rust_words(schema.identity_group_mask(schema.native_selector_constructors), identity_words)}]);\n"
    )
    for group, identities in schema.identity_groups:
        lines.append(
            f"\n/// The `{group}` identity group (`{group.upper()}_IDENTITIES`).\n"
            f"pub const {group.upper()}_IDENTITIES: IdentityMask = "
            f"Bits([{_rust_words(schema.identity_group_mask(identities), identity_words)}]);\n"
        )
    source_callable_mask = 0
    for identity in schema.source_callable_identities():
        source_callable_mask |= 1 << dict(schema.identity_bits)[identity]
    lines.append(
        "\n/// The callables whose call values a source scan follows by call site\n"
        "/// (`SOURCE_CALLABLE_IDENTITIES`).\n"
        "pub const SOURCE_CALLABLE_IDENTITIES: IdentityMask = "
        f"Bits([{_rust_words(source_callable_mask, identity_words)}]);\n"
    )
    shape_rows = sorted(
        (row for row in schema.builtins if row.shape), key=lambda row: row.name
    )
    lines.append(
        "\n/// An exact builtin whose call has a catalogued result shape\n"
        "/// (`BUILTIN_SHAPE_IDENTITIES`).\n"
        "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]\n"
        "pub enum BuiltinShape {\n"
    )
    lines.extend(f"    {row.name.capitalize()},\n" for row in shape_rows)
    lines.append("}\n\n")
    lines.append(
        "/// The shape builtin an exact identity is, if any.\n"
        "pub fn builtin_shape(identity: PythonIdentity) -> Option<BuiltinShape> {\n"
        "    Some(match identity {\n"
    )
    lines.extend(
        f"        PythonIdentity::{row.identity} => BuiltinShape::{row.name.capitalize()},\n"
        for row in shape_rows
    )
    lines.append("        _ => return None,\n    })\n}\n")
    lines.append(
        "\n/// A target fact a compiler intrinsic reports (`PythonTargetProperty`).\n"
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\n"
        "pub enum TargetProperty {\n    SysPlatform,\n    OsName,\n    SysVersionInfo,\n}\n\n"
        "/// The target fact an exact intrinsic callable returns\n"
        "/// (`INTRINSIC_TARGET_PROPERTIES`).\n"
        "pub fn intrinsic_target_property(identity: PythonIdentity) -> Option<TargetProperty> {\n"
        "    Some(match identity {\n"
    )
    variants = {
        "SYS_PLATFORM": "SysPlatform",
        "OS_NAME": "OsName",
        "SYS_VERSION_INFO": "SysVersionInfo",
    }
    lines.extend(
        f"        PythonIdentity::{row.identity} => TargetProperty::{variants[row.target_property]},\n"
        for row in schema.intrinsic_callables
        if row.target_property is not None
    )
    lines.append("        _ => return None,\n    })\n}\n")
    lines.append(
        "\n/// The member an exact intrinsic callable reads from one argument, as\n"
        "/// `(argument, member)` (`INTRINSIC_ATTRIBUTE_READS`).\n"
        "pub fn intrinsic_attribute_read(identity: PythonIdentity) -> Option<(usize, &'static str)> {\n"
        "    Some(match identity {\n"
    )
    lines.extend(
        f"        PythonIdentity::{row.identity} => "
        f"({row.attribute_read[0]}, {json.dumps(row.attribute_read[1])}),\n"
        for row in schema.intrinsic_callables
        if row.attribute_read is not None
    )
    lines.append("        _ => return None,\n    })\n}\n")
    lines.append(
        "\n/// The owner, name and missing-value arguments of an exact intrinsic\n"
        "/// callable that reads one namespace entry (`INTRINSIC_NAMESPACE_ENTRY_READS`).\n"
        "pub fn intrinsic_namespace_entry_read(\n"
        "    identity: PythonIdentity,\n"
        ") -> Option<(usize, usize, usize)> {\n"
        "    Some(match identity {\n"
    )
    lines.extend(
        f"        PythonIdentity::{row.identity} => {tuple(row.namespace_entry_read)},\n"
        for row in schema.intrinsic_callables
        if row.namespace_entry_read is not None
    )
    lines.append("        _ => return None,\n    })\n}\n")
    readers = [row for row in schema.intrinsic_callables if row.class_value_read]
    lines.append(
        "\n/// The exact intrinsic callables that take a class and read one attribute on\n"
        "/// each value of its namespace, with that attribute. They call and keep none.\n"
        f"pub const CLASS_VALUE_READERS: [(PythonIdentity, &str); {len(readers)}] = [\n"
    )
    lines.extend(
        f"    (PythonIdentity::{row.identity}, {json.dumps(row.class_value_read)}),\n"
        for row in readers
    )
    lines.append("];\n")
    checks = [row for row in schema.intrinsic_callables if row.subclass_check]
    lines.append(
        "\n/// The exact intrinsic callables that run the subclass protocol of their two\n"
        "/// class arguments, and whether they return the second one.\n"
        f"pub const SUBCLASS_CHECKS: [(PythonIdentity, bool); {len(checks)}] = [\n"
    )
    lines.extend(
        f"    (PythonIdentity::{row.identity}, "
        f"{str(row.subclass_check == 'SUBCLASS').lower()}),\n"
        for row in checks
    )
    lines.append("];\n")
    lines.append(
        "\n/// What an import callable does with its request (`PythonImportBehavior`).\n"
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub enum ImportBehavior {\n"
    )
    lines.extend(
        f"    {name.capitalize()},\n" for name, _value in schema.import_behaviors
    )
    lines.append(
        "}\n\n/// The request part an import callable parameter carries\n"
        "/// (`PythonImportArgumentRole`).\n"
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub enum ImportArgumentRole {\n"
    )
    lines.extend(
        f"    {name.capitalize()},\n" for name, _value in schema.import_argument_roles
    )
    lines.append(
        "}\n\n/// One import callable's signature (`PythonImportCallable`).\n"
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub struct ImportCallable {\n"
        "    pub behavior: ImportBehavior,\n"
        "    pub parameter_names: &'static [&'static str],\n"
        "    pub argument_roles: &'static [ImportArgumentRole],\n"
        "    pub minimum_arguments: usize,\n"
        "    pub positional_only: bool,\n}\n\n"
        "/// The import callable an exact identity is (`IMPORT_CALLABLES`).\n"
        "pub fn import_callable(identity: PythonIdentity) -> Option<ImportCallable> {\n"
        "    Some(match identity {\n"
    )
    for row in schema.import_callables:
        names = ", ".join(f'"{name}"' for name in row.parameter_names)
        roles = ", ".join(
            f"ImportArgumentRole::{role.capitalize()}" for role in row.argument_roles
        )
        lines.append(
            f"        PythonIdentity::{row.identity} => ImportCallable {{\n"
            f"            behavior: ImportBehavior::{row.behavior.capitalize()},\n"
            f"            parameter_names: &[{names}],\n"
            f"            argument_roles: &[{roles}],\n"
            f"            minimum_arguments: {row.minimum_arguments},\n"
            f"            positional_only: {'true' if row.target is None else 'false'},\n"
            "        },\n"
        )
    lines.append("        _ => return None,\n    })\n}\n")
    lines.append(
        "\n/// Every import callable identity, in catalog order (`IMPORT_CALLABLES`).\n"
        "pub const IMPORT_CALLABLE_IDENTITIES: &[PythonIdentity] = &[\n"
    )
    lines.extend(
        f"    PythonIdentity::{row.identity},\n" for row in schema.import_callables
    )
    lines.append("];\n")
    lines.append(
        "\n#[derive(Clone, Copy, Debug, PartialEq, Eq)]\n"
        "pub struct CompilerIntrinsic {\n"
        "    pub identity: PythonIdentity,\n"
        "    pub symbol: &'static str,\n"
        "}\n"
        "\n/// The callable a `from _intrinsics import NAME` binds\n"
        "/// (`COMPILER_INTRINSIC_CALLABLES`).\n"
        "pub fn compiler_intrinsic_callable(name: &str) -> Option<CompilerIntrinsic> {\n"
        "    Some(match name {\n"
    )
    lines.extend(
        f'        "{member}" => CompilerIntrinsic {{ identity: PythonIdentity::{row.identity}, symbol: "{row.name}" }},\n'
        for row in schema.intrinsic_callables
        for member in row.compiler_from
    )
    lines.append("        _ => return None,\n    })\n}\n")
    return "".join(lines)


def render_identity_rust(schema: Schema) -> str:
    """The identity and member vocabularies (runtime/molt-python-identity).

    A leaf crate, so the IR and the binding analysis name one typed identity.
    """
    identity_words = (max(bit for _, bit in schema.identity_bits) + 64) // 64
    member_words = (max(bit for _, bit in schema.member_bits) + 64) // 64
    lines = [
        "// @generated by tools/gen_python_identity_catalog.py from\n",
        "// src/molt/compiler_analysis/python_identity_catalog.toml. DO NOT EDIT.\n",
        "//! Closed compiler-only identities and members: the same authority as\n",
        "//! `python_identity_catalog_generated.py`.\n\n",
        "use crate::mask::Bits;\n\n",
        f"/// A set of `PythonIdentity` bits.\npub type IdentityMask = Bits<{identity_words}>;\n",
        f"/// A set of `PythonMember` bits.\npub type MemberMask = Bits<{member_words}>;\n\n",
    ]
    for name, mask, rows in (
        ("PythonIdentity", "IdentityMask", schema.identity_bits),
        ("PythonMember", "MemberMask", schema.member_bits),
    ):
        lines.append(
            "#[allow(non_camel_case_types, clippy::upper_case_acronyms)]\n"
            "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]\n"
            f"#[repr(u16)]\npub enum {name} {{\n"
        )
        lines.extend(f"    {member} = {bit},\n" for member, bit in rows)
        lines.append("}\n\n")
        lines.append(f"impl {name} {{\n")
        lines.append(f"    pub const ALL: [Self; {len(rows)}] = [\n")
        lines.extend(f"        Self::{member},\n" for member, _ in rows)
        lines.append("    ];\n\n")
        lines.append(
            f"    /// The single-bit mask.\n    pub const fn mask(self) -> {mask} {{\n"
        )
        lines.append(f"        {mask}::bit(self as u16)\n    }}\n\n")
        lines.append(
            "    /// The catalog spelling.\n    pub const fn name(self) -> &'static str {\n"
        )
        lines.append("        match self {\n")
        lines.extend(
            f'            Self::{member} => "{member}",\n' for member, _ in rows
        )
        lines.append("        }\n    }\n}\n\n")
    lines.append(
        "/// The builtin a module-level name reads when no binding shadows it,\n"
        "/// with the `builtins` member that guards it (`BUILTIN_IDENTITIES`).\n"
        "pub fn builtin_identity(name: &str) -> Option<(PythonIdentity, PythonMember)> {\n"
        "    Some(match name {\n"
    )
    lines.extend(
        f'        "{row.name}" => (PythonIdentity::{row.identity}, PythonMember::{row.guard}),\n'
        for row in schema.builtins
    )
    lines.append("        _ => return None,\n    })\n}\n")
    return "".join(lines).rstrip("\n") + "\n"


def render_all(schema: Schema) -> dict[Path, str]:
    outputs = {
        OUT_PYTHON: render_python(schema),
        OUT_IDENTITY: rustfmt_source(
            render_identity_rust(schema), label="identity vocabulary Rust"
        ),
        OUT_DISCOVERY: rustfmt_source(
            render_discovery_rust(schema), label="identity catalog Rust"
        ),
    }
    for name, fields in schema.native_initializers:
        lines = [
            "// @generated by tools/gen_python_identity_catalog.py. DO NOT EDIT.\n",
            "#[repr(usize)]\n#[derive(Clone, Copy)]\npub(super) enum InitSpecField {\n",
        ]
        lines.extend(
            f"    {''.join(part.title() for part in field.split('_'))} = {index},\n"
            for index, field in enumerate(fields)
        )
        lines.append("}\n")
        lines.append(f"pub(super) const INIT_SPEC_FIELDS: usize = {len(fields)};\n")
        outputs[OUT_INIT_SPEC] = rustfmt_source(
            "".join(lines), label="initializer spec Rust"
        )
    return outputs


def generated_outputs() -> dict[Path, str]:
    return render_all(load_schema())


def main(argv: list[str] | None = None) -> int:
    return generator_main(generated_outputs, argv, description=__doc__)


if __name__ == "__main__":
    raise SystemExit(main())
