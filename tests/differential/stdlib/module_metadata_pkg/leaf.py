# MOLT_META: stderr=exception_signature
ENTRY = list(globals())
from . import show  # noqa: E402 - the first statement reads the namespace.

print("leaf", ENTRY)
show(globals())


def file_in_function():
    return __file__
