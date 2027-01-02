# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1405 expect_molt_returncode=0 expect_molt_stdout_sha256=5e7e28c216af5b368887c510bf16f35d46034e67492e27d5c64644fdc461eb78 expect_molt_error=none
"""Purpose: the display of the library for a stream that nobody closed.

`warnings` imports `tracemalloc` for the source of the warning. That module
imports `pickle`, which needs a `_struct` that does not import `struct`.
"""

import io
import os
import sys
import time
import warnings

path = f"_molt_not_closed_display_{time.time_ns()}.txt"
with open(path, "w") as target:
    target.write("text")

errors, sys.stderr = sys.stderr, io.StringIO()
warnings.simplefilter("always")
stream = open(path)
del stream
shown, sys.stderr = sys.stderr.getvalue(), errors
print(shown[shown.index(" ResourceWarning") :].replace(path, "PATH"), end="")
os.unlink(path)
