"""Observe the actual CPython IMPORT_FROM lookup after receiver selection."""
from itertools import product
import sys
from types import ModuleType

from import_from_metadata_reference import IMPORT_FROM
NAME = "_molt_formal_receiver"
CHILD = NAME + ".wanted"
MISSING = object()


def cases(minor):
    for attribute, name, cached in product(
        ("direct", "hook-value", "attribute-error", "failing-hook"),
        ("text", "invalid", "absent", "error"),
        ("missing", "none", "value"),
    ):
        yield {"minor":minor, "attribute":attribute, "name":name, "cache":cached}


def observe(row):
    events = []
    marker = object()
    cached = object()
    hook_failure = ValueError("attribute lookup")
    name_failure = LookupError("module name read")

    class Receiver(ModuleType):
        @property
        def __name__(self):
            events.append("module-name")
            mode = row["name"]
            if mode == "error":
                raise name_failure
            if mode == "absent":
                raise AttributeError("__name__")
            if mode == "invalid":
                return 17
            return NAME

        def __getattr__(self, name):
            if name == "wanted":
                events.append("attribute-hook")
                if row["attribute"] == "failing-hook":
                    raise hook_failure
                if row["attribute"] == "hook-value":
                    return marker
            raise AttributeError(name)

    receiver = Receiver(NAME)
    if row["attribute"] == "direct":
        receiver.wanted = marker
    previous = sys.modules.get(CHILD, MISSING)
    if row["cache"] == "missing":
        sys.modules.pop(CHILD, None)
    else:
        sys.modules[CHILD] = None if row["cache"] == "none" else cached
    try:
        scope = {"__builtins__": {"__import__": lambda *args: receiver}}
        try:
            exec(IMPORT_FROM, scope)
        except (ImportError, LookupError, ValueError) as exc:
            outcome = [
                "error", type(exc).__name__, exc is hook_failure or exc is name_failure,
                getattr(exc, "name", None), getattr(exc, "name_from", None),
            ]
        else:
            result = scope["result"]
            outcome = ["return", "attribute" if result is marker else "cached" if result is cached else result]
    finally:
        if previous is MISSING:
            sys.modules.pop(CHILD, None)
        else:
            sys.modules[CHILD] = previous
    return [events, outcome]
