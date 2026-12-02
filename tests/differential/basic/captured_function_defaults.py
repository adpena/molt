# MOLT_ENV: PYTHONPATH=src:tests/differential/basic
"""A captured cross-module function observes its live defaults and CPython errors."""

import captured_function_defaults_mod as provider
from captured_function_defaults_mod import captured_defaults as imported_defaults


def change_argument():
    provider.captured_defaults.__defaults__ = (7, 11, 13)
    provider.captured_defaults.__kwdefaults__["extra"] = 17
    return 1 << 83


def call_captured():
    captured = provider.captured_defaults
    return captured(change_argument())


class KeywordDefaults(dict):
    def __getitem__(self, key):
        raise AssertionError("function binding reads the dict storage")


comparisons = []


class Key:
    def __hash__(self):
        return hash("key")

    def __eq__(self, other):
        comparisons.append(other)
        provider.captured_defaults.__kwdefaults__ = {"key": 23, "extra": 29}
        return other == "key"


def call_again():
    captured = provider.captured_defaults
    return captured(1)


print("defaults after argument evaluation", call_captured())
provider.captured_defaults.__kwdefaults__ = KeywordDefaults(key=31, extra=37)
print("dict subclass", call_again())
try:
    provider.captured_defaults.__kwdefaults__ = []
except TypeError as error:
    print("bad keyword defaults", error, type(provider.captured_defaults.__kwdefaults__) is KeywordDefaults)
# A callback replaces the mapping. The next parameter sees that replacement,
# and the original lookup calls equality exactly once.
provider.captured_defaults.__kwdefaults__ = {Key(): 41, "extra": 43}
print("reentrant lookup", call_again(), comparisons)
print("replacement mapping", call_again())
provider.captured_defaults.__kwdefaults__["extra"] = provider.captured_defaults
print("function as its own default", call_again()[3] is provider.captured_defaults)
provider.captured_defaults.__defaults__ = ()
try:
    call_again()
except TypeError as error:
    print("missing captured positional", error)


argument_steps = []


def first_argument():
    argument_steps.append("first")
    imported_defaults.__defaults__ = (47,)
    imported_defaults.__kwdefaults__ = {"key": 53, "extra": 59}
    return 61


def second_argument():
    argument_steps.append("second")
    imported_defaults.__kwdefaults__["key"] = 67
    return 71


def call_imported_one():
    captured = imported_defaults
    return captured(first_argument())


def call_imported_two():
    return imported_defaults(first_argument(), second_argument())


def replacement(value):
    return ("replacement", value)


def call_rebound(rebind):
    captured = imported_defaults
    if rebind:
        captured = replacement
    return captured(73)


print("from import one", call_imported_one(), argument_steps)
print("from import two", call_imported_two(), argument_steps)
print("from import alternate callee", call_rebound(True))
print("from import original callee", call_rebound(False))
