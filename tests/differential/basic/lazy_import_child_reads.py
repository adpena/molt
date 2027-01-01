"""Purpose: the kind of a read decides how a lazily imported child loads.

A required read of a module without `__getattr__` imports the child through
`builtins.__import__`, and a failure names the lazy import as its cause. Every
other read searches once and never calls `builtins.__import__`: only an absent
child is a miss, and an AttributeError from the child's own body is not one.
"""
# MOLT_META: min_py=3.15

import builtins
import sys

import lazy_import_missing_name_pkg as package
import lazy_import_missing_name_pkg.dynamic as dynamic

lazy import lazy_import_missing_name_pkg.child as absent
lazy import lazy_import_missing_name_pkg.broken as broken
lazy import lazy_import_missing_name_pkg.attribute as attribute
lazy import lazy_import_missing_name_pkg.dynamic.child as dynamic_child
lazy import lazy_import_missing_name_pkg.sub as sub

calls = []
original = builtins.__import__


class Finder:
    @staticmethod
    def find_spec(name, path=None, target=None):
        if name.startswith("lazy_import_missing_name_pkg."):
            calls.append("find")


def hook(name, *args, **kwargs):
    if name.startswith("lazy_import_missing_name_pkg"):
        calls.append("import")
    return original(name, *args, **kwargs)


def show(label, read):
    calls.clear()
    try:
        value = read()
    except Exception as exc:
        cause = type(exc.__cause__).__name__
        notes = getattr(exc, "__notes__", None)
        print(label, type(exc).__name__, exc, cause, notes, calls)
    else:
        print(label, getattr(value, "__name__", value), calls)


def reads(label, owner, name):
    show(label + " required", lambda: getattr(owner, name))
    show(label + " hasattr", lambda: hasattr(owner, name))
    show(label + " default", lambda: getattr(owner, name, "default"))


sys.meta_path.insert(0, Finder)
for replaced in (False, True):
    print("replaced", replaced)
    builtins.__import__ = hook if replaced else original
    reads("absent", package, "child")
    reads("broken", package, "broken")
    reads("attribute", package, "attribute")
    reads("dynamic", dynamic, "child")
show("sub hasattr", lambda: hasattr(package, "sub"))
show("sub required", lambda: package.sub)

# The package itself holds the lazy import of its child. One cause, no note.
builtins.__import__ = original
import lazy_import_missing_name_pkg.holder as holder

show("holder required", lambda: holder.broken)
show("holder required", lambda: holder.broken)
reads("holder import", holder, "attribute")
reads("holder from", holder, "attribute_value")
