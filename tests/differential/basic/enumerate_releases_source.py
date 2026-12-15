"""Purpose: an enumerate object releases its source when it dies.

CPython's enumerate holds one reference to the source iterator; when the
enumerate object dies, the list iterator and then the list die, and the list
releases its items last to first (b, a). Molt never finalizes the items, with
or without a step taken (3.13 and 3.15, Cranelift and LLVM).
"""
# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1207 expect_molt_returncode=0 expect_molt_stdout_sha256=805547d1262dbaf29e396e6acd0237b1bad069f220b8df5673abe8236acf9bc4


class T:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        print("  finalized", self.name)


def unstepped():
    it = enumerate([T("a"), T("b")])
    print("made")
    del it
    print("after del")


def stepped():
    it = enumerate([T("a"), T("b")])
    pair = next(it)
    del pair
    print("after next")
    del it
    print("after del")


print("unstepped")
unstepped()
print("stepped")
stepped()
print("end")
