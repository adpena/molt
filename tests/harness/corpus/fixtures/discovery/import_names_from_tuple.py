"""Purpose: names that pass through a tuple reach the import call."""
# discovery-enters: colorsys bisect
import importlib
for name in ("colorsys", "bisect"):
    print(importlib.import_module(name).__name__)
