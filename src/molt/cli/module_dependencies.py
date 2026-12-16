from __future__ import annotations

from molt.typed_cache import typed_cache

from collections.abc import Collection, Iterable, Mapping
from pathlib import Path

from molt.compiler_analysis.python_imports import normalize_stdlib_module_name


@typed_cache(maxsize=4096)
def _expand_module_chain_cached(name: str) -> tuple[str, ...]:
    name = name.strip()
    if not name:
        return ()
    parts = name.split(".")
    if any(not part or not part.isidentifier() for part in parts):
        return ()
    return tuple(".".join(parts[:idx]) for idx in range(1, len(parts) + 1))


def _expand_module_chain(name: str) -> list[str]:
    return list(_expand_module_chain_cached(name))


def _module_dependencies_from_imports(
    module_name: str,
    module_graph: Mapping[str, Path],
    imports: Iterable[str],
    *,
    known_modules: Collection[str] = (),
) -> set[str]:
    deps: set[str] = set()
    known_module_set = set(known_modules)
    for name in imports:
        for candidate in _expand_module_chain_cached(name):
            if candidate == "molt" and module_name.startswith("molt."):
                continue
            if (
                candidate in module_graph or candidate in known_module_set
            ) and candidate != module_name:
                deps.add(candidate)
            stdlib_candidate = normalize_stdlib_module_name(candidate)
            if stdlib_candidate is not None and stdlib_candidate != candidate:
                if (
                    stdlib_candidate in module_graph
                    or stdlib_candidate in known_module_set
                ) and stdlib_candidate != module_name:
                    deps.add(stdlib_candidate)
    return deps


def _reverse_module_dependencies(
    module_deps: dict[str, set[str]],
    module_names: Collection[str],
) -> dict[str, set[str]]:
    dependents: dict[str, set[str]] = {name: set() for name in module_names}
    for name, deps in module_deps.items():
        if name not in dependents:
            dependents[name] = set()
        for dep in deps:
            dependents.setdefault(dep, set()).add(name)
    return dependents
