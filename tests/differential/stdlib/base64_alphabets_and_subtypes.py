"""Purpose: the base64 encoders, and which methods of a subtype the module calls."""

import base64
import warnings

DATA = (b"", b"f", b"fo", b"foo", b"    ", b"\0\0\0\0", b"\xfb\xff\xfe", bytes(range(64)))
DECODERS = (
    ("b64decode", b"aGk="),
    ("standard_b64decode", b"aGk="),
    ("urlsafe_b64decode", b"aGk="),
    ("b32decode", b"NBUQ===="),
    ("b32hexdecode", b"D1KG===="),
    ("b16decode", b"6869"),
    ("a85decode", b"BP@"),
    ("b85decode", b"XlV"),
)


def shape(error):
    if error is None:
        return None
    return type(error).__name__, str(error), shape(error.__cause__), shape(error.__context__)


def show(label, call):
    with warnings.catch_warnings(record=True) as seen:
        warnings.simplefilter("always")
        try:
            result = call()
        except Exception as error:
            result = shape(error)
    print(label, result, [w.category.__name__ for w in seen])


for name in ("b64", "standard_b64", "urlsafe_b64", "b32", "b32hex", "b16", "a85", "b85", "z85"):
    encode = getattr(base64, name + "encode", None)
    decode = getattr(base64, name + "decode", None)
    if encode is None:  # z85 is new in 3.13.
        print(name, "absent")
        continue
    for data in DATA:
        text = encode(data)
        show(f"{name} {len(data)}", lambda: (text, decode(text) == data))

show("b32 map", lambda: base64.b32decode(b"ORSXG5A=".replace(b"O", b"0"), map01="L"))
show("b32 fold", lambda: base64.b32decode(b"orsxg5a=", casefold=True))
show("b16 fold", lambda: base64.b16decode(b"6a", casefold=True))
show("b16 case", lambda: base64.b16decode(b"6a"))
show("a85 wrap", lambda: base64.a85encode(b"hello world", wrapcol=5))
show("a85 adobe", lambda: base64.a85encode(b"hello world", adobe=True))
show("a85 adobe back", lambda: base64.a85decode(base64.a85encode(b"hi", adobe=True), adobe=True))
show("a85 spaces", lambda: base64.a85encode(b"    ", foldspaces=True))
show("lines", lambda: base64.encodebytes(bytes(range(120))))
show("lines back", lambda: base64.decodebytes(base64.encodebytes(bytes(range(120)))) == bytes(range(120)))
for alphabet in ("-_", [45, 95], 1, b"-", b"++", bytearray(b"-_")):
    show(f"alphabet {alphabet!r}", lambda: base64.b64encode(b"\xfb\xff", alphabet))
show("alphabet twice", lambda: base64.b64decode(b"AAAA", b"AA"))

for name, encoded in DECODERS:
    decode = getattr(base64, name)
    for kind, returned in {
        "bytes": encoded,
        "none": None,
        "int": 7,
        "str": encoded.decode(),
        "list": list(encoded),
        "view": memoryview(encoded),
    }.items():
        events = []

        class Text(str):
            def encode(self, *arguments):
                events.append(("encode", arguments))
                return returned

        show(f"{name} text {kind}", lambda: decode(Text("ignored")))
        print("   ", events)
    for base in (bytes, bytearray):
        events = []

        class Data(base):
            def __len__(self):
                events.append("len")
                return super().__len__()

            def __getitem__(self, index):
                events.append(("getitem", repr(index)))
                return super().__getitem__(index)

            def translate(self, *arguments):
                events.append("translate")
                return super().translate(*arguments)

            def rstrip(self, *arguments):
                events.append("rstrip")
                return super().rstrip(*arguments)

        show(f"{name} {base.__name__}", lambda: decode(Data(encoded)))
        print("   ", events)


class Lines(bytes):
    def __len__(self):
        events.append("len")
        return super().__len__()

    def __getitem__(self, index):
        events.append(("getitem", repr(index)))
        return b"different"


class Meta(type):
    def __eq__(self, other):
        raise AssertionError("a class was compared")

    __hash__ = type.__hash__


class Buffer(metaclass=Meta):
    def __buffer__(self, flags):
        return memoryview(b"aGk=")


events = []
show("lines of a subtype", lambda: base64.encodebytes(Lines(b"input")))
print("   ", events)
show("buffer", lambda: base64.b64decode(Buffer()))
