"""One private header for a pinned CPython C module, projected from its headers.

A pinned `Modules/*.c` file uses names that the C-API SDK does not declare.
This projection reads the pinned headers that the module includes, takes the
definitions of those names, and follows the names that they use. It stops at a
name that the SDK declares and at a function prototype, which the C-API bridge
must export. No list of names exists: the module's own text asks for each one.

A private name has one shape per minor version: `_PyArg_UnpackKeywords` has nine
arguments in 3.12 and ten in 3.15. The bridge exports one shape of each, so the
projection refuses the headers of any other minor version.

Two facts of CPython are not facts of Molt: the state behind `_PyRuntime`, and
the layout of an object that the SDK does not declare. An inline function that
reaches one of them becomes a prototype for the bridge. The macros that name a
global object become calls that name it to the bridge. Any other macro that
reaches one stays undeclared, and the object type stays opaque, so a use of
either stops the compile.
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
_OBJECT_HEAD = re.compile(r"\{\s*(?:PyObject_(?:VAR_)?HEAD\b|(\w+)\s+\w+\s*;)")
_PATCHLEVEL = re.compile(
    r"^\s*#\s*define\s+PY_(MAJOR_VERSION|MINOR_VERSION|RELEASE_LEVEL)\s+(\w+)", re.M
)
# The CPython version whose private entries `molt-cpython-abi` exports. A
# prerelease may still have another shape, so only the final level counts.
_BRIDGE_PRIVATE_VERSION = {
    "MAJOR_VERSION": "3",
    "MINOR_VERSION": "15",
    "RELEASE_LEVEL": "PY_RELEASE_LEVEL_FINAL",
}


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
    pointer = re.search(r"\(\s*\*\s*(\w+)\s*\)\s*\(", without_attributes)
    if pointer and "{" not in flat:
        return _Kind.DATA, (pointer.group(1),)
    call = re.search(r"(\w+)\s*\(", without_attributes)
    if call:
        kind = _Kind.INLINE if "{" in flat else _Kind.PROTOTYPE
        return kind, (call.group(1),)
    data = re.search(r"(\w+)\s*(?:\[[^\]]*\]\s*)*(?:=.*)?$", head, re.S)
    return (_Kind.DATA, (data.group(1),)) if data and " " in head else None


class _HeaderWalk:
    """The file-scope definitions of a header tree, in the order that a compiler
    reads them. A definition keeps the conditions around it and around each
    `#include` that leads to it."""

    def __init__(self, roots: Sequence[Path]) -> None:
        self.roots = tuple(roots)
        self.visited: set[Path] = set()
        self.definitions: list[_Definition] = []
        self.system_includes: dict[_Definition, None] = {}

    def include(
        self, name: str, conditions: tuple[str, ...], where: Path, system: bool
    ) -> None:
        for root in (where.parent, *self.roots):
            header = (root / name).resolve()
            if header.is_file():
                if header not in self.visited:
                    self.visited.add(header)
                    self.read(header, conditions)
                return
        # The only quoted name outside the tree is `pyconfig.h`. The SDK owns it.
        if system:
            self.system_includes[
                _Definition(
                    (), _Kind.MACRO, f"#include <{name}>", conditions, where.name
                )
            ] = None

    def read(self, path: Path, outer: tuple[str, ...] = ()) -> None:
        # Each open conditional holds its earlier branches and the current one.
        conditions: list[tuple[list[str], str]] = []
        statement = ""
        depth = 0
        lines = list(_logical_lines(path.read_text(encoding="utf-8")))

        def active() -> tuple[str, ...]:
            clauses = (
                " && ".join(
                    [
                        *(f"!({text})" for text in earlier),
                        *([f"({current})"] if current else []),
                    ]
                )
                for earlier, current in conditions
            )
            return (*outer, *(clause for clause in clauses if clause))

        for index, line in enumerate(lines):
            directive = re.match(r"\s*#\s*(\w+)\s*(.*)", line, re.S)
            if directive and depth:
                statement += f"{line}\n"
                continue
            if directive:
                statement = ""  # A macro call without a semicolon.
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
                        (
                            [*earlier, current] if current else earlier,
                            rest if keyword == "elif" else "",
                        )
                    )
                elif keyword == "endif":
                    conditions.pop()
                elif keyword == "include":
                    name = re.match(r'([<"])([^>"]+)[>"]', rest)
                    if name:
                        self.include(
                            name.group(2), active(), path, name.group(1) == "<"
                        )
                elif keyword == "define":
                    name = _IDENTIFIER.match(rest)
                    if name:
                        self._found((name.group(),), _Kind.MACRO, line, active(), path)
                continue
            for piece in _PIECE.findall(line):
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
                if depth == 0 and (
                    piece == ";" or (piece == "}" and _is_function_body(statement))
                ):
                    declared = _declared_names(statement)
                    if declared:
                        self._found(declared[1], declared[0], statement, active(), path)
                    statement = ""
            if statement:
                statement += "\n"

    def _found(
        self,
        names: tuple[str, ...],
        kind: _Kind,
        text: str,
        conditions: tuple[str, ...],
        path: Path,
    ) -> None:
        self.definitions.append(
            # A last continuation joins a blank line in the pinned file.
            _Definition(
                names, kind, text.strip().rstrip("\\ \n"), conditions, path.name
            )
        )


_PIECE = re.compile(r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'|[{};]|[^{};"\']+')


def _is_function_body(statement: str) -> bool:
    head = statement.split("{", 1)[0]
    return "(" in head and not re.match(
        r"\s*(?:typedef|struct|union|enum)\b[^(]*$", head
    )


def _global_strings(include: Path) -> dict[str, dict[str, str]]:
    """The text of each `_Py_ID` and `_Py_STR` name, from CPython's own table."""
    table = _uncommented(
        (include / "internal/pycore_global_strings.h").read_text(encoding="utf-8")
    )
    return {
        "_Py_ID": {
            name: f'"{name}"' for name in re.findall(r"STRUCT_FOR_ID\((\w+)\)", table)
        },
        "_Py_STR": dict(
            re.findall(r'STRUCT_FOR_STR\((\w+),\s*("(?:\\.|[^"\\])*")\)', table)
        ),
    }


@dataclass(slots=True)
class _Projection:
    pinned: dict[str, list[_Definition]]
    sdk: frozenset[str]
    # The chosen text of each definition; a bridge function keeps its signature.
    chosen: dict[_Definition, _Definition] = field(default_factory=dict)
    state_bound: dict[str, bool] = field(default_factory=dict)
    object_layouts: dict[str, bool] = field(default_factory=dict)

    def is_object_layout(self, name: str) -> bool:
        """Is `name` a struct that starts with an object header?"""
        if name in ("PyObject", "PyVarObject"):
            return True
        if name not in self.object_layouts:
            self.object_layouts[name] = False
            self.object_layouts[name] = any(
                head[1] is None or self.is_object_layout(head[1])
                for definition in self.pinned.get(name, ())
                if definition.kind is _Kind.TYPE
                if (head := _OBJECT_HEAD.search(definition.text))
            )
        return self.object_layouts[name]

    def reaches_state(self, name: str) -> bool:
        """Does `name` reach `_PyRuntime` or an object layout of CPython's own?"""
        if name == _INTERPRETER_STATE:
            return True
        if name not in self.sdk and self.is_object_layout(name):
            return True
        if name not in self.state_bound:
            self.state_bound[name] = False
            self.state_bound[name] = any(
                self.reaches_state(reference)
                for definition in self.pinned.get(name, ())
                if definition.kind in (_Kind.INLINE, _Kind.MACRO)
                for reference in definition.references()
                if reference not in self.sdk
            )
        return self.state_bound[name]

    def add(self, name: str) -> None:
        if name in self.sdk:
            return
        bound = self.reaches_state(name)
        for definition in self.pinned.get(name, ()):
            if bound and definition.kind is _Kind.MACRO:
                continue
            if definition in self.chosen:
                continue
            emitted = definition
            if bound and definition.kind is _Kind.INLINE:
                emitted = _bridge_prototype(definition)
            elif bound and definition.kind is _Kind.TYPE:
                emitted = _opaque_type(definition)
            self.chosen[definition] = emitted
            for reference in emitted.references():
                self.add(reference)


def _bridge_prototype(definition: _Definition) -> _Definition:
    signature = re.sub(
        r"\b(?:static|inline|Py_ALWAYS_INLINE)\b",
        " ",
        definition.text.split("{", 1)[0],
    )
    return _Definition(
        definition.names,
        _Kind.PROTOTYPE,
        f"extern {' '.join(signature.split())};",
        definition.conditions,
        definition.source,
    )


def _opaque_type(definition: _Definition) -> _Definition:
    """The type by name only: a pointer to it works, and a field of it does not."""
    text = definition.text
    tag = re.search(r"\bstruct\s+(\w+)\s*\{", text)
    alias = re.search(r"\}\s*(\w+)\s*;$", text)
    struct = f"struct {tag[1] if tag else f'_molt_opaque_{definition.names[0]}'}"
    return _Definition(
        definition.names,
        _Kind.TYPE,
        f"typedef {struct} {alias[1]};" if alias else f"{struct};",
        definition.conditions,
        definition.source,
    )


def _global_object_macros(include: Path, module: str) -> list[str]:
    """CPython names a global object by its place in `_PyRuntime`. Here a use
    reads the object that the bridge keeps for its name."""
    lines: list[str] = []
    for macro, texts in _global_strings(include).items():
        prefix = f"_molt{macro.removeprefix('_Py').lower()}_"
        used = sorted(set(re.findall(rf"\b{macro}\((\w+)\)", module)))
        if not used:
            continue
        missing = [name for name in used if name not in texts]
        if missing:
            raise PrivateHeaderError(f"{macro} has no text for {', '.join(missing)}")
        lines += [
            f"#define {prefix}{name} {texts[name]}, sizeof({texts[name]}) - 1"
            for name in used
        ]
        lines.append(
            f"#define {macro}(NAME) (*molt_capi_global_string({prefix}##NAME))"
        )
    singletons = sorted(set(re.findall(r"\b_Py_SINGLETON\((\w+)\)", module)))
    for name in singletons:
        lines.append(f"extern PyObject *molt_capi_singleton_{name}(void);")
    if singletons:
        lines.append("#define _Py_SINGLETON(NAME) (*molt_capi_singleton_##NAME())")
    if any("molt_capi_global_string(" in line for line in lines):
        lines.insert(
            0, "extern PyObject *molt_capi_global_string(const char *, Py_ssize_t);"
        )
    return lines


def _require_bridge_version(include: Path) -> None:
    text = _uncommented((include / "patchlevel.h").read_text(encoding="utf-8"))
    found: dict[str, list[str]] = {}
    for name, value in _PATCHLEVEL.findall(text):
        found.setdefault(name, []).append(value)
    if found != {name: [value] for name, value in _BRIDGE_PRIVATE_VERSION.items()}:
        raise PrivateHeaderError(
            "the C-API bridge exports the private entries of "
            f"{_BRIDGE_PRIVATE_VERSION}; these headers define {found}"
        )


def write_private_headers(
    out: Path, *, include: Path, sources: Sequence[Path], sdk_headers: Iterable[Path]
) -> None:
    """Write the private names of one pinned module below the include root `out`.

    `include` is the pinned `Include` directory. `sources` are the module's own
    C files. `sdk_headers` is the closure that `c_api_header_closure` gives for
    the target Python version. Each internal header that the module includes
    becomes a file that includes the one projection.
    """
    _require_bridge_version(include)
    walk = _HeaderWalk((include, include / "internal"))
    walk.read(include / "Python.h")
    module = ""
    for source in sources:
        text = _uncommented(source.read_text(encoding="utf-8"))
        module += f"{text}\n"
        for name in _INCLUDE.findall(text):
            if (include / "internal" / name).is_file() or (include / name).is_file():
                walk.include(name, (), include / "internal" / name, False)
    pinned: dict[str, list[_Definition]] = {}
    for definition in walk.definitions:
        for name in definition.names:
            pinned.setdefault(name, []).append(definition)
    declared = _HeaderWalk(())
    for header in sdk_headers:
        declared.read(header)
    sdk = frozenset(name for found in declared.definitions for name in found.names)
    projection = _Projection(pinned, sdk)
    without_literals = re.sub(r'"(?:\\.|[^"\\\n])*"', '""', module)
    for name in dict.fromkeys(_IDENTIFIER.findall(without_literals)):
        projection.add(name)
    macros = _global_object_macros(include, without_literals)
    ordered = [
        *walk.system_includes,
        *(
            projection.chosen[found]
            for found in walk.definitions
            if found in projection.chosen
        ),
    ]
    body: list[str] = []
    for definition in dict.fromkeys(ordered):
        body += [f"#if {condition}" for condition in definition.conditions]
        body.append(definition.text)
        body += ["#endif" for _ in definition.conditions]
    out.mkdir(parents=True)
    (out / "_molt_private.h").write_text(
        "\n".join(
            [
                "/* GENERATED by molt.cpython_private_header from pinned CPython headers. */",
                "#pragma once",
                '#include "Python.h"',
                *macros,
                *body,
                "",
            ]
        ),
        encoding="utf-8",
    )
    for name in dict.fromkeys(_INCLUDE.findall(module)):
        if (include / "internal" / name).is_file():
            (out / name).write_text('#include "_molt_private.h"\n', encoding="utf-8")
