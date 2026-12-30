"""Purpose: an exception from a callback of a native call reaches its handler."""

from functools import reduce


class Stop(Exception):
    def describe(self):
        return "handled"


def fail(*values):
    raise Stop()


values = [2, 1]
for run in (
    lambda: sorted(values, key=fail),
    lambda: values.sort(key=fail),
    lambda: list(map(fail, values)),
    lambda: reduce(fail, values),
):
    try:
        run()
    except Stop as error:
        print(error.describe())
