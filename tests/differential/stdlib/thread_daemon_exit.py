# MOLT_ENV: MOLT_CAPABILITIES=thread.spawn,thread.shared
# MOLT_META: backends=llvm,native min_py=3.13
"""Purpose: a program that ends while a daemon thread lives ends cleanly (HF-1506).

The exit callbacks run, one of them can start a thread, the last text without a
newline reaches stdout, and the exit status is zero.
"""

import atexit
import sys
import threading

never = threading.Event()
worker = threading.Thread(target=never.wait, daemon=True)


def at_exit():
    late = threading.Thread(target=print, args=("late thread",))
    late.start()
    late.join()
    print("exit callback", worker.is_alive(), sys.is_finalizing())
    sys.stdout.write("last text")


atexit.register(at_exit)
worker.start()
print("end of main")
