"""Helper for module_static_cells.py: a module whose globals are static cells
(no code reaches its dictionary by identity)."""

value = 1
label = "first"


def read_value():
    return value


def read_label():
    return label


def read_cached():
    return cached


def __getattr__(name):
    # PEP 562 caching through a `global` declaration: the name is in the
    # layout but unbound until the first miss runs this hook.
    global cached
    if name == "cached":
        cached = "cached:" + label
        return cached
    return "hook:" + name
