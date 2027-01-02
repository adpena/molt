# MOLT_ENV: MOLT_CAPABILITIES=thread.spawn,thread.shared,time
# MOLT_META: backends=llvm,native min_py=3.15
"""Purpose: the program waits for a thread that an exit callback starts (HF-1490).

From CPython 3.15 the end of a program repeats the wait for threads and the exit
callbacks until neither leaves work. A daemon thread lives all the time.
"""

import atexit
import sys
import threading
import time


def late():
    time.sleep(0.2)
    atexit.register(print, "callback of the late thread")
    print("late thread", sys.is_finalizing())


def at_exit():
    print("exit callback")
    threading.Thread(target=late).start()


atexit.register(at_exit)
threading.Thread(target=threading.Event().wait, daemon=True).start()
print("end of main")
