from __future__ import annotations

from pathlib import Path

from molt.cli import frontend_pipeline, module_graph, module_resolution, module_source


def prepare_entry_analysis(source: Path) -> frontend_pipeline._PreparedFrontendAnalysis:
    graph = {"entry": source}
    return frontend_pipeline._PreparedFrontendAnalysis(
        module_graph_metadata=module_graph._build_module_graph_metadata(
            graph,
            stdlib_root=module_resolution._stdlib_root_path(),
            entry_module="entry",
            entry_execution_kind="script",
            namespace_portions_by_module={},
        ),
        module_deps={"entry": set()},
        module_source_catalog=module_source._ModuleSourceCatalog(
            leases={
                name: module_source._ModuleSourceLease.path_backed(path)
                for name, path in graph.items()
            }
        ),
        module_functions={},
        syntax_error_modules={},
        module_order=["entry"],
        reverse_module_deps={},
        has_back_edges=False,
        module_layers=[["entry"]],
        module_dep_closures={"entry": frozenset()},
    )
