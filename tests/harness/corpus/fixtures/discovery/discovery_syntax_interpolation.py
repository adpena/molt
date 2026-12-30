# MOLT_META: min_py=3.14
"""Purpose: preserve the captured value and format metadata."""

value = 42
part = t"{value!r:>6}".interpolations[0]
print(part.value, part.expression, part.conversion, part.format_spec)
