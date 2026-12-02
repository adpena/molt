"""Observe one-argument bytes constructors on non-mutating Python sources."""
import sys
from itertools import product


def cases():
    for target in ("bytes", "bytearray"):
        for count in (-2, 0, 3):
            yield dict(target=target, bytes_mode="omit", count_mode="raw",
                       buffer_mode="omit", iter_mode="omit", count=count, payload=[])
        for modes in product(("omit", "ok", "bad", "raise"),
                             ("omit", "ok", "bad", "type-error", "raise"),
                             ("omit", "ok", "bad", "raise"),
                             ("omit", "ok", "raise")):
            for count, payload in ((2, [0, 65, 255]), (-1, [])):
                yield dict(zip(("bytes_mode", "count_mode", "buffer_mode", "iter_mode"), modes),
                           target=target, count=count, payload=payload)


def observe(row):
    trace = []
    ambient = RuntimeError("ambient")
    errors = {"bytes": LookupError("bytes callback"), "index": LookupError("index callback"),
              "buffer": OSError("buffer callback"), "iter": RuntimeError("iteration entry")}
    data = bytes(row["payload"])

    def as_bytes(self):
        trace.append(["bytes"])
        if row["bytes_mode"] == "raise":
            raise errors["bytes"]
        return data if row["bytes_mode"] == "ok" else bytearray(data)

    def index(self):
        trace.append(["index"])
        mode = row["count_mode"]
        if mode == "raise":
            raise errors["index"]
        if mode == "type-error":
            raise TypeError("use another route")
        return row["count"] if mode == "ok" else "not integer"

    def acquire(self, flags):
        trace.append(["acquire", flags])
        if row["buffer_mode"] == "raise":
            raise errors["buffer"]
        return data if row["buffer_mode"] == "bad" else memoryview(data)

    def release(self, view):
        trace.append(["release", list(view)])

    def pull():
        for i in range(len(data) + 1):
            trace.append(["next", i])
            if i < len(data):
                yield data[i]

    def iterate(self):
        trace.append(["iter"])
        if row["iter_mode"] == "raise":
            raise errors["iter"]
        return pull()

    if row["count_mode"] == "raw":
        source = row["count"]
    else:
        methods = {}
        if row["bytes_mode"] != "omit":
            methods["__bytes__"] = as_bytes
        if row["count_mode"] != "omit":
            methods["__index__"] = index
        if row["buffer_mode"] != "omit":
            methods.update(__buffer__=acquire, __release_buffer__=release)
        if row["iter_mode"] != "omit":
            methods["__iter__"] = iterate
        source = type("Source", (), methods)()
    constructor = bytes if row["target"] == "bytes" else bytearray
    try:
        raise ambient
    except RuntimeError:
        try:
            result = constructor(source)
        except (ValueError, TypeError, LookupError, OSError, RuntimeError) as exc:
            origin = next((name for name, err in errors.items() if err is exc), "")
            return [trace, ["raise", type(exc).__name__, origin, exc.__context__ is ambient]]
        return [trace, ["return", list(result), type(result).__name__, sys.exception() is ambient]]
