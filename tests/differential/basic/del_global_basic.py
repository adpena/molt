"""Purpose: differential coverage for del global basic."""

x = 1


def drop() -> str:
    global x
    del x
    try:
        return x
    except NameError as err:
        return type(err).__name__


print(drop())


def handle(replace):
    global caught
    try:
        raise ValueError("original")
    except ValueError as caught:
        print(caught)
        del caught
        if replace:
            raise RuntimeError("replacement")


for replace in (False, True):
    try:
        handle(replace)
    except RuntimeError as changed:
        print(changed, changed.__context__)
    try:
        print(caught)
    except NameError:
        print("cleared")
