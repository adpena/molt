"""Purpose: an exception out of a generator expression under any() or all()
keeps the expression's frame until the traceback goes.

CPython attaches the generator frame to the traceback. The frame clears when
the except clause drops the exception, after the handler body runs, so
"caught" prints before either finalizer (3.13: a, b; 3.14 and 3.15: b, a,
the frame clear direction). Molt removes the frame for any() and all() and
releases its references on the exception edge, before the handler runs.
"""
# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1204 expect_molt_returncode=0 expect_molt_stdout_sha256=5242ffa4baf2f43035d8209ed0de0a6386b3a2bdd8d1c8d0be1457de0d619525


class T:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        print("  finalized", self.name)


class Stop(Exception):
    pass


def stop_at_b(x):
    if x.name == "b":
        raise Stop
    return x.name == "z"


print("any-raise")
try:
    any(stop_at_b(x) for x in (T("a"), T("b")))
except Stop:
    print("caught")

print("all-raise")
try:
    all(not stop_at_b(x) for x in (T("a"), T("b")))
except Stop:
    print("caught")

print("end")
