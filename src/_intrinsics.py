"""The intrinsic resolver for a host interpreter.

A compiled program uses ``src/molt/stdlib/_intrinsics.py`` instead. This source
runs only on a host interpreter, where a test supplies the callables in
``builtins._molt_intrinsics``. A missing intrinsic raises at once: no fallback is
permitted.
"""

import builtins as _builtins


def runtime_active():
    return bool(getattr(_builtins, "_molt_intrinsics_strict", False))


def require_intrinsic(name, namespace=None):
    value = getattr(_builtins, "_molt_intrinsics", {}).get(name)
    if callable(value):
        return value
    if not runtime_active():
        raise RuntimeError("runtime inactive")
    raise RuntimeError(f"intrinsic unavailable: {name}")


def load_intrinsic(name, namespace=None):
    try:
        return require_intrinsic(name, namespace)
    except RuntimeError:
        return None
