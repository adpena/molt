# MOLT_META: backends=llvm,native
# The runtime reads a source line from the program file; the WASI runner
# preopens only the guest's output directory.
"""Purpose: the runtime's own reports show the source line at their location: a
warning with no warnings module, an exception in `__del__`, an uncaught one."""

import atexit
import sys

# CPython removes `__file__` from the main module before the atexit phase.
PROGRAM = __file__


class Lines:
    text = ""

    def write(self, text):
        self.text += text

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

sys.stderr = uncaught = Lines()
atexit.register(uncaught.show)
raise ValueError("uncaught")
