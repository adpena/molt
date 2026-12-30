"""Canonical Python module-name custody for manifests and generated imports."""

from __future__ import annotations

import keyword
import re
import unicodedata
from collections.abc import Sequence


_DOTTED_MODULE_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)*")


def module_prefixes(name: str) -> tuple[str, ...]:
    """A dotted import visits its parents in order, then the named module."""
    end = name.find(".")
    parents: list[str] = []
    while end != -1:
        parents.append(name[:end])
        end = name.find(".", end + 1)
    return (*parents, name)


def included_module_name(value: object, *, source: str) -> str:
    """Validate a dynamic build root under the CLI's ASCII dotted grammar."""
    if not isinstance(value, str) or not _DOTTED_MODULE_NAME.fullmatch(value):
        raise ValueError(
            f"{source} entries must be dotted Python module names; invalid entry: {value!r}"
        )
    return value


def canonical_python_module_name(value: object, *, field: str) -> str:
    """Validate one source-spellable, normalization-stable dotted module name."""

    if not isinstance(value, str) or not value or value != value.strip():
        raise ValueError(f"{field} must be a canonical non-empty Python module name")
    for component in value.split("."):
        if (
            not component.isidentifier()
            or keyword.iskeyword(component)
            or unicodedata.normalize("NFKC", component) != component
        ):
            raise ValueError(f"{field} contains invalid Python module name {value!r}")
    return value


def canonical_python_module_names(value: object, *, field: str) -> tuple[str, ...]:
    """Decode an exact sorted, duplicate-free module-name manifest list."""

    if not isinstance(value, list):
        raise ValueError(f"{field} must be a list of Python module-name strings")
    decoded = tuple(
        canonical_python_module_name(item, field=f"{field}[{index}]")
        for index, item in enumerate(value)
    )
    if decoded != tuple(sorted(set(decoded))):
        raise ValueError(f"{field} must be sorted and duplicate-free")
    return decoded


def encode_python_module_names(values: Sequence[str], *, field: str) -> list[str]:
    """Validate unordered producer facts and emit their canonical list form."""

    if isinstance(values, (str, bytes)):
        raise ValueError(f"{field} must be a sequence of Python module-name strings")
    return sorted(
        {canonical_python_module_name(value, field=field) for value in values}
    )
