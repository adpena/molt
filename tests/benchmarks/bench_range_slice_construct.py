def main() -> None:
    total = 0
    n = 1000
    i = 0
    while i < 1_000_000:
        r = range(i % 7, n)
        s = slice(i % 5, n)
        total += len(r) + s.start
        i += 1
    print(total)


if __name__ == "__main__":
    main()
