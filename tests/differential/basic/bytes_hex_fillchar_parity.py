"""Purpose: CPython parity for bytes/bytearray .hex(sep, bytes_per_sep) and the
.center/.ljust/.rjust fillchar validation.

hex: bytes_per_sep==0 means "no grouping" (ungrouped hex, no ValueError); the
bytes_per_sep arg is converted before the separator is validated, so a non-int
bytes_per_sep error wins. fillchar: only bytes/bytearray accepted (memoryview
rejected); a wrong-length fillchar uses the 3.14 long-form message naming the
actual type, the short form on 3.12/3.13 (version-gated).
"""

import sys


def show(label, fn):
    try:
        print(label, "OK", repr(fn()))
    except Exception as e:
        print(label, type(e).__name__, str(e))


# bytes.hex / bytearray.hex / memoryview.hex
show("hex_bps0_bytes", lambda: b"abcd".hex("-", 0))
show("hex_bps0_ba", lambda: bytearray(b"abcd").hex("-", 0))
show("hex_bps0_mv", lambda: memoryview(b"abcd").hex("-", 0))
show("hex_order", lambda: b"abcd".hex(123, "x"))
show("hex_2", lambda: b"abcd".hex("-", 2))
show("hex_neg2", lambda: b"abcd".hex("-", -2))
show("hex_plain", lambda: b"abcd".hex())

# The group length converts before the receiver lends its storage (HF-1665).
grown = bytearray(range(64))


class Grows:
    def __index__(self):
        grown.extend(bytes(100000))
        return 1


digits = grown.hex(":", Grows())
print("hex_index_grows", len(grown), len(digits), digits[:11], digits[-5:], digits == bytes(grown).hex(":"))


class Empties:
    def __index__(self):
        grown.clear()
        return 2


show("hex_index_clears", lambda: grown.hex(":", Empties()))
view = memoryview(bytearray(b"abcd"))


class Writes:
    def __index__(self):
        view[0] = 0
        return 1


class Releases:
    def __index__(self):
        view.release()
        return 1


show("hex_index_writes", lambda: view.hex(":", Writes()))
show("hex_strides", lambda: view[::2].hex(":"))
show("hex_index_releases", lambda: view.hex(":", Releases()))
show("hex_released_order", lambda: view.hex(5, "x"))
show("hex_released_sep", lambda: view.hex(5))


class Sep(str):
    def __len__(self):
        return 1


for sep in (None, 5, "", "xy", "\xe9", "\u20ac", "\ud800", b"\xe9", b"", b"-", bytearray(b"-"), Sep(":-"), Sep("")):
    for value in (b"ab", bytearray(b"ab"), memoryview(b"ab")):
        show("hex_sep " + ascii(sep), lambda: value.hex(sep))
        show("hex_sep0 " + ascii(sep), lambda: value.hex(sep, 0))
for length in (2**31 - 1, -(2**31), 2**31, -(2**31) - 1, 2**80, 1.0):
    show(f"hex_length {length}", lambda: b"abc".hex("-", length))


if sys.version_info >= (3, 13):
    # Before 3.13 the length of the separator can move storage that CPython reads.
    lent = bytearray(b"ab")
    lent_view = memoryview(bytearray(b"ab"))

    class Moves(str):
        def __len__(self):
            lent.extend(bytes(100000))
            return 1

    class Drops(str):
        def __len__(self):
            lent_view.release()
            return 1

    show("hex_len_grows", lambda: lent.hex(Moves("-")))
    show("hex_len_releases", lambda: lent_view.hex(Drops("-")))
    print(len(lent), lent_view.hex())

# .center / .ljust / .rjust fillchar validation
show("center_ba1", lambda: b"abc".center(7, bytearray(b"-")))
show("center_mv", lambda: b"abc".center(7, memoryview(b"-")))
show("ljust_mv", lambda: b"abc".ljust(7, memoryview(b"-")))
show("rjust_int", lambda: b"abc".rjust(7, 5))
show("center_len2_bytes", lambda: b"abc".center(7, b"xy"))
show("ljust_len2_ba", lambda: bytearray(b"abc").ljust(7, bytearray(b"xy")))
