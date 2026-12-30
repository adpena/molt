"""Purpose: a read of a native import class is complete in a program that never
imports importlib, and no read raises ImportError."""

import sys

builtin, frozen, finder = sys.meta_path
spec = sys.__spec__
spec_type = type(spec)
print(finder.__name__, finder.find_distributions.__name__)
print(type(vars(finder)["find_distributions"]).__name__)

name = "".join(["find_", "distributions"])
print(getattr(finder, name).__qualname__, getattr(finder, name).__module__)

# `_SEP` is not in the class statement. `FrozenImporter._resolve_filename`
# stores it on first use, and only when `sys._stdlib_dir` names a directory
# (3.15.2 Lib/importlib/_bootstrap.py:1024-1029). A compiled program has none.
print("_SEP" in vars(frozen) and not getattr(sys, "_stdlib_dir", None))
for cls in (builtin, frozen, finder, spec_type):
    print(cls.__name__, sorted(vars(cls).keys() - {"_SEP"}))
    print([entry for entry in dir(cls) if entry not in (*dir(object), "_SEP")])
    print(repr(cls.__doc__))
    print(getattr(cls, "__firstlineno__", None), getattr(cls, "__static_attributes__", None))
    for key, member in sorted(vars(cls).items()):
        function = getattr(member, "__func__", member)
        if callable(function):
            print(" ", key, type(member).__name__, type(function).__name__)
            print("   ", function.__qualname__, function.__module__, repr(function.__doc__))
        elif isinstance(member, property):
            print(" ", key, member.fget.__qualname__, repr(member.__doc__))
print(builtin._ORIGIN, frozen._ORIGIN)

other = spec_type(spec.name, spec.loader, origin=spec.origin)
print(spec == spec, spec == other, other == spec_type("absent", None), spec != 1)
print(spec.__eq__(1), spec_type.__hash__)
