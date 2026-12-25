# ruff: noqa: E402 - the first statement reads the namespace.
ENTRY = [name for name in globals() if name.startswith("__")]
import sibling

print(sibling.VALUE)
print(ENTRY, __name__, __package__, __file__.rpartition("/")[2], __loader__ is None)
print(__spec__)
print("before-missing-package")
import probe_pkg  # noqa: E402 - the sibling import must complete before failure.

print("unexpected-import", probe_pkg)
