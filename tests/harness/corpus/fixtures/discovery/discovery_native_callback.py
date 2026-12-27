"""An importer used as a native callback loads its argument."""
print([module.__name__ for module in map(__import__, ["discovery_star_pkg.leaf"])])
