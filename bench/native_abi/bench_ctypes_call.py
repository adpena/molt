"""Count one capability-gated ctypes.CDLL outbound call per iteration."""

from __future__ import annotations

import ctypes
import sys


def run(library: ctypes.CDLL, n: int) -> int:
    step = library.abi_probe_step_u16
    step.argtypes = [ctypes.c_ulong]
    step.restype = ctypes.c_ulong
    total = 0
    for i in range(n):
        total += step(i & 65535)
    return total


def check_missing_symbol(library: ctypes.CDLL) -> None:
    try:
        library.abi_probe_deliberately_missing_symbol
    except AttributeError:
        print("rejected")
    else:
        raise AssertionError("ctypes accepted a symbol absent from the fixture library")


def main() -> None:
    assert ctypes.sizeof(ctypes.c_ulong) == 8
    library = ctypes.CDLL(sys.argv[1])
    if sys.argv[2] == "--negative":
        check_missing_symbol(library)
    else:
        print(run(library, int(sys.argv[2])))


if __name__ == "__main__":
    main()
