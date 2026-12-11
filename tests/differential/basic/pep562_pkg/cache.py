"""PEP 562 fixture: a ``__getattr__`` that caches its result in the module.

``globals()[name] = value`` stores under a computed key, so the stored function
is reachable only through the cache: no static binding names it. The closed
world must still demand its body when code inside or outside the module calls
it (verified_namespace_premises.md, "A computed own store no longer escapes
its module").
"""


def _make_square():
    def square(x):
        return x * x

    return square


def _make_greeting():
    def greet(who):
        return f"hello {who}"

    return greet


_factories = {"square": _make_square, "greet": _make_greeting}
# A statically bound global that a computed store may rebind. A read folded to
# this initial value would be a wrong answer once ``set_global`` runs.
mode = "static"


def __getattr__(name):
    factory = _factories.get(name)
    if factory is None:
        raise AttributeError(f"module 'pep562_pkg.cache' has no attribute {name!r}")
    value = factory()
    globals()[name] = value
    return value


def call_cached(name, argument):
    # A global read with no static binding: it finds the cached value.
    if name == "square":
        return square(argument)  # noqa: F821
    return greet(argument)  # noqa: F821


def set_global(name, value):
    globals()[name] = value


def read_mode():
    return mode
