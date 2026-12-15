"""Purpose: a parameter that a closure captures gives its reference to the cell.

Witness for the custody end that `local_bindings.py` emits at MAKE_CELL of a
parameter: the parameter's own reference ends when the cell takes the value.
CPython oracle: MAKE_CELL moves the argument into the cell, so the object dies
when the last holder of the cell (closure or frame) releases it.
"""


class Token:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        print("finalized", self.name)


def capture(token):
    def read():
        return token.name

    return read


reader = capture(Token("closure"))
print("captured", reader())
del reader
print("after closure")


def capture_in_frame(token):
    read = lambda: token.name  # noqa: E731
    print("inside", read())


capture_in_frame(Token("frame"))
print("after frame")
