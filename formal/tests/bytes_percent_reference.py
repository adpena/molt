"""Observe binary payload admission and effects before precision truncation."""
from itertools import product


def cases():
    return product(
        ("bytes-subclass", "bytearray-subclass", "both-good", "both-bad",
         "both-raises", "buffer", "unsupported"),
        ("bytes", "bytearray"), ("b", "s"), ("all", "0", "2"),
    )


def observe(operand, receiver, conversion, precision):
    effects = []
    fault = RuntimeError("bytes conversion")

    class Buffer:
        def __buffer__(self, flags):
            effects.append("buffer")
            return memoryview(b"RAW")

        def __release_buffer__(self, view):
            effects.append("release")

    class Both(Buffer):
        def __bytes__(self):
            effects.append("bytes")
            if operand == "both-raises":
                raise fault
            return b"CONV" if operand == "both-good" else bytearray(b"BAD")

    class StoredBytes(bytes, Both):
        pass

    class StoredBytearray(bytearray, Both):
        pass

    source = {
        "bytes-subclass": lambda: StoredBytes(b"RAW"),
        "bytearray-subclass": lambda: StoredBytearray(b"RAW"),
        "both-good": Both, "both-bad": Both, "both-raises": Both,
        "buffer": Buffer, "unsupported": object,
    }[operand]()
    fmt = ("%" + ("" if precision == "all" else "." + precision) + conversion).encode()
    if receiver == "bytearray":
        fmt = bytearray(fmt)
    try:
        value = fmt % source
    except (RuntimeError, TypeError) as exc:
        return [effects, ["error", type(exc).__name__, exc is fault]]
    return [effects, ["return", type(value).__name__, list(value)]]
