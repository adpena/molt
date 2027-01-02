"""`_imp` functions that report interpreter import state, and their argument checks."""

import _imp


def attempt(function, *args, **kwargs):
    try:
        print(function.__name__, args, kwargs, function(*args, **kwargs))
    except Exception as error:
        print(function.__name__, args, kwargs, type(error).__name__, error)


for args in (("no_such",), ("a\0b",), ("\ud800",), (1,), (None,)):
    attempt(_imp.find_frozen, *args)
attempt(_imp.find_frozen, "no_such", withdata=True)
attempt(_imp.find_frozen)
attempt(_imp.find_frozen, "a", True)
attempt(_imp.find_frozen, name="no_such")

for args in ((0,), (True,), ("x",), (2**80,)):
    attempt(_imp._override_multi_interp_extensions_check, *args)
attempt(_imp._override_multi_interp_extensions_check)

lazy = getattr(_imp, "_set_lazy_attributes", None)
print(lazy is None)
if lazy is not None:
    for args in (("module", "no_such"), (None, "no_such"), ("module", 1)):
        attempt(lazy, *args)
    attempt(lazy, "module")
