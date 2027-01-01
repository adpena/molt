"""Purpose: the loader of a compiled module compares, hashes and pickles its
state as CPython's `FileLoader` does, in a program that never imports importlib
(HF-1233)."""

import json
import json.decoder as decoder

loader = json.__loader__
other = decoder.__loader__
twin = type(loader)(loader.name, loader.path)
print(type(loader).__name__, type(loader).__module__, type(loader) is type(other))
print(loader == twin, loader is twin, loader != other, hash(loader) == hash(twin))
print(hash(loader) == hash(loader.name) ^ hash(loader.path), loader in {twin: 1})
print(loader in vars(json).values(), twin in vars(json).values())
twin.extra = 1
print(loader == twin, loader == 1, loader.is_package("json"), other.is_package("json.decoder"))
print([base.__name__ for base in type(loader).__mro__])
print(loader.get_filename() == json.__file__, loader.create_module(json.__spec__))
