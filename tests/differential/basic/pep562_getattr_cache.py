# MOLT_ENV: PYTHONPATH=src:tests/differential/basic
"""Purpose: a PEP 562 ``__getattr__`` cache read from outside and inside.

The cached functions exist only as values stored by ``globals()[name] = value``
under a computed key. The attribute read and the from-import reach them from
another module, and the module's own global read reaches them afterwards. Each
call must run the stored function's body. A computed store that rebinds a
statically bound global must be seen by both kinds of read: neither may fold to
the initial value.
"""

import pep562_pkg.cache as cache

print(cache.square(3))
from pep562_pkg.cache import greet

print(greet("molt"))
print(cache.call_cached("square", 7))
print(cache.call_cached("greet", "again"))
print(cache.mode, cache.read_mode())
cache.set_global("mode", "stored")
print(cache.mode, cache.read_mode())
# Retaining the bound writer can change an otherwise stable global later.
update = cache.__dict__.update
update(mode="bound")
print(cache.mode, cache.read_mode())
try:
    cache.missing
except AttributeError as error:
    print(type(error).__name__, error)
