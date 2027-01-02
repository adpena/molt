# MOLT_META: backends=native,wasm
"""Purpose: warnings carry CPython's location: stacklevel, file, line, module, registry."""

import functools
import os
import warnings

import warnings_location_support as support


def show(records):
    for record in records:
        print(
            os.path.basename(record.filename),
            record.lineno,
            record.category.__name__,
            str(record.message),
        )


def registry_keys(namespace):
    registry = namespace.get("__warningregistry__", {})
    return sorted(
        (key[0], key[1].__name__, key[2]) for key in registry if key != "version"
    )


def ignore_in(module):
    # A plain name, as in the filters of the engine. `filterwarnings` would make
    # a pattern and import `re`, which is not the subject here.
    warnings._add_filter("ignore", None, DeprecationWarning, module, 0, append=False)


def level_one():
    warnings.warn("level one", UserWarning)


def level_two():
    warnings.warn("level two", UserWarning, stacklevel=2)


def level_three_inner():
    warnings.warn("level three", UserWarning, stacklevel=3)


def level_three_outer():
    level_three_inner()


print("stacklevel")
with warnings.catch_warnings(record=True) as records:
    warnings.simplefilter("always")
    level_one()
    level_two()
    level_three_outer()
    warnings.warn("module level", UserWarning)
    support.warn_here()
    support.warn_caller()
show(records)

print("module filter")
with warnings.catch_warnings(record=True) as records:
    warnings.simplefilter("always")
    ignore_in("warnings_location_support")
    support.deprecated_here()
    support.deprecated_caller()
    warnings.warn("main deprecated", DeprecationWarning)
show(records)

print("main filter")
with warnings.catch_warnings(record=True) as records:
    warnings.simplefilter("always")
    ignore_in("__main__")
    support.deprecated_here()
    support.deprecated_caller()
show(records)


def emit_twice():
    warnings.warn("from a function", UserWarning, stacklevel=2)


def call_once_site():
    emit_twice()


print("default dedup")
with warnings.catch_warnings(record=True) as records:
    warnings.simplefilter("default")
    call_once_site()
    call_once_site()
    emit_twice()
    emit_twice()
    support.warn_here()
    support.warn_here()
show(records)
print(registry_keys(globals()))
print(registry_keys(vars(support)))

print("module action")
with warnings.catch_warnings(record=True) as records:
    warnings.simplefilter("module")
    emit_twice()
    emit_twice()
show(records)


class Prefixes(tuple):
    pass


def ask_outside(stacklevel):
    support.warn_skipping((os.path.dirname(support.__file__),), stacklevel)


print("skipped files")
with warnings.catch_warnings(record=True) as records:
    warnings.simplefilter("always")
    support.warn_outside()
    for level in (0, 1, 2, 3):
        ask_outside(level)
    support.warn_nested(Prefixes([support.__file__[:-1]]))
    # Before 3.14 a whole file name does not skip that file.
    support.warn_nested((support.__file__,))
    support.warn_skipping(())
    support.warn_skipping((), 2)
    support.warn_skipping(("no such directory",))
show(records)


class Holder:
    held = functools.partial(int)


def read_held():
    return Holder().held


# Only 3.13 warns about a partial read through an instance, at the read.
print("partial attribute")
with warnings.catch_warnings(record=True) as records:
    warnings.simplefilter("always")
    read_held()
show(records)

print("refused arguments")
for prefixes in (None, ["a"], "a", ("a", 1), (None,)):
    try:
        support.warn_skipping(prefixes)
    except TypeError as error:
        print(error)
for stacklevel in ("a", 1.5, None, 1 << 70):
    try:
        warnings.warn("level", stacklevel=stacklevel)
    except (TypeError, OverflowError) as error:
        print(type(error).__name__, error)
