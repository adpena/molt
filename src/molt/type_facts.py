from __future__ import annotations

import ast
import json
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Literal

TrustLevel = Literal["advisory", "guarded", "trusted"]
TypeHintPolicy = Literal["ignore", "trust", "check"]


@dataclass
class Fact:
    type: str
    trust: TrustLevel = "guarded"


@dataclass
class FunctionFacts:
    params: dict[str, Fact] = field(default_factory=dict)
    locals: dict[str, Fact] = field(default_factory=dict)
    returns: Fact | None = None


@dataclass
class ModuleFacts:
    globals: dict[str, Fact] = field(default_factory=dict)
    functions: dict[str, FunctionFacts] = field(default_factory=dict)
    source_sha256: str | None = None


@dataclass
class TypeFacts:
    schema_version: Literal[1] = 1
    created_at: str = field(
        default_factory=lambda: datetime.now(timezone.utc).isoformat()
    )
    tool: str = "molt-check"
    strict: bool = False
    modules: dict[str, ModuleFacts] = field(default_factory=dict)

    def module(self, name: str) -> ModuleFacts:
        if name not in self.modules:
            self.modules[name] = ModuleFacts()
        return self.modules[name]

    def merge(self, other: TypeFacts) -> None:
        for name in self.modules.keys() & other.modules.keys():
            if self.modules[name].source_sha256 != other.modules[name].source_sha256:
                raise ValueError(
                    f"Type facts for {name!r} describe different source generations"
                )
        for name, module in other.modules.items():
            target = self.module(name)
            target.source_sha256 = module.source_sha256
            target.globals.update(module.globals)
            for func_name, func in module.functions.items():
                if func_name not in target.functions:
                    target.functions[func_name] = func
                else:
                    merged = target.functions[func_name]
                    merged.params.update(func.params)
                    merged.locals.update(func.locals)
                    if func.returns is not None:
                        merged.returns = func.returns

    def hints_for_globals(
        self, module_name: str, policy: TypeHintPolicy
    ) -> dict[str, str]:
        module = self.modules.get(module_name)
        if module is None:
            return {}
        return _filter_hints(module.globals, policy)

    def hints_for_function(
        self, module_name: str, func_name: str, policy: TypeHintPolicy
    ) -> dict[str, str]:
        module = self.modules.get(module_name)
        if module is None:
            return {}
        func = module.functions.get(func_name)
        if func is None:
            return {}
        hints: dict[str, str] = {}
        hints.update(_filter_hints(func.params, policy))
        hints.update(_filter_hints(func.locals, policy))
        return hints

    def to_dict(self) -> dict[str, Any]:
        import msgspec

        return msgspec.to_builtins(self)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> TypeFacts:
        import msgspec

        return msgspec.convert(data, type=cls)


def load_type_facts(path: Path) -> TypeFacts:
    import msgspec

    return msgspec.json.decode(path.read_bytes(), type=TypeFacts)


def write_type_facts(path: Path, facts: TypeFacts) -> None:
    import msgspec

    from molt.file_publication import atomic_write_bytes

    try:
        payload = msgspec.json.format(
            msgspec.json.encode(facts, order="sorted"), indent=2
        )
    except UnicodeEncodeError:
        # A module path can contain a surrogate-escaped filesystem byte.
        # Keep the v1 escaped spelling for strings outside Unicode scalar text.
        payload = json.dumps(facts.to_dict(), indent=2, sort_keys=True).encode("ascii")
    atomic_write_bytes(path, payload + b"\n")


_NORMALIZED_NAMES = {"NoneType": "None", "object": "Any"}
_TYPING_CONTAINERS = {
    "List": "list",
    "Tuple": "tuple",
    "Set": "set",
    "FrozenSet": "frozenset",
    "Dict": "dict",
}

_SCALAR_ELEMENTS = frozenset({"int", "float", "str", "bytes", "bytearray", "bool"})


def normalize_type_hint(value: str | None) -> str | None:
    if value is None:
        return None
    text = value.strip()
    if not text:
        return None
    text = text.removeprefix("typing.").removeprefix("builtins.")
    if text.startswith("Literal[") and text.endswith("]"):
        try:
            literal = ast.literal_eval(text[len("Literal[") : -1].strip())
        except (ValueError, SyntaxError):
            return "Any"
        members = literal if isinstance(literal, tuple) else (literal,)
        if not members:
            return "Any"
        kind = type(members[0])
        if kind in (str, bool, int) and all(type(item) is kind for item in members):
            return kind.__name__
        return "Any"
    if "|" in text or "Union[" in text or "Optional[" in text:
        return "Any"
    if "[" in text and text.endswith("]"):
        base, inner = text.split("[", 1)
        base = base.strip()
        base = _TYPING_CONTAINERS.get(base, base)
        inner = inner[:-1].strip()
        elem = inner.removeprefix("builtins.")
        if base in {"list", "tuple", "set", "frozenset"}:
            if elem in _SCALAR_ELEMENTS:
                return f"{base}[{elem}]"
            if base == "tuple" and "," in inner:
                parts = [part.strip() for part in inner.split(",") if part.strip()]
                if len(parts) == 2 and parts[1] in {"...", "Ellipsis"}:
                    elem = parts[0].removeprefix("builtins.")
                    if elem in _SCALAR_ELEMENTS:
                        return f"{base}[{elem}]"
            return base
        if base == "dict":
            if "," in inner:
                parts = [part.strip() for part in inner.split(",") if part.strip()]
                if len(parts) == 2:
                    key, value_type = (part.removeprefix("builtins.") for part in parts)
                    if key == "str" and value_type in _SCALAR_ELEMENTS:
                        return f"dict[str,{value_type}]"
            return "dict"
        if base == "Final":
            # typing.Final[X] -> resolve the inner type for constant propagation
            resolved = normalize_type_hint(inner)
            return resolved if resolved else "Any"
        text = base
    return _NORMALIZED_NAMES.get(text, text)


def _filter_hints(facts: dict[str, Fact], policy: TypeHintPolicy) -> dict[str, str]:
    if policy == "ignore":
        return {}
    allowed = {"guarded", "trusted"} if policy == "check" else {"trusted"}
    hints: dict[str, str] = {}
    for name, fact in facts.items():
        if fact.trust in allowed:
            normalized = normalize_type_hint(fact.type)
            if normalized is not None:
                hints[name] = normalized
    return hints
