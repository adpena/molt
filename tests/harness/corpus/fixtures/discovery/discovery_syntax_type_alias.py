"""Purpose: construct a type alias without an explicit typing import."""

type Entry = tuple[int, str]
print(Entry.__name__, Entry.__value__)
