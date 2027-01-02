# MOLT_META: backends=llvm,native stderr=exception_signature
# The runtime reads a source line from the program file; the WASI runner
# preopens only the guest's output directory.
"""Purpose: the runtime's own reports show the source line at their location: a
warning with no warnings module, an exception in `__del__`, an uncaught one."""

import atexit
import sys

# CPython removes `__file__` from the main module before the atexit phase.
PROGRAM = __file__


class Lines:
    def __init__(self, also=None):
        self.text = ""
        self.also = also

    def write(self, text):
        self.text += text
        if self.also is not None:
            self.also.write(text)

    def flush(self):
        pass

    def show(self, first=""):
        # The words in front of `first` name an address and differ by version.
        text = self.text[self.text.index(first) :]
        print(text.replace(PROGRAM, "PROGRAM"), end="")


class Dropped:
    def __del__(self):
        raise ValueError("ignored")


stderr = sys.stderr
flag = True

sys.stderr = warned = Lines()
print(~flag)
sys.stderr = ignored = Lines()
dropped = Dropped()
del dropped
sys.stderr = stderr
warned.show()
ignored.show("Traceback")

# The harness takes its oracle for an exit status of 1 from the real stderr. It
# runs CPython through `exec`, so its own entries stand above the program's.
sys.stderr = uncaught = Lines(stderr)
atexit.register(uncaught.show, f'  File "{PROGRAM}"')
raise ValueError("uncaught")
