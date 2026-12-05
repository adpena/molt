from __future__ import annotations

from molt.typed_cache import typed_cache

from collections import deque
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


def _module_strongly_connected_components(
    module_names: Collection[str],
    module_deps: Mapping[str, set[str]],
) -> list[tuple[str, ...]]:
    """Tarjan strongly-connected-component decomposition of the module graph.

    Returns each SCC as a tuple of member module names sorted for a stable
    internal lowering order, and returns the SCCs in topological order of the
    condensation DAG (an SCC appears before every SCC that depends on it).

    The algorithm is the iterative form of Tarjan (1972) with an explicit work
    stack, so it never recurses; module graphs as large as numpy+scipy (many
    thousands of nodes with deep chains) cannot exhaust the Python recursion
    limit here.
    """

    module_name_set = set(module_names)
    # Deterministic adjacency: only edges that stay inside the module set.
    successors: dict[str, list[str]] = {
        name: sorted(
            dep
            for dep in module_deps.get(name, ())
            if dep in module_name_set and dep != name
        )
        for name in sorted(module_name_set)
    }

    index_of: dict[str, int] = {}
    lowlink_of: dict[str, int] = {}
    on_stack: set[str] = set()
    scc_stack: list[str] = []
    next_index = 0
    # Edges run dependent -> dependency, so Tarjan finalizes an SCC only after
    # all of its dependencies are finalized. That means components are emitted in
    # dependency-first order, which is exactly the topological lowering order of
    # the condensation (an SCC precedes every SCC that depends on it). No final
    # reverse is needed.
    sccs_topo: list[tuple[str, ...]] = []

    for root in sorted(module_name_set):
        if root in index_of:
            continue
        # work_stack holds (node, successor_cursor). A fresh frame has cursor 0.
        work_stack: list[tuple[str, int]] = [(root, 0)]
        while work_stack:
            node, cursor = work_stack[-1]
            if cursor == 0:
                index_of[node] = next_index
                lowlink_of[node] = next_index
                next_index += 1
                scc_stack.append(node)
                on_stack.add(node)
            node_successors = successors[node]
            advanced = False
            while cursor < len(node_successors):
                successor = node_successors[cursor]
                cursor += 1
                if successor not in index_of:
                    # Descend into the unvisited successor; resume this node
                    # afterwards with the advanced cursor.
                    work_stack[-1] = (node, cursor)
                    work_stack.append((successor, 0))
                    advanced = True
                    break
                if successor in on_stack:
                    lowlink_of[node] = min(lowlink_of[node], index_of[successor])
            if advanced:
                continue
            # All successors of `node` are processed: finalize this frame.
            work_stack.pop()
            if work_stack:
                parent = work_stack[-1][0]
                lowlink_of[parent] = min(lowlink_of[parent], lowlink_of[node])
            if lowlink_of[node] == index_of[node]:
                component: list[str] = []
                while True:
                    member = scc_stack.pop()
                    on_stack.discard(member)
                    component.append(member)
                    if member == node:
                        break
                sccs_topo.append(tuple(sorted(component)))

    return sccs_topo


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


def _module_dependency_closure(
    module_name: str,
    module_deps: dict[str, set[str]],
) -> set[str]:
    closure: set[str] = {module_name}
    queue = deque([module_name])
    while queue:
        current = queue.popleft()
        for dep in sorted(module_deps.get(current, ())):
            if dep not in closure:
                closure.add(dep)
                queue.append(dep)
    return closure
