"""Observe fromhex versioned diagnostics and buffer/constructor custody."""


def observe(label, receiver_kind, input_kind, raw):
    events = []
    original = RuntimeError("buffer callback failed")

    class S(str):
        def __len__(self):
            events.append("str.len")
            return 0

        def __getitem__(self, key):
            events.append("str.getitem")
            return "x"

    class Provider:
        def __buffer__(self, flags):
            events.append(f"acquire:{flags}")
            if input_kind == "provider_raises":
                raise original
            return memoryview(raw)

        def __release_buffer__(self, view):
            events.append("release")

    class B(bytes):
        def __new__(cls, value):
            events.append("new:" + type(value).__name__)
            return super().__new__(cls, value)

    class A(bytearray):
        def __new__(cls, value):
            events.append("new:" + type(value).__name__)
            return super().__new__(cls, value)

        def __init__(self, value):
            events.append("init:" + type(value).__name__)
            super().__init__(value)

    class Raises(bytearray):
        def __new__(cls, value):
            events.append("new:" + type(value).__name__)
            raise original

    receiver = {"bytes": bytes, "bytearray": bytearray, "B": B, "A": A, "raises": Raises}[receiver_kind]
    if input_kind == "str":
        arg = raw
    elif input_kind == "str_sub":
        arg = S(raw)
    elif input_kind == "bytes":
        arg = raw
    elif input_kind in ("provider", "provider_raises"):
        arg = Provider()
    elif input_kind == "noncontiguous":
        arg = memoryview(raw)[::2]
    else:
        arg = memoryview(raw)
        arg.release()
    geometry = (
        receiver_kind,
        input_kind,
        type(arg).__name__,
        tuple(map(ord, raw)) if isinstance(raw, str) else tuple(raw),
    )
    try:
        value = receiver.fromhex(arg)
    except Exception as exc:
        if type(exc) not in (ValueError, TypeError, BufferError, RuntimeError):
            raise
        print(label, (geometry, events, type(exc).__name__, str(exc), exc is original, None, None))
    else:
        print(label, (geometry, events, None, None, False, type(value).__name__, list(value)))


observe("space-and-subclass-hooks", "B", "str_sub", "\tA8\vAb\f")
observe("intrabyte-whitespace", "bytes", "str", "A\tB")
observe("wide-before-grammar", "bytes", "str", "xé")
observe("dangling-nibble", "bytearray", "str", "A")
observe("bytes-admission", "bytes", "bytes", b"12")
observe("provider-before-constructor", "A", "provider", b"AB")
observe("provider-after-bad-grammar", "A", "provider", b"ZZ")
observe("provider-original-exception", "B", "provider_raises", b"")
observe("constructor-original-exception", "raises", "str", "AB")
observe("noncontiguous-buffer", "bytes", "noncontiguous", b"A0B0")
observe("released-buffer", "bytes", "released", b"AB")
