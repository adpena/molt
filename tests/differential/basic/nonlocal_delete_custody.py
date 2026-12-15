"""Purpose: `del` of a nonlocal name ends the binding's reference at the statement.

Witness for the custody end that `statement_assignments.py` emits after it
stores the missing value into the enclosing cell. CPython oracle: DELETE_DEREF
clears the cell, so the old value dies before the next statement runs.
"""


class Token:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        print("finalized", self.name)


def outer():
    held = Token("nonlocal")

    def drop():
        nonlocal held
        del held
        print("deleted")

    print("before")
    drop()
    print("after")
    try:
        held  # noqa: B018
    except NameError as error:
        print(type(error).__name__)


outer()
print("done")
