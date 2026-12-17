"""Purpose: an imported module's PEP 649 `__annotate__` and PEP 695 evaluators.

CPython compiles each evaluator as its own code object, a constant of the
module's code. Read them through the module's attributes.
"""

from module_annotate_imported_support import annotated

print("reads0", annotated.reads)
print("annotate", annotated.__annotate__.__name__, annotated.__annotate__.__qualname__)
print("value", annotated.__annotate__(1))
print("reads1", annotated.reads)
print("annotations", annotated.__annotations__)
print("reads2", annotated.reads)
print("pair", annotated.Pair.__name__, annotated.Pair.__value__)
print("first", annotated.first.__annotations__, annotated.first([5, 6]))
