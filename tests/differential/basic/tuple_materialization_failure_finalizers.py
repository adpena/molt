"""Observe temporary iterator and element release after a pull fails."""
import math


def observe(count, consumer):
    log = []
    failure = LookupError("sentinel")

    class Value:
        def __init__(self, index):
            self.index = index

        def __float__(self):
            log.append("float-" + str(self.index))
            return 1.0

        def __del__(self):
            log.append("value-" + str(self.index))

    class WatchedMap(map):
        def __del__(self):
            log.append("iterator")

    class Source:
        def __length_hint__(self):
            log.append("hint")
            return count

        def __iter__(self):
            def produce(index):
                if index == count:
                    raise failure
                return Value(index)

            return WatchedMap(produce, range(count + 1))

    source = Source()
    try:
        if consumer == "tuple":
            tuple(source)
        elif consumer == "dist-left":
            math.dist(source, ())
        elif consumer == "dist-right":
            math.dist((), source)
        else:
            raise AssertionError("unknown consumer")
    except LookupError as error:
        if error is not failure:
            raise
        log.append("raised")
    else:
        raise AssertionError("failure was swallowed")
    return log


if __name__ == "__main__":
    for operation in ("tuple", "dist-left", "dist-right"):
        for length in (0, 1, 7, 8, 9, 16):
            print(operation, length, " ".join(observe(length, operation)))
