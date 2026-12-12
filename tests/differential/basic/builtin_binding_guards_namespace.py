"""An initializer can shadow builtins without a lexical store of either name."""


def measure(value):
    return len(value), abs(-7)


def replacement(value):
    return 93


print(measure([1, 2]))
globals()["len"] = replacement
print(measure([1, 2]))
globals().update(abs=lambda value: 51)
print(measure([1, 2]))
