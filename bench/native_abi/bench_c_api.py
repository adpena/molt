"""Count one source-built C-API extension call per loop iteration."""

import sys

from abi_probe._native import step


def run(n: int) -> int:
    total = 0
    for i in range(n):
        total += step(i & 65535)
    return total


def check_rejected_input() -> None:
    for value in (-1, 4294967297):
        try:
            step(value)
        except ValueError:
            pass
        else:
            raise AssertionError("extension accepted an out-of-range integer")
    try:
        step(1 << 80)
    except OverflowError:
        print("rejected")
    else:
        raise AssertionError("extension accepted overflowing signed long input")


if sys.argv[1] == "--negative":
    check_rejected_input()
else:
    print(run(int(sys.argv[1])))
