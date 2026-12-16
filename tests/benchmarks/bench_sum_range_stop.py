"""A counted loop whose stop is a parameter: `range(n)` over a proven int."""

import sys


def main(n: int) -> None:
    total = 0
    for i in range(n):
        total += i
    print(total)


if __name__ == "__main__":
    main(int(sys.argv[1]) if len(sys.argv) > 1 else 10_000_000)
