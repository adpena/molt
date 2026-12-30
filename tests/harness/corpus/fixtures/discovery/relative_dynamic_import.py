"""Purpose: a relative name and its package reach the import call."""
# discovery-enters: xml.dom
import importlib
print(importlib.import_module(".dom", "xml").__name__)
