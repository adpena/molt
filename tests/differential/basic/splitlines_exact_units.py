"""Exact string and binary line terminators, result kind, and first-line identity."""

CASES = [
    ("str", [65, 66], False),
    ("str", [65, 66, 13, 10], True),
    ("str", [65, 66, 13, 10], False),
    ("str", [13, 10, 10, 28, 133, 8232, 8233, 66], False),
    ("str", [0xD800, 10, 0xDC00], True),
    ("str", [0xD800, 65], False),
    ("str", [], True),
    ("bytes", [65, 66], False),
    ("bytes", [65, 66, 13, 10], True),
    ("bytes", [65, 11, 12, 28, 133, 13, 10, 66, 10], False),
    ("bytearray", [65, 66], False),
    ("bytearray", [65, 66, 13, 10], True),
    ("bytearray", [13, 10, 10], False),
]


def observe(kind, units, keep):
    if kind == "str":
        source = "".join(chr(x) for x in units)
    elif kind == "bytes":
        source = bytes(units)
    else:
        source = bytearray(units)
    result = source.splitlines(keep)
    rows = [[type(value).__name__, [ord(x) for x in value] if kind == "str" else list(value)]
            for value in result]
    return [rows, bool(result) and result[0] is source]


for case in CASES:
    print(observe(*case))
