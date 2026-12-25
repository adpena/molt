# MOLT_ENV: MOLT_CAPABILITIES=thread.spawn,thread.shared
# MOLT_META: backends=llvm,native min_py=3.13
"""Purpose: _thread._local, which threading takes at import (HF-1490).

Each thread has its own dictionary, `__init__` runs once for each thread, class
attributes and data descriptors stay shared, and the end of a thread drops its values.
"""

import _thread
import weakref


def in_thread(function):
    _thread.start_joinable_thread(function).join()


def attempt(label, function):
    try:
        print(label, function())
    except Exception as error:
        print(label, type(error).__name__, error)


class Record(_thread._local):
    shared = "class value"

    def __init__(self, first, second=0):
        print("init", first, second)
        self.first = first
        self.second = second

    @property
    def total(self):
        return self.first + self.second


record = Record(1, second=2)
print(record.first, record.second, record.total, record.shared, record.__dict__)


def worker():
    print("worker starts")
    print(record.total, record.__dict__)
    record.first = 40
    record.extra = "worker"
    print(record.total, sorted(record.__dict__))


in_thread(worker)
print(record.total, sorted(vars(record)))

plain = _thread._local()
attempt("missing", lambda: plain.absent)
attempt("missing in subclass", lambda: record.absent)
attempt("delete missing", lambda: delattr(plain, "absent"))
attempt("set dict", lambda: setattr(plain, "__dict__", {}))
attempt("delete dict", lambda: delattr(plain, "__dict__"))
attempt("set property", lambda: setattr(record, "total", 1))
attempt("arguments", lambda: _thread._local(1))
attempt("keyword arguments", lambda: _thread._local(a=1))
plain.value = 1
print(vars(plain), hasattr(plain, "value"))
del plain.value
print(vars(plain), hasattr(plain, "value"))


class Value:
    def __init__(self, name):
        self.name = name

    def __del__(self):
        print("drop", self.name)


def store():
    plain.value = Value("worker")
    print("worker ends")


in_thread(store)
plain.value = Value("main")
reference = weakref.ref(plain)
print(reference() is plain)
del plain
print(reference())


class Refuses(_thread._local):
    ready = True

    def __init__(self):
        if not Refuses.ready:
            raise ValueError("no data for this thread")
        self.value = "made"


refuses = Refuses()
print(refuses.value)


def second():
    Refuses.ready = False
    attempt("refused", lambda: refuses.value)
    Refuses.ready = True
    attempt("then made", lambda: refuses.value)


in_thread(second)


# A private name of a class called `local` is `_local__data` after mangling.
class local(_thread._local):
    def __init__(self):
        self.__data = {"private": 1}

    def read(self):
        return self.__data


named = local()
print(named.read(), vars(named))
in_thread(lambda: print(named.read(), vars(named)))
