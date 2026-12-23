"""Purpose: differential coverage for PEP 563 future annotations."""

from __future__ import annotations


class Box:
    value: "int"

    def method(self, other: "Box") -> "Box":
        return other


def annotated(x: "int") -> "str":
    return str(x)


module_value: "Box" = Box()
# The text keeps a lowercase u of the first token only.
prefixed: u"Box" "[int]" = module_value
plain: U"Box" "" u"[int]" = module_value

print("module", __annotations__)
print("func", annotated.__annotations__)
print("class", Box.__annotations__)
