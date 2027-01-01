# MOLT_META: backends=native,wasm
"""Purpose: `_warnings` is the warnings provider and `warnings` its consumer.

CPython 3.12 `Lib/warnings.py` imports `filters`, `_defaultaction`,
`_onceregistry`, `warn`, `warn_explicit` and `_filters_mutated` from
`_warnings` (`Python/_warnings.c`). Until `warnings` is loaded the engine uses
its own filters and writes to the `sys.stderr` object. From 3.13 the display of
a warning imports `warnings`. From 3.14 the provider has a lock and a context
variable, whose filters replace the list.
"""

import sys

# Observe the provider alone: a harness or startup path may already have
# loaded the consumer (CPython's `importlib` package imports `warnings`).
sys.modules.pop("warnings", None)

import _warnings

print("warnings loaded by _warnings", "warnings" in sys.modules)
print(
    "provider surface",
    [
        name
        for name in (
            "filters",
            "_defaultaction",
            "_onceregistry",
            "_filters_mutated",
            "_filters_mutated_lock_held",
            "_acquire_lock",
            "_release_lock",
            "_warnings_context",
            "warn",
            "warn_explicit",
        )
        if hasattr(_warnings, name)
    ],
)
print(
    "provider state",
    type(_warnings.filters).__name__,
    type(_warnings._onceregistry).__name__,
    _warnings._defaultaction,
)
print(
    "default filters",
    [
        (action, category.__name__, module)
        for action, _message, category, module, _lineno in _warnings.filters
    ],
)


# From 3.14 the caller of the notice holds the lock of the provider.
LOCKED = sys.version_info >= (3, 14)
MUTATED = "_filters_mutated_lock_held" if LOCKED else "_filters_mutated"


def filters_mutated():
    if LOCKED:
        _warnings._acquire_lock()
    try:
        getattr(_warnings, MUTATED)()
    finally:
        if LOCKED:
            _warnings._release_lock()


class Stderr:
    def __init__(self):
        self.lines = []

    def write(self, text):
        self.lines.append(text)


def displayed(function, *args):
    """The header lines `function` writes to a replaced sys.stderr."""
    capture = Stderr()
    saved = sys.stderr
    sys.stderr = capture
    try:
        function(*args)
    finally:
        sys.stderr = saved
    text = "".join(capture.lines)
    headers = [line for line in text.splitlines() if not line.startswith("  ")]
    return [header.rsplit("/", 1)[-1] for header in headers]


def warn_from_here():
    _warnings.warn("provider display", UserWarning)


print("display", displayed(warn_from_here))
print("warnings loaded by warn", "warnings" in sys.modules)

# An error filter on the provider's own list applies before `warnings` exists:
# the import protocol's empty `sys.meta_path` warning raises.
_warnings.filters.insert(0, ("error", None, ImportWarning, None, 0))
filters_mutated()
saved_meta_path = sys.meta_path[:]
sys.meta_path[:] = []
try:
    __import__("_molt_provider_direction_target")
except ImportWarning as error:
    print("empty meta path", type(error).__name__, error)
except ImportError as error:
    print("empty meta path", "no warning", type(error).__name__)
finally:
    sys.meta_path[:] = saved_meta_path
    del _warnings.filters[0]
    filters_mutated()
print("warnings loaded by import warning", "warnings" in sys.modules)

print(
    "explicit",
    displayed(_warnings.warn_explicit, "explicit", RuntimeWarning, "provider.py", 7),
)

import warnings

print(
    "consumer aliases",
    warnings.filters is _warnings.filters,
    warnings.defaultaction is _warnings._defaultaction,
    warnings.onceregistry is _warnings._onceregistry,
    getattr(warnings, MUTATED) is getattr(_warnings, MUTATED),
    warnings.warn is _warnings.warn,
    warnings.warn_explicit is _warnings.warn_explicit,
)

with warnings.catch_warnings(record=True) as caught:
    warnings.simplefilter("always")
    _warnings.warn("through the consumer hooks", UserWarning)
print("recorded", [(entry.category.__name__, str(entry.message)) for entry in caught])
print("filters restored", warnings.filters is _warnings.filters)


def outcome(function, *args):
    try:
        return function(*args)
    except (AttributeError, RuntimeError, TypeError, ValueError, UserWarning) as error:
        return type(error).__name__, str(error)


def recorded(*args):
    """What happens to one `warn_explicit` call: its text, or an exception."""
    with warnings.catch_warnings(record=True) as caught:
        answer = outcome(_warnings.warn_explicit, "explicit", UserWarning, *args)
    return answer or [str(entry.message) for entry in caught]


class Pattern:
    """A module filter that shows what it has to judge."""

    def __init__(self, answer):
        self.answer = answer

    def match(self, *args):
        print("   match", args)
        return args == self.answer


# From 3.15 a call without a module gives the file name to the module filters.
for title, pattern in (
    ("text", "pkg/part"),
    ("dotted", Pattern(("pkg.part", 0))),
    ("path", Pattern(("pkg/part",))),
):
    with warnings.catch_warnings():
        warnings.filters.insert(0, ("ignore", None, Warning, pattern, 0))
        filters_mutated()
        print("module filter", title)
        print("   omitted", recorded("pkg/part.py", 1))
        print("   given", recorded("pkg/part.py", 1, "pkg/part"))

for action in ("all", "always"):
    with warnings.catch_warnings(record=True) as caught:
        warnings.filters.insert(0, (action, None, Warning, None, 0))
        filters_mutated()
        registry = {}
        for _ in range(2):
            answer = outcome(
                _warnings.warn_explicit, "m", UserWarning, "f", 1, "f", registry
            )
        print("action", action, answer, len(caught), len(registry))

for item in (5, ("ignore", None, Warning, None)):
    with warnings.catch_warnings():
        warnings.filters.insert(0, item)
        filters_mutated()
        print("bad item", recorded("f", 1))

if LOCKED:
    names = ("_acquire_lock", "_release_lock", "_filters_mutated_lock_held")
    acquire, release, mutated = [getattr(_warnings, name) for name in names]
    print("lock functions", [type(f).__name__ for f in (acquire, release, mutated)])
    print("free lock", outcome(mutated), outcome(release))
    acquire()
    acquire()
    release()
    print("held lock", outcome(mutated))
    release()
    print("free lock", outcome(mutated), outcome(release))

    class Held:
        def match(self, text):
            print("   lock in a filter", outcome(mutated))

    with warnings.catch_warnings():
        warnings.filters.insert(0, ("ignore", Held(), Warning, None, 0))
        filters_mutated()
        recorded("f", 1)
    print("lock after a warning", outcome(mutated))

    class Context:
        def __init__(self, filters):
            self._filters = filters

    variable = _warnings._warnings_context
    print("context", type(variable).__name__, variable.name, variable.get("no value"))
    with warnings.catch_warnings():
        warnings.filters[:] = [("error", None, Warning, None, 0)]
        filters_mutated()
        for title, value in (
            ("ignore", Context([("ignore", None, Warning, None, 0)])),
            ("empty", Context([])),
            ("tuple", Context(())),
            ("bad item", Context([5])),
            ("no filters", object()),
            ("none", None),
        ):
            token = variable.set(value)
            print("context", title, recorded("f", 1))
            variable.reset(token)
        print("no context", recorded("f", 1))
