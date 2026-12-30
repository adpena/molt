"""Purpose: a lazy import raises ImportError where its name is first read."""

# MOLT_META: min_py=3.15

lazy import module_that_does_not_exist
lazy from json import name_that_does_not_exist


def fallback(kind):
    return "handler ran", kind


def read_module():
    try:
        return module_that_does_not_exist
    except ImportError as error:
        return fallback(type(error).__name__)


def read_name():
    try:
        return name_that_does_not_exist
    except ImportError as error:
        return fallback(type(error).__name__)


print("the statements passed")
print(read_module())
print(read_name())
