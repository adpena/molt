"""Source witness for the pinned CPython 3.12 docstring comparison."""


def documented() -> None:
    """\ud800\ufffd"""


print(documented.__doc__.encode("utf-8", "surrogatepass"))
