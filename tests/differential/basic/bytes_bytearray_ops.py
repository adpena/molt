"""Purpose: differential coverage for bytes bytearray ops."""

b = bytes.fromhex("00 ff")
print(b.hex())

ba = bytearray(b"abc")
ba[0] = ord("z")
print(bytes(ba).decode())

trans = bytes.maketrans(b"abc", b"xyz")
print(b"cab".translate(trans))
print(bytes.fromhex("61 62 63"))

def counted_fill():
    size = 16
    data = bytearray(size)
    i = 0
    while i < size:
        data[i] = 97
        i += 1
    data[-1] = 98
    payload = bytes(data)
    return payload.find(b"aaaa"), payload[0], payload[14], payload[15], i


print(counted_fill())
