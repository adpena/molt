"""Implicit dispatch can call an importer with a computed module name."""
class Reader:
    __getitem__ = __import__


suffix = "leaf"
print(Reader()[f"discovery_star_pkg.{suffix}"].leaf.answer())
