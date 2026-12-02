"""Count one C-to-Python callback per successful iteration."""

import sys

from abi_probe._native import call_step


def step(value: int) -> int:
    if value == 123456:
        raise ValueError("callback rejected input")
    return value * 13 + 17


def run(n: int) -> int:
    total = 0
    for i in range(n):
        total += call_step(step, (i & 65535) - 32768)
    return total


if sys.argv[1] == "--negative":
    if call_step(step, 4294967297) != 55834574878:
        raise AssertionError(
            "C call truncated the positive callback argument or result"
        )
    if call_step(step, -4294967297) != -55834574844:
        raise AssertionError(
            "C call truncated the negative callback argument or result"
        )
    try:
        call_step(step, 123456)
    except ValueError as error:
        if str(error) != "callback rejected input":
            raise
        print("rejected")
    else:
        raise AssertionError("C call swallowed callback error")
else:
    print(run(int(sys.argv[1])))
