"""Helper for module_static_cells_import_module.py: other code reaches this
module only through computed ``importlib.import_module`` results."""

value = 1
label = "kept"


def read_value():
    return value
