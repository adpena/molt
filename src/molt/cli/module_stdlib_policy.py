from __future__ import annotations

from collections.abc import Mapping
from pathlib import Path

from molt._python_release_generated import STDLIB_PREPATH_BY_TARGET
from molt.cli import module_resolution as _module_resolution
from molt.cli.module_registry import RUNTIME_BUILTIN_MODULES
from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION, TargetPythonVersion


def _stdlib_allowlist(
    target: TargetPythonVersion = _DEFAULT_TARGET_PYTHON_VERSION,
) -> set[str]:
    """Names owned by the selected SDK before ordinary file lookup."""
    return {
        *STDLIB_PREPATH_BY_TARGET[target.short],
        *RUNTIME_BUILTIN_MODULES,
        "_intrinsics",
        "test",
    }


def _core_stdlib_module_names() -> tuple[str, ...]:
    """Core providers are independent of the runtime artifact tier."""
    from molt.builtin_callables import BUILTIN_FUNC_SPECS

    # The published reduction methods can acquire copyreg lazily.
    core = ("builtins", "sys", "copyreg")
    # Native public callables retain their real provider module. Include those
    # initializers in the module inventory without emitting an eager import.
    # Runtime publication initializes a provider only when the target resolver
    # admits its callable; e.g. a Pure WASM guest must not initialize file I/O.
    providers = sorted(
        {spec.module for spec in BUILTIN_FUNC_SPECS.values()} - set(core)
    )
    return (*core, *providers)


def _looks_like_stdlib_module_name(module_name: str) -> bool:
    if module_name == "molt.stdlib" or module_name.startswith("molt.stdlib."):
        return True
    root = module_name.split(".", 1)[0]
    return root in {
        "__future__",
        "_collections_abc",
        "abc",
        "builtins",
        "collections",
        "dataclasses",
        "importlib",
        "os",
        "pathlib",
        "runpy",
        "signal",
        "sys",
        "test",
        "typing",
        "warnings",
        "zipfile",
        "zipimport",
    }


def _build_stdlib_like_module_flags(
    module_graph: Mapping[str, Path],
) -> dict[str, bool]:
    return {
        module_name: (
            _module_resolution._is_runtime_owned_module_path(module_path)
            or _looks_like_stdlib_module_name(module_name)
        )
        for module_name, module_path in sorted(module_graph.items())
    }
