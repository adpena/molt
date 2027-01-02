"""Purpose: atexit.unregister removes only a callback that equals its argument.

Two functions of one def share their code and are not equal. Two bound methods
of one function and one receiver are equal, also if the function is a builtin:
`kept.clear` is a new object on each access. The version of Python decides which
side of the comparison is asked.
"""

import atexit


def make(text):
    def callback(text=text):
        print(text)

    return callback


class Box:
    def close(self):
        print("close")


class Asks:
    def __init__(self, name):
        self.name = name

    def __call__(self):
        print(self.name)

    def __eq__(self, other):
        print("asked", self.name)
        return False


first, second = make("first"), make("second")
box, other = Box(), Box()
kept, cleared = {"row": 1}, {"row": 1}
atexit.register(lambda: print("kept", kept, "cleared", cleared))
atexit.register(Asks("registered"))
atexit.unregister(Asks("argument"))
for callback in (first, second, box.close, other.close, kept.clear, cleared.clear):
    atexit.register(callback)
atexit.unregister(first)
atexit.unregister(box.close)
atexit.unregister(kept.clear)
print("main done")
