"""Purpose: a size-dependent allocation (verified-subset contract, "Allocation
failure") raises MemoryError before it allocates, as CPython does, and the
program goes on: bytearray(n) and sequence repetition by a run-time count."""

import sys


def attempt(label, make):
    try:
        make()
    except MemoryError:
        print(label, "MemoryError")
    except OverflowError:
        print(label, "OverflowError")
    else:
        print(label, "allocated")


# The largest size an index can hold: no target can allocate it, and
# CPython refuses it with MemoryError on 32- and 64-bit builds alike.
huge = sys.maxsize
attempt("bytearray", lambda: bytearray(huge))
attempt("list repeat", lambda: [0] * huge)
attempt("tuple repeat", lambda: (0,) * huge)
attempt("bytes repeat", lambda: b"x" * huge)
attempt("str repeat", lambda: "x" * huge)
# An empty source repeated by any count is empty at once: nothing to allocate.
for label, empty in (("tuple", ()), ("list", []), ("bytearray", bytearray()),
                     ("bytes", b""), ("str", "")):
    print(label, "empty repeat", empty * huge == empty)
grown_list, grown_bytes = [], bytearray()
grown_list *= huge
grown_bytes *= huge
print("empty in-place repeat", len(grown_list), len(grown_bytes))
# A fixed literal right after a failed sized one is an ordinary object.
pair = (huge, None)
print(pair[0] == huge, len([pair, pair]))


hash_failure = MemoryError("dict key callback")


class FailingKey:
    def __hash__(self):
        raise hash_failure


try:
    {FailingKey(): 1}
except MemoryError as caught:
    print("dict key callback", caught is hash_failure)
