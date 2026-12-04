"""Read the product's declaration bytes independently of its encoder."""

from dataclasses import dataclass
from struct import unpack_from


@dataclass(frozen=True)
class Declaration:
    first_line: int
    name: str
    qualname: str
    kind: int
    positional_count: int
    posonly_count: int
    varnames: tuple[str, ...]
    code_names: tuple[str, ...]
    freevars: tuple[str, ...]
    cellvars: tuple[str, ...]
    filename: str
    module_scope: bool


def compiled_declaration(value: bytes) -> Declaration:
    first_line, posonly_count, positional_count = unpack_from("<III", value)
    kind = value[16]
    offset = 18

    def word() -> int:
        nonlocal offset
        (count,) = unpack_from("<I", value, offset)
        offset += 4
        return count

    def text() -> str | None:
        nonlocal offset
        length = word()
        if length == 0xFFFFFFFF:
            return None
        assert offset + length <= len(value)
        result = value[offset : offset + length].decode("utf-8", "surrogatepass")
        offset += length
        return result

    def names() -> tuple[str, ...]:
        items: list[str] = []
        for _ in range(word()):
            item = text()
            assert item is not None
            items.append(item)
        return tuple(items)

    name, qualname, filename, _ = (text() for _ in range(4))
    varnames, code_names, freevars, cellvars = (names() for _ in range(4))
    assert offset == len(value)
    assert name is not None and qualname is not None and filename is not None
    return Declaration(
        first_line,
        name,
        qualname,
        kind,
        positional_count,
        posonly_count,
        varnames,
        code_names,
        freevars,
        cellvars,
        filename,
        bool(value[17] & 0b1000),
    )
