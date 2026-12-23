"""Purpose: marshal version 6 carries frozendict (3.15); older versions
refuse it, against CPython.

Defects caught: a wrong `marshal.version` at 3.15; a wrong frozendict
record (type code `}` or its end marker); a round trip that loses type,
order or a nested frozendict; a version below 6 that writes a frozendict
instead of raising CPython's ValueError.
"""

# MOLT_META: min_py=3.15

import marshal

print("version", marshal.version)
value = frozendict({1: 2, 3: frozendict({4: 5})})
for version in range(marshal.version + 1):
    try:
        blob = marshal.dumps(value, version)
    except ValueError as exc:
        print(version, "ValueError", exc)
        continue
    loaded = marshal.loads(blob)
    # Mask FLAG_REF: whether CPython sets it follows reference counts.
    record = chr(blob[0] & 0x7F), chr(blob[-1])
    print(version, record, type(loaded).__name__, list(loaded), type(loaded[3]).__name__)

# A frozendict is a valid key and value of a marshalled dict.
mixed = {frozendict(a=1): [frozendict(), frozendict(b=(1, 2))]}
loaded = marshal.loads(marshal.dumps(mixed))
print(loaded == mixed, [type(item).__name__ for item in loaded[frozendict(a=1)]])
print(marshal.loads(marshal.dumps(frozendict())) == frozendict())
