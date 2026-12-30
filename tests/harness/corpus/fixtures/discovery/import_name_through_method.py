"""Purpose: a name that passes through a method reaches the import call."""
# discovery-enters: colorsys
import importlib
class Loader:
    def load(self, name):
        return importlib.import_module(name)
print(Loader().load("colorsys").__name__)
