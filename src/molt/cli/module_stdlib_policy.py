from __future__ import annotations


from molt._python_release_generated import STDLIB_PREPATH_BY_TARGET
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

    core = ("builtins", "sys")
    # Native public callables retain their real provider module. Include those
    # initializers in the module inventory without emitting an eager import.
    # Runtime publication initializes a provider only when the target resolver
    # admits its callable; e.g. a Pure WASM guest must not initialize file I/O.
    providers = sorted(
        {spec.module for spec in BUILTIN_FUNC_SPECS.values()} - set(core)
    )
    return (*core, *providers)
