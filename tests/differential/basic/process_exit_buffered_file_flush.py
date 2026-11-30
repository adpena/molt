"""Purpose: a buffered file left open at exit flushes its pending bytes.

HF-747 T2 skips the owner teardown at process exit only when no finalization
is observable. A file object over stdout's descriptor holds written bytes in
its buffer and is never flushed or closed; only its finalizer writes them, so
the exit decision must count it. This program defines no `__del__` class.
The file borrows fd 1 (`closefd=False`): it answers that descriptor from
fileno() and never closes it, on WASI too, which has no `dup`.
CPython oracle: Py_FinalizeEx flushes sys.stdout first, then clearing
`__main__` deallocates the file, which flushes "pending tail" to fd 1.
"""

import sys

out = open(1, "w", closefd=False)
print("fileno", out.fileno(), "closefd", out.buffer.raw.closefd)
out.write("pending tail\n")
print("main done")
sys.stdout.flush()
