"""Purpose: the vector code of `hexlify`, `hex` and `unhexlify` gives the text
of its definition, on each processor that compiles one (HF-1647).

No cargo test runs on WASM, so the command `wasm.test.runtime-import-conformance`
runs this program there and on x86_64.
"""

import binascii

DIGITS = "0123456789abcdef"
VALUES = bytes(i * 91 & 0xFF for i in range(256))


def scalar(data):
    return "".join([DIGITS[byte >> 4] + DIGITS[byte & 15] for byte in data])


for start in range(0, 256, 16):
    for length in range(66):
        data = (VALUES + VALUES)[start : start + length]
        text = scalar(data)
        results = (
            data.hex(),
            binascii.hexlify(data).decode(),
            binascii.unhexlify(text),
            binascii.unhexlify(text.upper()),
        )
        if results != (text, text, data, data):
            print("differs", start, length, results)

text = bytearray(scalar(VALUES[:33]).encode())
for at in range(len(text)):
    digit = text[at]
    accepted = []
    for byte in range(256):
        text[at] = byte
        try:
            binascii.unhexlify(text)
        except binascii.Error:
            continue
        accepted.append(byte)
    text[at] = digit
    if bytes(accepted) != b"0123456789ABCDEFabcdef":
        print("accepts", at, accepted)
print("done")
