"""`hex` converts its group size before it reads the bytes."""


class Size:
    def __init__(self, action, size=1):
        self.action = action
        self.size = size

    def __index__(self):
        self.action()
        return self.size


def show(label, call):
    try:
        print(label, repr(call()))
    except Exception as error:
        print(label, type(error).__name__, error)


def grow(data):
    data.extend(b"\xff" * 4096)
    del data[2:-2]


for length in (3, 40, 5000):
    data = bytearray(b"\xab" * length)
    show(f"clear {length}", lambda: data.hex("-", Size(data.clear)))
    data = bytearray(b"\xcd" * length)
    show(f"grow {length}", lambda: data.hex("-", Size(lambda: grow(data), 2)))
    data = bytearray(b"\xab" * length)
    show(f"no separator {length}", lambda: data.hex(bytes_per_sep=Size(data.clear)))

data = bytearray(b"\x01\x02\x03\x04")
show("bad separator", lambda: data.hex("--", Size(data.clear)))
print(data)

data = bytearray(b"\x01\x02\x03\x04")
view = memoryview(data)
show("write", lambda: view.hex("-", Size(lambda: data.__setitem__(0, 0xEE))))
show("write, stride", lambda: view[::2].hex("-", Size(lambda: data.__setitem__(2, 0xDD))))
show("release", lambda: view.hex("-", Size(view.release)))
view = memoryview(data)
show("release, bad separator", lambda: view.hex("--", Size(view.release)))
