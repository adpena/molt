"""Purpose: the library imports each backend by a name from a list."""
# discovery-enters: dbm.sqlite3
import dbm, os, sys, tempfile
with tempfile.TemporaryDirectory() as d:
    dbm.open(os.path.join(d, "x"), "n").close()
print(sorted(m for m in sys.modules if m.startswith("dbm")))
