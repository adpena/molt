"""A module attribute store can change the anchor of a relative import."""
import sys

setattr(sys.modules[__name__], "__package__", "package_store_pkg.second")
from .leaf import origin

print(origin)
