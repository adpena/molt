"""A versioned loop must keep its inlined activation's stack identity."""


class Counter:
    def step(self, i):
        return i + 1

    def run(self, n):
        total = 0
        i = 0
        while i < n:
            total += self.step(i)
            i += 1
        return total


def main():
    print(Counter().run(4))


main()
