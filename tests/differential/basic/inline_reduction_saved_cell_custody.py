"""Purpose: any()/all() over a generator keeps the enclosing cell's value alive.

Witness for the custody end that `call_reductions.py` emits after the inline
any()/all() lowering restores a cell whose name the generator's target reuses.
CPython oracle: the generator has its own scope, so the enclosing value stays
bound and dies only when its cell is released.
"""


class Token:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        print("finalized", self.name)


def scope():
    item = Token("outer")
    read = lambda: item.name  # noqa: E731
    found = any(item.name == "b" for item in (Token("a"), Token("b")))
    print("any", found, read())
    every = all(item.name != "z" for item in (Token("c"),))
    print("all", every, read())
    del read
    print("reader deleted")


scope()
print("scope done")
