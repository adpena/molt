"""A module passed through two calls can have a computed name replaced."""

# ruff: noqa: E402

import os
import sys

sys.path.insert(0, os.path.dirname(__file__))

import module_static_cells_mod as api


def replacement() -> str:
    return "replaced"


def store(target: object, name: str, value: object) -> None:
    setattr(target, name, value)


def forward(target: object) -> None:
    name = sys.argv[2] if len(sys.argv) > 2 else "read_label"
    store(target, name, replacement)


print(api.read_label())
forward(api)
print(api.read_label())
