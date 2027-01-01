"""Purpose: the size members of Python classes over C types. HF-1420 owns
`__basicsize__`, `__itemsize__` and `__dictoffset__`, which no Molt type has."""

import attribute_mutation_probe._native as probe


class Open(probe.Plain):
    pass


class Two(probe.Probe):
    __slots__ = ("a", "b", "__weakref__")


class Vector(probe.Vector):
    pass


for kind in (Open, Two, probe.managed_type(), Vector):
    grows = kind.__basicsize__ - kind.__base__.__basicsize__
    print(kind.__name__, grows, kind.__itemsize__, kind.__dictoffset__)
