"""Purpose: int(str(x)) inside hot loops round trips exactly, with no exception involved.

The compiler folds int(str(x)) to x for an inline int. Every other operand must
take the general conversion: bools, heap ints, negative and zero values, floats,
strings, and objects whose __str__ runs Python.
"""


def inline_ints(n):
    total = 0
    for i in range(n):
        total += int(str(i * 7 - 50))
    return total


def mixed(values):
    out = []
    for value in values:
        try:
            out.append(int(str(value)))
        except ValueError as error:
            out.append(("ValueError", str(error)))
    return out


class Shown:
    calls = 0

    def __str__(self):
        Shown.calls += 1
        return "41"


def user_str(n):
    total = 0
    for _ in range(n):
        total += int(str(Shown()))
    return total, Shown.calls


def window_edges():
    out = []
    for value in [2**46 - 1, 2**46, -(2**46), -(2**46) - 1, 2**63, -(2**63) - 1]:
        out.append(int(str(value)) == value)
    return out


def explicit_base(n):
    out = []
    for i in range(n):
        out.append(int(str(i + 10), 2) if i < 1 else int(str(i + 10), 16))
    return out


print("inline", inline_ints(1000))
print("mixed", mixed([0, -1, True, False, 10**30, 3.5, "12", " 7 ", "x", -0]))
print("user", user_str(5))
print("edges", window_edges())
print("base", explicit_base(3))
