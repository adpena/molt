"""Purpose: the objects of an ordinary module end in the order of its names.

CPython clears names with one leading underscore first only in a module that
something still holds. The call of globals() keeps the names in a dictionary.
"""


class Say:
    def __init__(self, text):
        self.text = text

    def __del__(self):
        print(self.text)


public = Say("public")
_private = Say("_private")
last = Say("last")
print("main done", "_private" in globals())
