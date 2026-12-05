"""Exact fixed-width integer/byte conversion, excluding argument protocols."""
import json
import sys

capture = globals().get("capture_int_bytes")
minor = sys.version_info.minor


def observe(row, result):
    if capture is not None:
        capture(row, result)
    print(json.dumps(result, sort_keys=True))


for width in (0, 1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 31, 32):
    modulus = 256 ** width
    half = modulus // 2
    values = {
        -modulus - 1, -modulus, -half - 1, -half, -half + 1, -2, -1,
        0, 1, 2, half - 1, half, half + 1, modulus - 1, modulus, modulus + 1,
    }
    if width:
        mixed = sum(((i * 71 + 13) % 256) << (8 * i) for i in range(width))
        values.update((mixed, -mixed))
    for value in sorted(values):
        for order in ("big", "little"):
            for signed in (False, True):
                row = {"kind": "to", "value": value, "width": width, "order": order,
                       "signed": signed, "python_minor": minor}
                try:
                    output = value.to_bytes(width, order, signed=signed)
                except OverflowError as exc:
                    if type(exc) is not OverflowError:
                        raise AssertionError("unexpected integer conversion exception subtype")
                    outcome = {"raise": "OverflowError", "detail": str(exc)}
                else:
                    if type(output) is not bytes or len(output) != width:
                        raise AssertionError("unexpected integer byte result")
                    outcome = {"return": list(output)}
                observe(row, outcome)

for width in (0, 1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 31, 32):
    vectors = {bytes(width), bytes([255]) * width,
               bytes((i * 73 + 11) % 256 for i in range(width))}
    if width:
        for endpoint in (1, 127, 128, 129, 255):
            vectors.update((bytes([endpoint]) + bytes(width - 1),
                            bytes(width - 1) + bytes([endpoint])))
    for data in sorted(vectors):
        for order in ("big", "little"):
            for signed in (False, True):
                row = {"kind": "from", "data": list(data), "order": order, "signed": signed}
                output = int.from_bytes(data, order, signed=signed)
                other = int.from_bytes(bytearray(data), order, signed=signed)
                if type(output) is not int or type(other) is not int or output != other:
                    raise AssertionError("exact bytes and bytearray did not agree")
                observe(row, {"return": output})
