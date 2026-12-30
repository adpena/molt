"""Purpose: a relative import follows a keyed store of __package__."""

import package_store_pkg.first.entry as entry

print(entry.origin)
