"""Purpose: every binascii function with each of its arguments (HF-1647).

Python 3.15 adds the base32, base85 and Ascii85 functions, the alphabets and the
decoder options. The `hex` methods share the grouping code of `hexlify`.
"""

import binascii
import sys
import warnings

NEW = sys.version_info >= (3, 15)


def show(label, call):
    try:
        print(label, repr(call()))
    except Exception as error:
        print(label, type(error).__name__, error)


class Index:
    def __init__(self, value):
        self.value = value

    def __index__(self):
        return self.value


class Flag:
    def __init__(self, name):
        self.name = name

    def __bool__(self):
        print("bool", self.name)
        return True


class Text(str):
    pass


class Octets(bytes):
    pass


class Samples:
    """Short byte strings over an alphabet, the same on each run."""

    def __init__(self, seed):
        self.state = seed

    def below(self, limit):
        self.state = (self.state * 1103515245 + 12345) & 0x7FFFFFFF
        return (self.state >> 8) % limit

    def take(self, alphabet, limit):
        return bytes(alphabet[self.below(len(alphabet))] for _ in range(self.below(limit)))


class Digest:
    """One number for the results of many calls."""

    def __init__(self):
        self.value = 0
        self.errors = 0

    def add(self, call):
        try:
            result = call()
        except ValueError as error:
            self.errors += 1
            result = str(error).encode()
        self.value = binascii.crc32(result + b"|", self.value)

    def show(self, label):
        print(label, self.value, self.errors)


print([name for name in dir(binascii) if not name.startswith("_")])

# Argument binding.
show("a2b_base64 none", lambda: binascii.a2b_base64())
show("a2b_base64 two", lambda: binascii.a2b_base64(b"", True))
show("a2b_base64 name", lambda: binascii.a2b_base64(data=b""))
show("a2b_base64 unknown", lambda: binascii.a2b_base64(b"", other=1))
show("b2a_base64 two", lambda: binascii.b2a_base64(b"", False))
show("b2a_base64 str", lambda: binascii.b2a_base64("a"))
show("a2b_hex none", lambda: binascii.a2b_hex())
show("unhexlify two", lambda: binascii.unhexlify(b"", b""))
show("hexlify name", lambda: binascii.hexlify(data=b"ab", sep="-"))
show("hexlify four", lambda: binascii.hexlify(b"", "-", 1, 2))
show("b2a_hex none", lambda: binascii.b2a_hex())
show("a2b_qp name", lambda: binascii.a2b_qp(data=b"a_b", header=True))
show("b2a_qp five", lambda: binascii.b2a_qp(b"", 1, 1, 1, 1))
show("a2b_uu name", lambda: binascii.a2b_uu(data=b""))
show("b2a_uu two", lambda: binascii.b2a_uu(b"", True))
show("crc32 three", lambda: binascii.crc32(b"", 0, 0))
show("crc32 name", lambda: binascii.crc32(b"", value=1))
show("crc_hqx one", lambda: binascii.crc_hqx(b""))

# A flag converts after the data, in the order of the parameters.
show("strict flag", lambda: binascii.a2b_base64(b"YQ==", strict_mode=Flag("strict")))
show("data first", lambda: binascii.b2a_base64(1, newline=Flag("newline")))
show(
    "qp flags",
    lambda: binascii.b2a_qp(
        b"a \n_", header=Flag("header"), istext=Flag("istext"), quotetabs=Flag("quotetabs")
    ),
)

# base64 as each version has it.
for newline in (True, False, 0, "yes"):
    show("b2a_base64", lambda: binascii.b2a_base64(b"abcd", newline=newline))
for data in (b"", b"=", b"Y=Y", b"Y==Y", b"YQ", b"YQ=", b"YQ==", b"YQ==YQ==", b"Y Q = =", b"YQ=a="):
    for strict in (False, True):
        show((data, strict), lambda: binascii.a2b_base64(data, strict_mode=strict))
show("a2b_base64 str", lambda: binascii.a2b_base64("YWJj"))
show("a2b_base64 not ascii", lambda: binascii.a2b_base64("\xe9"))

samples, digest = Samples(1), Digest()
for _ in range(1500):
    data = samples.take(b"AQYz=/ +\n-", 14)
    digest.add(lambda: binascii.a2b_base64(data))
    digest.add(lambda: binascii.a2b_base64(data, strict_mode=True))
digest.show("base64")

# Hexadecimal text.
for text in (b"", b"616", b"6g", b"6g1", "6162", "61 62", b"AbCd" * 20):
    show(("a2b_hex", text), lambda: binascii.a2b_hex(text))
    show(("unhexlify", text), lambda: binascii.unhexlify(text))
for size in (-8, -6, -2, -1, 0, 1, 2, 3, 6, 7, 8, Index(2), True, 1.0, "2"):
    label = size if isinstance(size, (int, float, str)) else "index"
    show(("hexlify", label), lambda: binascii.hexlify(b"abcdefg", "-", size))
    show(("bytes", label), lambda: b"abcdefg".hex("-", size))
    show(("bytearray", label), lambda: bytearray(b"abcdefg").hex("-", size))
    show(("memoryview", label), lambda: memoryview(b"abcdefg").hex("-", size))
# Past the C type of every target: an int before 3.15, then a Py_ssize_t.
for wide in (2**63, -(2**63) - 1):
    show(("wide", wide), lambda: binascii.hexlify(b"abc", "-", wide))
    show(("wide hex", wide), lambda: b"abc".hex("-", wide))
    show(("no sep", wide), lambda: binascii.hexlify(b"abc", bytes_per_sep=wide))
for sep in (":", b":", Text(":"), Octets(b":"), "", b"", "ab", "\xe9", b"\xe9", "\u20ac"):
    show(("sep", sep), lambda: binascii.hexlify(b"abc", sep))
    show(("sep hex", sep), lambda: b"abc".hex(sep))
for sep in (None, 1, [1], [], bytearray(b":")):
    show(("kind", sep), lambda: binascii.hexlify(b"", sep))
    show(("kind hex", sep), lambda: b"".hex(sep))
show("size before sep", lambda: binascii.hexlify(b"", "ab", "x"))

# Quoted-printable text.
for data in (b"=", b"a=", b"a=\nb", b"a=\r\nb", b"a=\rb\nc", b"==41", b"=4", b"=4g", b"=41_=5f", b"a_b"):
    for header in (False, True):
        show((data, header), lambda: binascii.a2b_qp(data, header))
for data in (b".", b".\n", b"..\n", b"a.\n", b"a \n", b"a\t\r\n", b"a ", b"\r", b"a\rb", b"_ =\x7f\xff\0", b"x" * 80):
    for quotetabs, istext, header in ((0, 1, 0), (1, 1, 0), (0, 0, 0), (0, 1, 1), (1, 0, 1)):
        show(
            (data, quotetabs, istext, header),
            lambda: binascii.b2a_qp(data, quotetabs, istext, header),
        )
digest = Digest()
for turn in range(600):
    data = samples.take(b"aZ =.\t\r\n_\0\xff0A" if turn % 2 else b"ab \n", 200)
    header = turn % 3 == 0
    digest.add(lambda: binascii.a2b_qp(data, header=header))
    digest.add(lambda: binascii.b2a_qp(data, header=header))
    digest.add(lambda: binascii.b2a_qp(data, quotetabs=True, istext=False))
digest.show("qp")

# Uuencoded lines.
for data in (b"", b"a", b"\0\0\0", b"abcd", bytes(45), bytes(46)):
    for backtick in (False, True):
        show((data, backtick), lambda: binascii.b2a_uu(data, backtick=backtick))
for line in (b"", b" ", b"`", b"!80  ", b"!80``", b"#86)C\n", b"#86)Cxx", b"#8\x016)C"):
    show(("a2b_uu", line), lambda: binascii.a2b_uu(line))

# Checksums: an int of any size, modulo 2**32 or 2**16.
with warnings.catch_warnings(record=True) as caught:
    warnings.simplefilter("always")
    for value in (0, -1, 2**32 - 1, 2**32, -(2**31) - 1, 2**70, Index(7), True, 1.0, None, "1"):
        label = "index" if isinstance(value, Index) else value
        show(("crc32", label), lambda: binascii.crc32(b"ab", value))
        show(("crc_hqx", label), lambda: binascii.crc_hqx(b"ab", value))
print([(item.category.__name__, str(item.message)) for item in caught])

if NEW:
    for name in dir(binascii):
        if name.endswith("_ALPHABET"):
            print(name, getattr(binascii, name))

    IGNORED = (b"", b"=", b" \n", b"=-A")
    STANDARD = bytearray(binascii.BASE64_ALPHABET)

    # base64 with the options of 3.15.
    show("b2a unpadded", lambda: binascii.b2a_base64(b"a", padded=False))
    show("b2a urlsafe", lambda: binascii.b2a_base64(b"\xff\xfe", alphabet=binascii.URLSAFE_BASE64_ALPHABET))
    show("b2a buffer", lambda: binascii.b2a_base64(b"ab", alphabet=STANDARD))
    show("b2a short", lambda: binascii.b2a_base64(b"", alphabet=b"abc"))
    show("b2a text", lambda: binascii.b2a_base64(b"", alphabet="abc"))
    show("b2a none", lambda: binascii.b2a_base64(b"", alphabet=None))
    for width in (0, 1, 4, 7, 8, Index(5), True, -1, 2**64, 1.0, "4"):
        label = "index" if isinstance(width, Index) else width
        show(("wrapcol", label), lambda: binascii.b2a_base64(b"abcdefghi", wrapcol=width))
    show("a2b urlsafe", lambda: binascii.a2b_base64(b"__7-", alphabet=binascii.URLSAFE_BASE64_ALPHABET))
    show("a2b subclass", lambda: binascii.a2b_base64(b"YWJj", alphabet=Octets(STANDARD)))
    show("a2b bytearray", lambda: binascii.a2b_base64(b"", alphabet=STANDARD))
    show("a2b none", lambda: binascii.a2b_base64(b"", alphabet=None))
    show("a2b short", lambda: binascii.a2b_base64(b"", alphabet=b"abc"))
    show("a2b ignore text", lambda: binascii.a2b_base64(b"", ignorechars="a"))
    show("a2b order", lambda: binascii.a2b_base64(b"", alphabet=b"abc", canonical=Flag("canonical")))
    for ignored in IGNORED:
        for data in (b"YQ==", b"YQ", b"Y-Q=\n=", b"=YQ==", b"YR=="):
            show((ignored, data), lambda: binascii.a2b_base64(data, ignorechars=ignored))
    show("canonical", lambda: binascii.a2b_base64(b"YR==", canonical=True))

    # The functions of 3.15, by name and by keyword.
    show("b2a_base32", lambda: binascii.b2a_base32(b"abcdef", padded=False, wrapcol=8))
    show("b2a_base32 hex", lambda: binascii.b2a_base32(b"abc", alphabet=binascii.BASE32HEX_ALPHABET))
    show("b2a_base32 short", lambda: binascii.b2a_base32(b"abc", alphabet=b"a"))
    show("a2b_base32", lambda: binascii.a2b_base32("MFRGG==="))
    show("a2b_base32 lower", lambda: binascii.a2b_base32(b"mfrgg==="))
    show("a2b_base32 bytearray", lambda: binascii.a2b_base32(b"", alphabet=bytearray(32)))
    show("b2a_base85", lambda: binascii.b2a_base85(b"abcdef", pad=True, wrapcol=6))
    show("b2a_base85 z85", lambda: binascii.b2a_base85(b"abcdef", alphabet=binascii.Z85_ALPHABET))
    show("a2b_base85", lambda: binascii.a2b_base85(b"VPaz"))
    show("a2b_base85 over", lambda: binascii.a2b_base85(b"VPaz=~~~~~"))
    show("a2b_base85 alphabet", lambda: binascii.a2b_base85(b"", alphabet=1))
    show("b2a_ascii85", lambda: binascii.b2a_ascii85(b"abcd    \0\0\0\0", foldspaces=True, adobe=True, wrapcol=1))
    show("b2a_ascii85 pad", lambda: binascii.b2a_ascii85(b"\0", pad=True))
    show("a2b_ascii85", lambda: binascii.a2b_ascii85(b"<~@:E_Wyz~>", adobe=True, foldspaces=True))
    show("a2b_ascii85 end", lambda: binascii.a2b_ascii85(b"<~@:E_W", adobe=True))
    show("a2b_ascii85 high", lambda: binascii.a2b_ascii85(b"\xff"))
    show("a2b_ascii85 zero", lambda: binascii.a2b_ascii85(b"!!!!!", canonical=True))
    show("unhexlify ignore", lambda: binascii.unhexlify(b"61:62", ignorechars=b":"))
    show("a2b_hex odd", lambda: binascii.a2b_hex(b"61:6", ignorechars=b":"))

    digests = [Digest() for _ in range(9)]
    EVERY = bytes(range(256))
    for turn in range(900):
        ignored = IGNORED[samples.below(4)]
        padded, canonical = samples.below(3) > 0, samples.below(2) > 0
        strict, folded = samples.below(2) > 0, samples.below(2) > 0
        width = (0, 1, 2, 3, 5, 8, 9, 60)[samples.below(8)]
        data = samples.take(b"ABEIMQYaz=7 \n-/", 20)
        digests[0].add(lambda: binascii.a2b_base64(data, strict_mode=strict, padded=padded, ignorechars=ignored, canonical=canonical))
        data = samples.take((b"ABEIMQY7= \n-", b"AE=", b"AAAAEIM7")[turn % 3], 20)
        digests[1].add(lambda: binascii.a2b_base32(data, padded=padded, ignorechars=ignored, canonical=canonical))
        data = samples.take((b'0Az~|}{ \n"', b"0", b"0123~")[turn % 3], 14)
        digests[2].add(lambda: binascii.a2b_base85(data, ignorechars=ignored, canonical=canonical))
        data = samples.take((b"!zy +s8W-\nv\xff", b'!"z', b'!s8W-!"#')[turn % 3], 14)
        digests[3].add(lambda: binascii.a2b_ascii85(data, foldspaces=folded, ignorechars=ignored, canonical=canonical))
        digests[3].add(lambda: binascii.a2b_ascii85(b"<~" + data + b"~>", adobe=True, ignorechars=ignored))
        data = samples.take(b"0aF9 x", 9)
        digests[4].add(lambda: binascii.a2b_hex(data, ignorechars=ignored))
        data = samples.take((b"\0", b" ", b"\0\0\0 ", EVERY)[turn % 4], 30)
        digests[5].add(lambda: binascii.b2a_base64(data, padded=padded, wrapcol=width, newline=folded, alphabet=binascii.CRYPT_ALPHABET))
        digests[6].add(lambda: binascii.b2a_base32(data, padded=padded, wrapcol=width))
        digests[7].add(lambda: binascii.b2a_base85(data, pad=padded, wrapcol=width))
        digests[8].add(lambda: binascii.b2a_ascii85(data, foldspaces=folded, wrapcol=width, pad=padded, adobe=strict))
    for number, digest in enumerate(digests):
        digest.show(number)
