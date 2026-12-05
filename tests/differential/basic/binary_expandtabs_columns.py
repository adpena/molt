"""Check binary expandtabs without decoding the input or assuming bytearray aliasing."""
import json

capture = globals().get("capture_expandtabs")
sizes = (-64, -1, 0, 1, 2, 3, 4, 8, 64)
samples = (
    b"", b"plain", b"\t", b"\t\t", b"abc\tX",
    b"abcd\tX", b"A\n\tB\r\tC", b"\r\n\t",
    b"\x00\x0b\x0c\x1c\x1d\x1e\x85\xff\tX",
    b"\xc3\xa9\tX", b"a\rabc\tX", b"a" * 63 + b"\t",
)
for kind in (bytes, bytearray):
    for data in samples:
        for size in sizes:
            value = kind(data)
            result = value.expandtabs(size)
            if type(result) is not kind or value != data:
                raise AssertionError("expandtabs changed receiver or result kind")
            row = {"kind": kind.__name__, "data": list(data), "tabsize": size}
            outcome = {"kind": type(result).__name__, "data": list(result)}
            if capture is not None:
                capture(row, outcome)
            print(json.dumps(outcome, sort_keys=True))
