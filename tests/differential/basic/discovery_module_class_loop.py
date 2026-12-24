"""HF-1466. A cold import reuses the namespace published by sys bootstrap.

Route under test is the Python-driven native build with sys requested first.
The Rust image can start with another request and pass before the repair.
"""

import sys


class M(type(sys)):
    pass


for obj in [sys]:
    obj.__class__ = M
print(type(sys) is M)
