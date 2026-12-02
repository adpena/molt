"""Observe exact bytes and bytearray membership with non-mutating exporters."""
import sys
from itertools import product


def cases():
    hays = ([], [0, 1, 97, 0, 255], [97, 98, 97, 98])
    samples = ([], [97], [97, 98], [98, 98], [97, 0], [255])
    vals = (-(1 << 100), -1, 0, 1, 97, 254, 255, 256, 1 << 100)
    for kind, hay in product(("bytes", "bytearray"), hays):
        def request(mode, buffer, value=0, data=()):
            return dict(hay_kind=kind, hay=hay, data=data, index_mode=mode,
                        buffer_mode=buffer, value=value)
        for mode, val in product(("int", "ok"), vals):
            yield request(mode, "absent" if mode == "int" else "hook", val, [97])
        for mode, buffer, data in product(("absent", "error", "bad"),
                                          ("absent", "hook", "raises", "bad-return"),
                                          samples):
            yield request(mode, buffer, data=data)
        for data in samples:
            yield request("absent", "view", data=data)
        yield request("absent", "noncontiguous")


def observe(row):
    trace = []
    mode, buffer = row["index_mode"], row["buffer_mode"]
    payload = bytes(row["data"])
    ambient, bad_index, bad_buffer = RuntimeError("ambient"), LookupError("index"), OSError("buffer")
    hay = (bytes if row["hay_kind"] == "bytes" else bytearray)(row["hay"])

    def index(self):
        trace.append(["index"])
        if mode == "error":
            raise bad_index
        return "wrong" if mode == "bad" else row["value"]

    def acquire(self, flags):
        trace.append(["acquire", flags])
        if buffer == "raises":
            raise bad_buffer
        return payload if buffer == "bad-return" else memoryview(payload)

    def release(self, view):
        trace.append(["release", list(view)])

    if mode == "int":
        needle = row["value"]
    elif buffer == "view":
        needle = memoryview(payload)
    elif buffer == "noncontiguous":
        needle = memoryview(b"abcd")[::2]
    else:
        methods = {}
        if mode != "absent":
            methods["__index__"] = index
        if buffer != "absent":
            methods.update(__buffer__=acquire, __release_buffer__=release)
        needle = type("Needle", (), methods)()
    try:
        raise ambient
    except RuntimeError:
        try:
            result = needle in hay
        except (ValueError, TypeError, BufferError, OSError) as exc:
            return [trace, ["raise", type(exc).__name__, exc is bad_buffer,
                            exc.__context__ is ambient]]
        return [trace, ["return", result, sys.exception() is ambient]]
