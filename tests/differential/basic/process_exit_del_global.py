"""Purpose: a module-global instance whose `__del__` prints runs at process exit.

HF-747 T2 skips the owner teardown at process exit only when no finalization
is observable. A class that declares `__del__` makes it observable, so the
finalizer must still print after the program's last line. CPython oracle:
Py_FinalizeEx clears `__main__`'s dictionary, which drops the last reference.
"""


class Announcer:
    def __init__(self, name: str) -> None:
        self.name = name

    def __del__(self) -> None:
        print("finalized", self.name)


keeper = Announcer("global")
print("main done")
