"""A counted loop over two parameter bounds: `range(a, b)` over proven ints."""

import sys


def main(a: int, b: int) -> None:
    total = 0
    for i in range(a, b):
        total += i
    print(total)


if __name__ == "__main__":
    main(int(sys.argv[1]) if len(sys.argv) > 1 else 0, 10_000_000)
