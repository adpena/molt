"""Purpose: a `__del__` instance created by an atexit callback still finalizes.

HF-747 T2 decides whether to skip the owner teardown after the atexit
callbacks, because a callback can create new observable finalization. Here
the only finalizer class is created inside the callback. CPython oracle:
the callback stores the instance in a module global, and clearing `__main__`
finalizes it after the callback's own output.
"""

import atexit

holder = []


def late() -> None:
    class Late:
        def __del__(self) -> None:
            print("late finalized")

    holder.append(Late())
    print("atexit ran")


atexit.register(late)
print("main done")
