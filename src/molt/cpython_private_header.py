"""One private header for a pinned CPython C module, projected from its headers.

A pinned `Modules/*.c` file uses names that the C-API SDK does not declare.
This projection reads the pinned headers that the module includes, takes the
definitions of those names, and follows the names that they use. It stops at a
name that the SDK declares and at a function prototype, which the C-API bridge
must export. No list of names exists: the module's own text asks for each one.

A definition that reaches `_PyRuntime` reads interpreter state that Molt does
not have. An inline function there becomes a prototype for the bridge. The
macros that name a global object become calls with a generated index.
"""

from __future__ import annotations

import re
from collections.abc import Iterable, Sequence
from dataclasses import dataclass, field
from enum import Enum
from pathlib import Path

_IDENTIFIER = re.compile(r"[A-Za-z_]\w*")
_INCLUDE = re.compile(r'^\s*#\s*include\s*[<"]([^>"]+)[>"]', re.M)
_EXPORT_WRAPPER = re.compile(r"\bPy(?:API_FUNC|API_DATA|MODINIT_FUNC)\s*\(([^()]*)\)")
_INTERPRETER_STATE = "_PyRuntime"


class PrivateHeaderError(ValueError):
    """The pinned headers do not give one definition that Molt can use."""


class _Kind(Enum):
    MACRO = "macro"
    TYPE = "type"
    INLINE = "inline"
    PROTOTYPE = "prototype"
    DATA = "data"


@dataclass(frozen=True, slots=True)
class _Definition:
    names: tuple[str, ...]
    kind: _Kind
    text: str
    conditions: tuple[str, ...]
    source: str

    def references(self) -> tuple[str, ...]:
        words = _IDENTIFIER.findall("\n".join((*self.conditions, self.text)))
        return tuple(dict.fromkeys(w for w in words if w not in self.names))


@dataclass(frozen=True, slots=True)
class PrivateHeader:
    text: str
    # Functions and data that the C-API bridge must export for the module.
    required_exports: tuple[str, ...]
    # Every internal header that the module includes; each one is this header.
    internal_includes: tuple[str, ...]


def _uncommented(text: str) -> str:
    # Keep string literals whole, and keep line structure for directives.
    pattern = r'"(?:\\.|[^"\\\n])*"|\'(?:\\.|[^\'\\\n])*\'|/\*.*?\*/|//[^\n]*'

    def replace(match: re.Match[str]) -> str:
        token = match.group()
        if not token.startswith("/"):
            return token
        return " " + "\n" * token.count("\n")

    return re.sub(pattern, replace, text, flags=re.S)


def _logical_lines(text: str) -> Iterable[str]:
    pending = ""
    for line in _uncommented(text).split("\n"):
        pending += line
        if pending.endswith("\\"):
            pending += "\n"
            continue
        yield pending
        pending = ""


def _condition(directive: str) -> str:
    keyword, _, rest = directive.partition(" ")
    rest = rest.strip()
    if keyword == "ifdef":
        return f"defined({rest})"
    if keyword == "ifndef":
        return f"!defined({rest})"
    return rest


def _declared_names(statement: str) -> tuple[_Kind, tuple[str, ...]] | None:
    """Classify one file-scope statement."""
    flat = _EXPORT_WRAPPER.sub(r"\1", statement)
    outside = flat
    while "{" in outside:
        reduced = re.sub(r"\{[^{}]*\}", " ", outside)
        if reduced == outside:
            break
        outside = reduced
    enumerators = tuple(
        name
        for body in re.findall(r"\benum\b[^{;]*\{([^{}]*)\}", flat)
        for name in re.findall(r"(?:^|,)\s*([A-Za-z_]\w*)", body)
    )
    tags = tuple(re.findall(r"\b(?:struct|union|enum)\s+(\w+)\s*\{", flat))
    head = outside.strip().rstrip(";").strip()
    if head.startswith("typedef"):
        pointer = re.search(r"\(\s*\*\s*(\w+)\s*\)", head)
        plain = re.search(r"(\w+)\s*(?:\[[^\]]*\]\s*)*$", head)
        name = pointer or plain
        # `typedef int name(args);` names a function type before its arguments.
        if pointer is None and head.endswith(")"):
            name = re.search(r"(\w+)\s*\([^()]*\)$", head)
        names = (name.group(1),) if name else ()
        return _Kind.TYPE, tuple(dict.fromkeys((*names, *tags, *enumerators)))
    if re.match(r"(?:struct|union|enum)\b", head) and re.fullmatch(
        r"(?:struct|union|enum)(?:\s+\w+)?", head
    ):
        return _Kind.TYPE, tuple(dict.fromkeys((*tags, *enumerators)))
    without_attributes = re.sub(
        r"\b_*(?:Py_)?\w*(?:ATTR|DEPRECATED|INLINE)\w*(?:\([^()]*\))?", " ", head
    )
    call = re.search(r"(\w+)\s*\(", without_attributes)
    if call:
        kind = _Kind.INLINE if "{" in flat else _Kind.PROTOTYPE
        return kind, (call.group(1),)
    data = re.search(r"(\w+)\s*(?:\[[^\]]*\]\s*)*(?:=.*)?$", head, re.S)
    return (_Kind.DATA, (data.group(1),)) if data and " " in head else None


def _definitions(path: Path) -> tuple[_Definition, ...]:
    found: list[_Definition] = []
    # Each open conditional holds its earlier branches and the current one.
    conditions: list[tuple[list[str], str]] = []
    statement = ""
    depth = 0
    lines = list(_logical_lines(path.read_text(encoding="utf-8")))

    def active() -> tuple[str, ...]:
        parts: list[str] = []
        for earlier, current in conditions:
            clauses = [f"!({text})" for text in earlier]
            if current:
                clauses.append(f"({current})")
            if clauses:
                parts.append(" && ".join(clauses))
        return tuple(parts)

    for index, line in enumerate(lines):
        directive = re.match(r"\s*#\s*(\w+)\s*(.*)", line, re.S)
        if directive:
            keyword, rest = directive.group(1), directive.group(2).strip()
            if keyword in {"if", "ifdef", "ifndef"}:
                condition = _condition(f"{keyword} {rest}")
                if keyword == "ifndef" and re.search(
                    rf"^\s*#\s*define\s+{re.escape(rest)}\s*$",
                    "\n".join(lines[index + 1 : index + 3]),
                    re.M,
                ):
                    condition = ""  # The include guard of the pinned file.
                conditions.append(([], condition))
            elif keyword in {"elif", "else"}:
                earlier, current = conditions.pop()
                conditions.append(
                    ([*earlier, current] if current else earlier, rest * (keyword == "elif"))
                )
            elif keyword == "endif":
                conditions.pop()
            if depth or statement.strip():
                statement += f"\n{line}\n"
                continue
            if keyword == "define":
                name = _IDENTIFIER.match(rest)
                if name:
                    found.append(
                        _Definition(
                            (name.group(),), _Kind.MACRO, line.strip(), active(), path.name
                        )
                    )
            continue
        for piece in re.findall(r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'|[{};]|[^{};"\']+', line):
            statement += piece
            if piece == "{":
                if re.fullmatch(r'\s*extern\s+"C"\s*\{', statement):
                    statement = ""
                    continue
                depth += 1
            elif piece == "}":
                if depth == 0:
                    statement = ""  # The end of `extern "C"`.
                    continue
                depth -= 1
            done = depth == 0 and (
                piece == ";" or (piece == "}" and _is_function_body(statement))
            )
            if done:
                declared = _declared_names(statement)
                if declared:
                    kind, names = declared
                    found.append(
                        _Definition(names, kind, statement.strip(), active(), path.name)
                    )
                statement = ""
        if statement:
            statement += "\n"
    return tuple(found)


def _is_function_body(statement: str) -> bool:
    head = statement.split("{", 1)[0]
    return "(" in head and not head.lstrip().startswith("typedef")


def _pinned_headers(include: Path, sources: Sequence[Path]) -> tuple[Path, ...]:
    """The pinned headers that the module and `Python.h` include."""
    roots = (include, include / "internal", include / "cpython")
    pending = [include / "Python.h"]
    visited: dict[Path, None] = {}

    def follow(text: str) -> None:
        for name in _INCLUDE.findall(_uncommented(text)):
            for root in roots:
                if (root / name).is_file():
                    pending.append(root / name)
                    break

    for source in sources:
        follow(source.read_text(encoding="utf-8"))
    while pending:
        header = pending.pop()
        if header not in visited:
            visited[header] = None
            follow(header.read_text(encoding="utf-8"))
    return tuple(sorted(visited))


@dataclass(slots=True)
class _Projection:
    pinned: dict[str, list[_Definition]]
    sdk: frozenset[str]
    literals: dict[tuple[str, str], str]
    chosen: dict[int, _Definition] = field(default_factory=dict)
    exports: dict[str, None] = field(default_factory=dict)
    state_bound: dict[str, bool] = field(default_factory=dict)

    def reaches_state(self, name: str) -> bool:
        """Does any inline body or macro behind `name` read `_PyRuntime`?"""
        if name == _INTERPRETER_STATE:
            return True
        known = self.state_bound.get(name)
        if known is not None:
            return known
        self.state_bound[name] = False
        result = any(
            self.reaches_state(reference)
            for definition in self.pinned.get(name, ())
            if definition.kind in (_Kind.INLINE, _Kind.MACRO)
            for reference in definition.references()
            if reference not in self.sdk
        )
        self.state_bound[name] = result
        return result

    def add(self, name: str) -> None:
        if name in self.sdk or name not in self.pinned:
            return
        bound = self.reaches_state(name)
        for definition in self.pinned[name]:
            if id(definition) in self.chosen:
                continue
            if bound:
                if definition.kind is _Kind.MACRO:
                    continue  # `_global_object_macros` supplies it.
                if definition.kind is _Kind.INLINE:
                    signature = definition.text.split("{", 1)[0]
                    signature = re.sub(r"\b(?:static|inline|Py_ALWAYS_INLINE)\b", " ", signature)
                    definition = _Definition(
                        definition.names,
                        _Kind.PROTOTYPE,
                        f"extern {' '.join(signature.split())};",
                        definition.conditions,
                        definition.source,
                    )
            if definition.kind in (_Kind.PROTOTYPE, _Kind.DATA):
                self.exports[name] = None
            # Mark before the walk: a struct may name its own typedef.
            order = id(definition) if not bound else hash((name, definition.text))
            if order in self.chosen:
                continue
            self.chosen[order] = definition
            for reference in definition.references():
                self.add(reference)
            # A definition follows the ones that it uses.
            self.chosen[order] = self.chosen.pop(order)
