# MOLT_META: stderr=exception_signature
from . import show

show(globals())
raise ValueError("body")
