"""Purpose: a suspended generator held in a global runs its `finally` at exit.

HF-747 T2 skips the owner teardown at process exit only when no finalization
is observable. This program defines no `__del__` class and no weakref
callback: only the suspended generator's `finally` block observes teardown,
so the exit decision must find it in the GC-tracked objects. CPython oracle:
clearing `__main__` drops the generator, whose finalizer closes it.
"""


def counter():
    try:
        yield 1
        yield 2
    finally:
        print("generator finally")


gen = counter()
print("first", next(gen))
print("main done")
