"""Purpose: a from-import of a missing name tries a submodule only on a package.

A parent without `__path__` has no submodules, so `lazy from M import name`
fails with IMPORT_FROM's ImportError on first use, as the eager form does. An
explicit import of `M.name` still raises ModuleNotFoundError.
"""
# MOLT_META: min_py=3.15

lazy from colorsys import nope as stdlib_nope
lazy from lazy_import_missing_name_pkg import nope as package_nope
lazy from lazy_import_missing_name_pkg import sub
lazy from lazy_import_missing_name_pkg.plain import nope as plain_nope
lazy from lazy_import_missing_name_pkg.plain import present
lazy from lazy_import_missing_name_pkg.dynamic import nope as dynamic_nope


def show(label, read):
    try:
        value = read()
    except Exception as exc:
        path = getattr(exc, "path", None)
        text = str(exc)
        if path:
            text = text.replace(path, path.rsplit("/", 1)[-1])
        print(
            label,
            type(exc).__name__,
            text,
            exc.name,
            getattr(exc, "name_from", None),
            type(exc.__cause__).__name__,
            exc.__cause__,
        )
    else:
        print(label, getattr(value, "__name__", value))


def eager_stdlib():
    from colorsys import nope

    return nope


def eager_package():
    from lazy_import_missing_name_pkg import nope

    return nope


def eager_plain():
    from lazy_import_missing_name_pkg.plain import nope

    return nope


show("lazy stdlib", lambda: stdlib_nope)
show("lazy stdlib again", lambda: stdlib_nope)
show("lazy plain", lambda: plain_nope)
show("lazy package", lambda: package_nope)
show("lazy submodule", lambda: sub)
show("lazy present", lambda: present)
show("eager stdlib", eager_stdlib)
show("eager plain", eager_plain)
show("eager package", eager_package)

import colorsys
import lazy_import_missing_name_pkg.dynamic as dynamic
import lazy_import_missing_name_pkg.plain as plain

# The pending name is also tried on a plain attribute read of the module.
show("attribute stdlib", lambda: colorsys.nope)
show("attribute plain", lambda: plain.nope)
print("default", getattr(plain, "nope", "default"), hasattr(plain, "nope"))
print("dynamic", hasattr(dynamic, "nope"))
print("asked", dynamic.asked)
dynamic.asked.clear()
show("lazy dynamic", lambda: dynamic_nope)
print("asked", dynamic.asked)

# A lazy import that names the child itself. Only a plain read raises the
# import's error: an optional read and a from-import see a missing attribute.
import lazy_import_missing_name_pkg as package

lazy import colorsys.child as stdlib_child
lazy import lazy_import_missing_name_pkg.child as package_child
lazy import lazy_import_missing_name_pkg.broken as broken_child


def from_stdlib():
    from colorsys import child

    return child


def from_package():
    from lazy_import_missing_name_pkg import child

    return child


for label, owner in (("child stdlib", colorsys), ("child package", package)):
    print(label, hasattr(owner, "child"), getattr(owner, "child", "default"))
    show(label, lambda: owner.child)
    show(label, lambda: getattr(owner, "child"))
    print(label, hasattr(owner, "child"))
show("child from stdlib", from_stdlib)
show("child from package", from_package)
# The child exists and its own import fails: no read hides that error.
show("broken hasattr", lambda: hasattr(package, "broken"))
show("broken default", lambda: getattr(package, "broken", "default"))
show("broken read", lambda: package.broken)

# A module `__getattr__` answers before the import of an absent child raises.
lazy import lazy_import_missing_name_pkg.dynamic.child as dynamic_child
dynamic.asked.clear()
print("dynamic", hasattr(dynamic, "child"), getattr(dynamic, "child", "default"))
show("dynamic read", lambda: dynamic.child)
print("asked", dynamic.asked)
