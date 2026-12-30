"""An importer read through a stored builtin loads a child module."""
import builtins

print(getattr(builtins, "__import__")("discovery_star_pkg.leaf").leaf.answer())
