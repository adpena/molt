"""An error raised by C code inside an except block is part of an ordinary cycle."""

import gc
import re
import sys
import weakref


class Holder:
    pass


def context_cycle():
    holder = Holder()
    try:
        raise ValueError("first")
    except ValueError as error:
        holder.error = error
        try:
            re.search("a", 2)
        except TypeError as second:
            print(second, "|", second.__context__ is error)
    return weakref.ref(holder)


def stored_error_cycle():
    holder = Holder()
    try:
        re.search("a", 2)
    except TypeError as error:
        holder.error = error
    return weakref.ref(holder)


def stored_traceback_cycle():
    holder = Holder()
    try:
        raise ValueError("first")
    except ValueError as error:
        try:
            re.search("a", 2)
        except TypeError:
            holder.traceback = error.__traceback__
    return weakref.ref(holder)


def live_frame():
    try:
        raise ValueError("kept")
    except ValueError as error:
        try:
            re.search("a", 2)
        except TypeError:
            return error


for make in (context_cycle, stored_error_cycle, stored_traceback_cycle):
    gc.collect()
    gc.disable()
    reference = make()
    print(make.__name__, "alive", reference() is not None)
    gc.collect()
    gc.enable()
    print(make.__name__, "freed", reference() is None)

error = live_frame()
gc.collect()
frame = error.__traceback__.tb_frame
print(frame.f_code.co_name, error.__traceback__.tb_next, sys.exception())
