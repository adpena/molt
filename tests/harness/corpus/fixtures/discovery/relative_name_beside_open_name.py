"""Purpose: a relative name keeps its import when an open name comes first."""
# discovery-enters: xml.dom
import importlib


def load(name):
    return importlib.import_module(name, "xml")


# No text here spells the module, so only the relative name can bring it in.
load("x.dom".removeprefix("x"))
print(load([[[[[[".dom"]]]]]][0][0][0][0][0][0]).__name__)
