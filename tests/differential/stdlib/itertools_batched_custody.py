"""A short loose batch can resume, but other terminal edges retire its source."""
from itertools import batched
from sys import version_info


class Source:
    def __init__(self, tokens):
        self.tokens = iter(tokens)
        self.fault = LookupError("upstream")

    def __iter__(self):
        return self

    def __next__(self):
        token = next(self.tokens)
        if token == "stop":
            raise StopIteration("not forwarded")
        if token == "error":
            raise self.fault
        return token


a = batched(Source([0, "stop", 2, 3]), 2)
assert next(a) == (0,)
assert next(a) == (2, 3)
assert next(a, None) is None

s = Source([0, "error", 2, 3])
a = batched(s, 2)
try:
    next(a)
except LookupError as error:
    assert error is s.fault
else:
    raise AssertionError("source error was swallowed")
assert next(a, None) is None

a = batched(Source(["stop", 2, 3]), 2)
try:
    next(a)
except StopIteration as error:
    assert error.args == ()
else:
    raise AssertionError("empty batch did not stop")
assert next(a, None) is None

if version_info[:2] >= (3, 13):
    a = batched(Source([0, "stop", 2, 3]), 2, strict=True)
    try:
        next(a)
    except ValueError as error:
        assert error.args == ("batched(): incomplete batch",)
    else:
        raise AssertionError("strict batched accepted a short batch")
    assert next(a, None) is None

print("batched source retirement ok")
