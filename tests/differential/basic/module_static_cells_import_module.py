"""Purpose: a module that code reaches through a computed
``importlib.import_module`` result keeps every global it can observe
(call_anatomy.md 4.5a): its dictionary reads by name see every global, and
compiled reads see writes through that dictionary, an attribute store and
``setattr`` on that result."""
# ruff: noqa: E402

import importlib
import os
import sys
from importlib import import_module

sys.path.insert(0, os.path.dirname(__file__))

import module_static_cells_import_module_mod as helper

name = os.environ.get("MOLT_DIFF_UNSET_MODULE", helper.__name__)
namespace = importlib.import_module(name).__dict__
print("dictionary read", namespace.get("value", "missing"), helper.read_value())
namespace["value"] = 2
print("dictionary write", helper.read_value(), helper.value)
importlib.import_module(name).value = 3
print("attribute store", helper.read_value(), helper.value)
setattr(import_module(name=name), "value", 4)
print("setattr", helper.read_value(), helper.value)
print("keyword dictionary", import_module(name=name).__dict__.get("label", "missing"))
