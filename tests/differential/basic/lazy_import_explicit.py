"""Purpose: PEP 810 explicit `lazy import` and `lazy from` (client one).

A lazy statement binds a declaration and runs nothing. The first semantic
read of the name runs the import and rebinds the name; the mapping keeps the
declaration until then. A failed first use leaves the declaration for a retry.
"""
# MOLT_META: min_py=3.15

import sys
import types

print("flag", sys.flags.lazy_imports)
lazy import lazy_import_explicit_pkg.alpha as replaced
replaced = 42
print("rebind", replaced, "lazy_import_explicit_pkg.alpha" in sys.modules)
lazy import lazy_import_explicit_pkg.alpha
lazy from lazy_import_explicit_pkg.alpha import one, two
lazy from lazy_import_explicit_pkg.alpha import one as uno
print("alpha loaded", "lazy_import_explicit_pkg.alpha" in sys.modules)
print("raw one", type(globals()["one"]) is types.LazyImportType)
print("one", one)
print("raw one after", type(globals()["one"]) is types.LazyImportType)
print("raw two still", type(globals()["two"]) is types.LazyImportType)
print("two", two)
print("uno", uno)
print("package bound", type(globals()["lazy_import_explicit_pkg"]) is types.LazyImportType)
print("package marker", lazy_import_explicit_pkg.marker)
print("alpha via package", lazy_import_explicit_pkg.alpha.one)

lazy import lazy_import_explicit_pkg.sub as sub
print("sub loaded", "lazy_import_explicit_pkg.sub" in sys.modules)
del sub
print("sub after del", "lazy_import_explicit_pkg.sub" in sys.modules)

lazy import lazy_import_explicit_missing_module as missing
print("statement passed")
try:
    missing
except ImportError as exc:
    print("first use", type(exc).__name__, type(exc.__cause__).__name__)
print("still raw", type(globals()["missing"]) is types.LazyImportType)

lazy from lazy_import_explicit_pkg.flaky import value
try:
    value
except RuntimeError as exc:
    print("failure", exc, type(globals()["value"]) is types.LazyImportType)
print("retry", value)

from lazy_import_explicit_pkg import holder
print("holder raw", type(holder.__dict__["through_holder"]) is types.LazyImportType)
print("module attribute", holder.through_holder.two)
print("holder after", type(holder.__dict__["through_holder"]) is types.LazyImportType)

lazy import lazy_import_explicit_pkg.deep
print("deep raw", type(globals()["lazy_import_explicit_pkg"]) is types.LazyImportType)
print("root again", lazy_import_explicit_pkg.marker)
print("deep loaded", "lazy_import_explicit_pkg.deep" in sys.modules)
print("deep", lazy_import_explicit_pkg.deep.marker)
print("pending gone", "lazy_import_explicit_pkg.deep" in sys.lazy_modules)
