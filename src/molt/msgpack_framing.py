"""MessagePack container headers for existing encoded executable values."""


def container_header(count: int, *, array: bool) -> bytes:
    """MessagePack fix/16/32 framing; values use the existing C encoder."""
    if count < 16:
        return bytes([(0x90 if array else 0x80) | count])
    if count < 1 << 16:
        return bytes([0xDC if array else 0xDE]) + count.to_bytes(2, "big")
    return bytes([0xDD if array else 0xDF]) + count.to_bytes(4, "big")
