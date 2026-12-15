"""Purpose: validate intrinsic optional/fallback import behavior."""

import sys

if sys.implementation.name == "molt":
    from _intrinsics import require_intrinsic

    _import_optional = require_intrinsic("molt_importlib_import_optional", globals())
    _import_or_fallback = require_intrinsic("molt_importlib_import_or_fallback", globals())
else:
    from importlib import import_module

    def _import_or_fallback(name, fallback):
        try:
            return import_module(name)
        except ModuleNotFoundError as exc:
            if exc.name != name:
                raise
            return fallback

    def _import_optional(name):
        return _import_or_fallback(name, None)


frozen = _import_optional("_frozen_importlib")
print(
    "optional_existing",
    frozen is sys.modules.get("_frozen_importlib"),
)

missing = _import_optional("molt_missing_module_for_optional_import_test")
print("optional_missing", missing is None)

fallback = object()
out = _import_or_fallback("molt_missing_module_for_optional_import_test", fallback)
print("fallback_missing", out is fallback)

sys_mod = _import_or_fallback("sys", fallback)
print("fallback_existing", getattr(sys_mod, "__name__", "") == "sys")
