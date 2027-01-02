"""Read the single declaration of public native Python object identities."""

from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
import math
from pathlib import Path
import re
import tomllib
from typing import Literal, overload


class PublicObjectKind(Enum):
    FUNCTION = "function"
    BUILTIN_FUNCTION_OR_METHOD = "builtin_function_or_method"
    TYPE = "type"


class PublicObjectProducer(Enum):
    INTRINSIC = "intrinsic"
    COMPILED = "compiled"


@dataclass(frozen=True)
class PublicSignature:
    posonly: tuple[str, ...]
    positional: tuple[str, ...]
    defaults: tuple[str, ...]
    kwonly: tuple[str, ...]
    kwdefaults: tuple[str, ...]
    vararg: str | None
    varkw: str | None

    @property
    def arity(self) -> int:
        return (
            len(self.posonly)
            + len(self.positional)
            + len(self.kwonly)
            + (self.vararg is not None)
            + (self.varkw is not None)
        )


@dataclass(frozen=True)
class PublicConstructor(PublicSignature):
    callback: str


@overload
def _signature(row: dict, *, constructor: Literal[True]) -> PublicConstructor: ...


@overload
def _signature(
    row: dict, *, constructor: Literal[False] = False
) -> PublicSignature: ...


def _signature(row: dict, *, constructor: bool = False) -> PublicSignature:
    if not isinstance(row, dict):
        raise ValueError("native signature requires a table")
    fields = {
        "callback",
        "posonly",
        "positional",
        "defaults",
        "kwonly",
        "kwdefaults",
        "vararg",
        "varkw",
    }
    if (
        set(row) - fields
        or (not constructor and "callback" in row)
        or (
            constructor
            and (
                not isinstance(row.get("callback"), str)
                or not row["callback"].isascii()
                or not row["callback"].isidentifier()
            )
        )
    ):
        raise ValueError("invalid public constructor declaration")
    for field in ("posonly", "positional", "kwonly"):
        if not isinstance(row.get(field, []), list) or any(
            not isinstance(name, str) or not name.isascii() or not name.isidentifier()
            for name in row.get(field, [])
        ):
            raise ValueError(f"invalid constructor {field}")
    for field in ("vararg", "varkw"):
        if field in row and (
            not isinstance(row[field], str)
            or not row[field].isascii()
            or not row[field].isidentifier()
        ):
            raise ValueError(f"invalid constructor {field}")
    for field in ("defaults", "kwdefaults"):
        if not isinstance(row.get(field, []), list) or any(
            not isinstance(value, str)
            or (
                value not in ("None", "True", "False", "Missing")
                and re.fullmatch(r"-?[0-9]+", value) is None
                and re.fullmatch(r"-?(?:[0-9]+\.[0-9]+|[0-9]+[eE][+-]?[0-9]+)", value)
                is None
            )
            for value in row.get(field, [])
        ):
            raise ValueError(f"invalid constructor {field}")
        if any(
            value not in ("None", "True", "False", "Missing")
            and re.fullmatch(r"-?[0-9]+", value) is None
            and not math.isfinite(float(value))
            for value in row.get(field, [])
        ):
            raise ValueError(f"non-finite native signature {field}")
    values = (
        tuple(row.get("posonly", [])),
        tuple(row.get("positional", [])),
        tuple(row.get("defaults", [])),
        tuple(row.get("kwonly", [])),
        tuple(row.get("kwdefaults", [])),
        row.get("vararg"),
        row.get("varkw"),
    )
    result = (
        PublicConstructor(*values, row["callback"])
        if constructor
        else PublicSignature(*values)
    )
    names = [
        *result.posonly,
        *result.positional,
        *result.kwonly,
        *([result.vararg] if result.vararg else []),
        *([result.varkw] if result.varkw else []),
    ]
    if (
        len(names) != len(set(names))
        or len(result.defaults) > len(result.posonly) + len(result.positional)
        or len(result.kwonly) != len(result.kwdefaults)
        or (constructor and (not result.posonly or result.posonly[0] != "cls"))
    ):
        raise ValueError("invalid constructor binding shape")
    return result


@dataclass(frozen=True)
class PinnedClass:
    """The pinned stdlib class statement that binds a runtime-owned class.

    ``native`` maps each member that the runtime supplies to the differential
    that compares it with CPython. The class statement stores every other
    member. The member receipt is captured from the source, never typed here.
    """

    module: str
    native: dict[str, str]


@dataclass(frozen=True)
class PublicObjectIdentity:
    kind: PublicObjectKind
    name: str
    qualname: str
    module: str
    bindings: tuple[str, ...]
    signature: str | None = None
    arguments: str | None = None
    class_factory: str | None = None
    instance_shape: str | None = None
    constructor: PublicConstructor | None = None
    constructor_312: PublicConstructor | None = None
    call: PublicSignature | None = None
    call_before_314: PublicSignature | None = None
    publisher: str | None = None
    producer: PublicObjectProducer = PublicObjectProducer.INTRINSIC
    min_python_minor: int = 12
    max_python_minor: int = 15
    module_315: str | None = None
    publisher_315: str | None = None
    pinned_class: PinnedClass | None = None

    def available(self, minor: int) -> bool:
        return self.min_python_minor <= minor <= self.max_python_minor

    @property
    def publication_bindings(self) -> tuple[str, ...]:
        if self.publisher_315 is not None:
            return (*self.bindings, self.publisher_315)
        return self.bindings


DECLARATIONS = (
    Path(__file__).resolve().parents[1]
    / "runtime/molt-runtime/src/intrinsics/public_objects.toml"
)


def public_object_id(runtime: str) -> str:
    return "".join(word.title() for word in runtime.removeprefix("molt_").split("_"))


def load_builtin_type_names(path: Path = DECLARATIONS) -> dict[str, str]:
    """Runtime class field to the `tp_name` of its pinned C type."""
    with path.open("rb") as source:
        names = tomllib.load(source)["builtin_type"]
    if len(set(names.values())) != len(names) or not all(
        field.isidentifier() and isinstance(name, str) for field, name in names.items()
    ):
        raise ValueError("builtin_type maps each class field to one C type name")
    return names


DIFFERENTIALS = Path(__file__).resolve().parents[1] / "tests/differential"


def _pinned_class(runtime: str, row: dict[str, object]) -> PinnedClass | None:
    if "pinned_class" not in row:
        return None
    record = row["pinned_class"]
    if not isinstance(record, dict) or set(record) != {"module", "native"}:
        raise ValueError(f"{runtime}: pinned class requires its module and members")
    module, native = record["module"], record["native"]
    if (
        row["kind"] != "type"
        or not row.get("class_factory")
        or "." in row["qualname"]
        or row["bindings"] != [f"{module}.{row['qualname']}"]
    ):
        raise ValueError(
            f"{runtime}: a pinned class is one top-level native type bound by its "
            "own class statement"
        )
    if not isinstance(native, dict):
        raise ValueError(f"{runtime}: pinned class needs its table of native members")
    for member, evidence in native.items():
        path = DIFFERENTIALS / str(evidence)
        if not path.is_file() or member not in path.read_text(encoding="utf-8"):
            raise ValueError(
                f"{runtime}: native member {member!r} needs a differential that "
                f"reads it, got {evidence!r}"
            )
    return PinnedClass(module, native)


def load_public_objects(path: Path = DECLARATIONS) -> dict[str, PublicObjectIdentity]:
    with path.open("rb") as source:
        document = tomllib.load(source)
    if set(document) != {"object", "builtin_type"}:
        raise ValueError(
            "public objects declaration requires the object and builtin_type tables"
        )
    identities = {}
    # Each binding maps to the Python minors that a declaration gives it.
    bindings: dict[str, set[int]] = {}
    for runtime, row in document["object"].items():
        required = {"kind", "name", "qualname", "module", "bindings"}
        if not required <= set(row) or set(row) - required - {
            "signature",
            "arguments",
            "class_factory",
            "instance_shape",
            "constructor",
            "constructor_312",
            "call",
            "call_before_314",
            "publisher",
            "producer",
            "min_python_minor",
            "max_python_minor",
            "module_315",
            "publisher_315",
            "pinned_class",
        }:
            raise ValueError(f"{runtime}: incomplete or unknown public identity field")
        if not runtime.isidentifier() or not runtime.startswith("molt_"):
            raise ValueError(f"{runtime}: invalid runtime declaration")
        for field in ("name", "qualname", "module"):
            value = row[field]
            if (
                not isinstance(value, str)
                or not value.isascii()
                or not all(part.isidentifier() for part in value.split("."))
            ):
                raise ValueError(f"{runtime}: invalid {field}")
        if "." in row["name"]:
            raise ValueError(f"{runtime}: name must be unqualified")
        if not isinstance(row["bindings"], list) or not row["bindings"]:
            raise ValueError(f"{runtime}: public object needs a publication site")
        min_minor = row.get("min_python_minor", 12)
        max_minor = row.get("max_python_minor", 15)
        if (
            type(min_minor) is not int
            or type(max_minor) is not int
            or not 12 <= min_minor <= max_minor <= 15
        ):
            raise ValueError(f"{runtime}: invalid Python minor range")
        minors = set(range(min_minor, max_minor + 1))
        for binding in row["bindings"]:
            if not isinstance(binding, str) or not all(
                part.isidentifier() for part in binding.split(".")
            ):
                raise ValueError(f"{runtime}: invalid public binding")
            if minors & bindings.setdefault(binding, set()):
                raise ValueError(f"duplicate public binding {binding}")
            bindings[binding] |= minors
        if "module_315" in row or "publisher_315" in row:
            module = row.get("module_315")
            publisher = row.get("publisher_315")
            if (
                not isinstance(module, str)
                or module == row["module"]
                or not all(
                    part.isascii() and part.isidentifier() for part in module.split(".")
                )
                or not isinstance(publisher, str)
                or not all(
                    part.isascii() and part.isidentifier()
                    for part in publisher.split(".")
                )
                or "." not in publisher
                or publisher in bindings
                or "publisher" in row
                or row["kind"] != "builtin_function_or_method"
                or row.get("producer", "intrinsic") != "intrinsic"
            ):
                raise ValueError(
                    f"{runtime}: invalid Python 3.15 public object relocation"
                )
            bindings[publisher] = {15}
        identities[runtime] = PublicObjectIdentity(
            PublicObjectKind(row["kind"]),
            row["name"],
            row["qualname"],
            row["module"],
            tuple(row["bindings"]),
            row.get("signature"),
            row.get("arguments"),
            row.get("class_factory"),
            row.get("instance_shape"),
            _signature(row["constructor"], constructor=True)
            if "constructor" in row
            else None,
            _signature(row["constructor_312"], constructor=True)
            if "constructor_312" in row
            else None,
            _signature(row["call"]) if "call" in row else None,
            _signature(row["call_before_314"]) if "call_before_314" in row else None,
            row.get("publisher"),
            PublicObjectProducer(row.get("producer", "intrinsic")),
            min_minor,
            max_minor,
            row.get("module_315"),
            row.get("publisher_315"),
            _pinned_class(runtime, row),
        )
        if identities[runtime].producer is PublicObjectProducer.COMPILED and (
            identities[runtime].kind is not PublicObjectKind.BUILTIN_FUNCTION_OR_METHOD
            or any(
                field in row
                for field in ("call", "call_before_314", "constructor", "class_factory")
            )
        ):
            raise ValueError(
                f"{runtime}: compiled builtin owns its source argument binder"
            )
        for field in ("class_factory", "instance_shape"):
            if field in row and (
                not isinstance(row[field], str)
                or not row[field].isascii()
                or not row[field].isidentifier()
            ):
                raise ValueError(f"{runtime}: invalid {field}")
        if (
            row["kind"] == "type"
            and any(not binding.startswith("builtins.") for binding in row["bindings"])
            and not row.get("class_factory")
        ):
            raise ValueError(f"{runtime}: native type requires its class producer")
        if (
            row.get("class_factory")
            and not row.get("constructor")
            and "pinned_class" not in row
        ):
            raise ValueError(f"{runtime}: native type requires its constructor")
        if "call" in row and row["kind"] != "builtin_function_or_method":
            raise ValueError(
                f"{runtime}: native call signature requires a builtin function"
            )
        if "call_before_314" in row and "call" not in row:
            raise ValueError(
                f"{runtime}: versioned signature requires its current signature"
            )
        if "publisher" in row and (
            row["publisher"] not in row["bindings"]
            or row["kind"] != "builtin_function_or_method"
        ):
            raise ValueError(
                f"{runtime}: publisher must be a declared native function binding"
            )
        if identities[runtime].kind == PublicObjectKind.FUNCTION and (
            not isinstance(row.get("signature"), str)
            or not isinstance(row.get("arguments"), str)
        ):
            raise ValueError(
                f"{runtime}: Python function requires its source signature and arguments"
            )
    return identities
