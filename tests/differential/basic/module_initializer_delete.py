# A module deletion invalidates a global read even with only one assignment.
gone = 2


def read():
    return gone


print(read())
del gone
try:
    print(read())
except NameError as error:
    print("NameError", error)
