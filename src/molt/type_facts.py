from __future__ import annotations

import ast
import json
import os
from collections.abc import Mapping
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterable, Literal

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
    from molt.file_publication import atomic_write_bytes

    payload = json.dumps(facts.to_dict(), indent=2, sort_keys=True) + "\n"
    atomic_write_bytes(path, payload.encode("utf-8"))


def collect_type_facts_from_paths(
    paths: Iterable[Path],
    trust: TrustLevel,
    *,
    project_root: Path | None = None,
    expected_sources: Mapping[Path, str] | None = None,
) -> TypeFacts:
    # Source discovery belongs to the producer. Loading an existing artifact in
    # the frontend needs neither CLI imports nor filesystem discovery.
    from molt.cli.build_inputs import _resolve_module_root_resolution
    from molt.cli.module_resolution import _ModuleResolutionCache, _stdlib_root_path
    from molt.cli.module_source import PythonSourceSnapshot
    from molt.cli.project_roots import _find_project_root
    from molt.cli.python_import_topology import PythonImportTopology

    facts = TypeFacts(strict=(trust == "trusted"))
    sources = tuple(dict.fromkeys(paths))
    if not sources:
        return facts
    if project_root is None:
        common = os.path.commonpath([p.absolute().parent for p in sources])
        project_root = _find_project_root(Path(common))
    topology = PythonImportTopology()
    package = topology.regular_package_root(project_root)
    import_root = package.parent if package is not None else project_root
    selection = _resolve_module_root_resolution(
        import_root,
        Path.cwd(),
        entry_search_root=import_root,
        respect_pythonpath=False,
        import_topology=topology,
    )
    if selection.missing_env_roots:
        raise ValueError(
            f"Missing module roots: {', '.join(selection.missing_env_roots)}"
        )
    cache = _ModuleResolutionCache(
        import_topology=topology, module_root_aliases=selection.module_root_aliases
    )
    roots = list(selection.roots)
    stdlib = _stdlib_root_path()
    owners: dict[str, Path] = {}
    for path in sources:
        module_name = cache.module_name_from_path(path, roots, stdlib)
        if module_name in owners:
            if cache.resolved_path(path) == cache.resolved_path(owners[module_name]):
                continue
            raise ValueError(
                f"Conflicting sources for type facts of {module_name!r}: "
                f"{owners[module_name]} and {path}"
            )
        owners[module_name] = path
        source = PythonSourceSnapshot.capture(path)
        digest = source.sha256
        if expected_sources is not None and expected_sources[path] != digest:
            raise ValueError(f"Source for {module_name!r} changed during type checking")
        module = facts.module(module_name)
        module.source_sha256 = digest
        # Lowering's canonical tree erases local annotations. Extract their
        # declarations from the same original bytes that identify this export.
        _collect_module_facts(
            module, ast.parse(source.content, filename=str(path)), trust
        )
    return facts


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


def _annotation_to_string(node: ast.expr) -> str | None:
    try:
        return ast.unparse(node)
    except Exception:
        return None


def _collect_module_facts(
    module: ModuleFacts, tree: ast.Module, trust: TrustLevel
) -> None:
    for stmt in tree.body:
        if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
            module.functions[stmt.name] = _collect_function_facts(stmt, trust)
        elif isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name):
            hint = _annotation_to_string(stmt.annotation)
            if hint:
                module.globals[stmt.target.id] = Fact(hint, trust)


def _collect_function_facts(
    node: ast.FunctionDef | ast.AsyncFunctionDef, trust: TrustLevel
) -> FunctionFacts:
    facts = FunctionFacts()
    for arg in (*node.args.posonlyargs, *node.args.args, *node.args.kwonlyargs):
        if arg.annotation is None:
            continue
        hint = _annotation_to_string(arg.annotation)
        if hint:
            facts.params[arg.arg] = Fact(hint, trust)
    if node.returns is not None:
        hint = _annotation_to_string(node.returns)
        if hint:
            facts.returns = Fact(hint, trust)

    stack: list[ast.AST] = list(node.body)
    while stack:
        inner = stack.pop()
        if isinstance(inner, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            continue
        if isinstance(inner, ast.AnnAssign) and isinstance(inner.target, ast.Name):
            hint = _annotation_to_string(inner.annotation)
            if hint:
                facts.locals[inner.target.id] = Fact(hint, trust)
        stack.extend(ast.iter_child_nodes(inner))
    return facts
