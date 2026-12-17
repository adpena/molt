"""An imported module whose own code owns its evaluators (PEP 649, PEP 695)."""

reads: list[str] = []


def mark(label: str) -> str:
    reads.append(label)
    return label


count: int = 3
title: mark("title")
if count:
    shown: mark("shown")
else:
    hidden: mark("hidden")

type Pair = tuple[int, int]


def first[T](items: list[T]) -> T:
    return items[0]
