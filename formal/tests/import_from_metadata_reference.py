"""Isolate CPython IMPORT_FROM after import has already selected a receiver."""
from itertools import product
from types import ModuleType

IMPORT_FROM = compile("from _molt_formal_import_from import wanted\nresult = wanted",
                      "<molt-formal-import-from>", "exec")
FILE = "/molt-formal/file.py"
ORIGIN = "/molt-formal/origin.py"
NAME = "authored_receiver"
REPLACEMENT = "name_changed_in_origin"


def cases(minor):
    for file, spec, mode in product(
        ("missing", "text", "nonstring"),
        ("absent", "none", "plain", "false", "loc-error", "init-error", "circular"),
        ("normal", "mutate", "origin-error", "nonstring", "render"),
    ):
        if spec in ("absent", "none", "false", "loc-error") and mode != "normal":
            continue
        yield {"minor": minor, "file": file, "spec": spec, "origin": mode}


def observe(row):
    events = []
    receiver = ModuleType(NAME)
    location_error = ValueError("location check")
    initialization_error = ValueError("initialization check")
    origin_error = LookupError("origin read")

    class OriginText(str):
        def __str__(self):
            events.append("render-origin")
            return "rendered origin"

    rendered_origin = OriginText(ORIGIN)

    class Spec:
        @property
        def has_location(self):
            events.append("location")
            if row["spec"] == "loc-error":
                raise location_error
            return row["spec"] != "false"

        @property
        def origin(self):
            events.append("origin")
            mode = row["origin"]
            if mode == "mutate":
                receiver.__name__ = REPLACEMENT
            elif mode == "origin-error":
                raise origin_error
            elif mode == "nonstring":
                return 51
            elif mode == "render":
                return rendered_origin
            return ORIGIN

        @property
        def _initializing(self):
            events.append("initializing")
            if row["spec"] == "init-error":
                raise initialization_error
            return row["spec"] == "circular"

    if row["file"] != "missing":
        receiver.__file__ = FILE if row["file"] == "text" else 41
    if row["spec"] == "absent":
        del receiver.__spec__
    elif row["spec"] != "none":
        receiver.__spec__ = Spec()
    scope = {"__builtins__": {"__import__": lambda *args: receiver}}
    try:
        exec(IMPORT_FROM, scope)
    except (ImportError, ValueError, LookupError) as exc:
        path = getattr(exc, "path", None)
        # Project the base string without invoking the overridden renderer again.
        wire_path = str.__str__(path) if isinstance(path, str) else path
        outcome = [
            type(exc).__name__, str(exc),
            getattr(exc, "name", None), wire_path,
            getattr(exc, "name_from", None),
            any(exc is exact for exact in (location_error, initialization_error, origin_error)),
            path is rendered_origin,
        ]
    else:
        outcome = ["return", scope["result"]]
    return [events, outcome, receiver.__name__]
