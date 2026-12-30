"""Derive how pinned CPython parses the arguments of each public C function
and of each method of a builtin type.

A builtin's argument-count text comes from the parser its C function calls, not
from its signature: `METH_FASTCALL` alone covers two texts. `capture` reads the
module's whole method table and the C functions it names in checkouts at the
pinned revisions, and writes one file for each module. A file depends on the
pinned source only, so two changes that add public rows merge without a new
capture. `load_conventions` reads the files and refuses a declared signature
that CPython does not have.
"""

from __future__ import annotations

import argparse
from collections.abc import Mapping
from dataclasses import dataclass
from enum import StrEnum
import itertools
import json
from pathlib import Path
import re
import sys

_REPO_ROOT = Path(__file__).resolve().parents[2]
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tools.import_file import bind_repository_imports  # noqa: E402

bind_repository_imports(__file__)

from tools.command_execution import CommandExecutor  # noqa: E402
from tools.cpython_regrtest import load_cpython_sources  # noqa: E402
from tools.public_objects import (  # noqa: E402
    PublicObjectIdentity,
    PublicSignature,
    load_builtin_type_names,
    load_public_objects,
)

RECEIPTS = _REPO_ROOT / "config/pinned_call_conventions"
SCHEMA = "molt.pinned-call-conventions.v1"
COMMANDS = CommandExecutor.for_file(__file__, stem="MOLT_PROOF")


def _git(root: Path, *arguments: str) -> str:
    return COMMANDS.run(
        ["git", "-C", str(root), *arguments],
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=True,
    ).stdout.strip()


class CallConvention(StrEnum):
    NO_ARGUMENTS = "no_arguments"  # METH_NOARGS
    ONE_OBJECT = "one_object"  # METH_O
    POSITIONAL = "positional"  # METH_FASTCALL, _PyArg_CheckPositional
    UNPACK_TUPLE = "unpack_tuple"  # METH_VARARGS, PyArg_UnpackTuple
    PARSE_STACK = "parse_stack"  # _PyArg_ParseStack
    KEYWORDS = "keywords"  # _PyArg_UnpackKeywords
    VARIADIC = "variadic"  # METH_FASTCALL without a parser
    OWN_TEXT = "own_text"  # the C function writes its own error text


@dataclass(frozen=True)
class CallShape:
    """One preprocessor variant of the C function."""

    convention: CallConvention
    minimum: int | None = None
    maximum: int | None = None
    # `_keywords[]`: a positional-only parameter is the empty string.
    keywords: tuple[str, ...] = ()

    def admits(self, signature: PublicSignature) -> bool:
        fixed = len(signature.posonly) + len(signature.positional)
        required = fixed - len(signature.defaults)
        named = signature.positional or signature.kwonly
        starred = signature.vararg or signature.varkw
        match self.convention:
            case CallConvention.NO_ARGUMENTS:
                return signature.arity == 0
            case CallConvention.ONE_OBJECT:
                return signature.arity == required == len(signature.posonly) == 1
            case CallConvention.POSITIONAL | CallConvention.UNPACK_TUPLE:
                return not (named or starred) and (required, fixed) == (
                    self.minimum,
                    self.maximum,
                )
            case CallConvention.PARSE_STACK:
                return not (named or starred)
            case CallConvention.KEYWORDS:
                names = ("",) * len(signature.posonly)
                names += signature.positional + signature.kwonly
                return not starred and (required, fixed, names) == (
                    self.minimum,
                    self.maximum,
                    self.keywords,
                )
            case CallConvention.VARIADIC:
                return signature.vararg is not None and signature.arity == 1
            case CallConvention.OWN_TEXT:
                return True


def signature_at(identity: PublicObjectIdentity, minor: int) -> PublicSignature | None:
    if minor < 14 and identity.call_before_314 is not None:
        return identity.call_before_314
    return identity.call


def public_rows(minor: int) -> dict[str, tuple[str, str, PublicSignature]]:
    """Runtime name to (C module, attribute, declared signature)."""
    rows = {}
    for runtime, identity in load_public_objects().items():
        signature = signature_at(identity, minor)
        if signature is None or identity.min_python_minor > minor:
            continue
        module, _, name = identity.bindings[0].rpartition(".")
        if minor >= 15 and identity.module_315 is not None:
            module = identity.module_315
        rows[runtime] = (module, name, signature)
    return rows


def _braced(text: str, start: int) -> str:
    """The text inside the brace pair that opens at or after `start`."""
    opened = text.index("{", start)
    depth = 0
    for index in range(opened, len(text)):
        depth += {"{": 1, "}": -1}.get(text[index], 0)
        if depth == 0:
            return text[opened + 1 : index]
    raise ValueError("unbalanced braces in pinned C source")


def _without_comments(text: str) -> str:
    """C text without comments; a string literal keeps its `//`."""
    return re.sub(
        r'("(?:\\.|[^"\\\n])*"|\'(?:\\.|[^\'\\\n])*\')|/\*.*?\*/|//[^\n]*',
        lambda match: match[1] or " ",
        text,
        flags=re.S,
    )


def _module_methods(text: str) -> dict[str, str]:
    """Module name to the name of its method table."""
    found = {}
    for match in re.finditer(r"\bPyModuleDef\s+\w+\s*=\s*\{", text):
        body = _braced(text, match.start())
        name = re.search(r"\.m_name\s*=\s*(\"[\w.]+\"|\w+)", body)
        table = re.search(r"\.m_methods\s*=\s*(\w+)", body)
        if name is None:
            fields = [field.strip() for field in body.split(",")]
            if len(fields) < 5 or not fields[1].startswith('"'):
                continue
            names, methods = [fields[1].strip('"')], fields[4]
        else:
            if table is None:
                continue
            token, methods = name[1], table[1]
            names = (
                [token.strip('"')]
                if token.startswith('"')
                else re.findall(
                    rf'^#\s*define\s+{re.escape(token)}\s+"([\w.]+)"', text, re.M
                )
            )
        for value in names:
            found[value] = methods
    return found


# Field positions of `struct _typeobject` after the object header.
_TYPE_NAME, _TYPE_METHODS = 0, 26


def _initializers(body: str) -> list[str]:
    """The comma-separated initializers of one brace list."""
    found, start, depth = [], 0, 0
    for match in re.finditer(r'"(?:\\.|[^"\\])*"|[({[]|[)}\]]|,', body):
        token = match[0]
        if token in "({[":
            depth += 1
        elif token in ")}]":
            depth -= 1
        elif token == "," and depth == 0:
            found.append(body[start : match.start()].strip())
            start = match.end()
    return [*found, body[start:].strip()]


def _type_methods(text: str) -> dict[str, str]:
    """C type name to the name of its method table."""
    found = {}
    for match in re.finditer(r"\bPyTypeObject\s+\w+\s*=\s*\{", text):
        # Named slots follow the positional ones. The header macro has no comma
        # after it, so the first field also holds the slot that follows it.
        fields = _initializers(_braced(text, match.start()))
        slots = {
            named[1]: named[2]
            for field in fields
            if (named := re.search(r"\.(tp_\w+)\s*=\s*(.*)$", field, re.S))
        }
        positional = list(itertools.takewhile(lambda field: "=" not in field, fields))
        name = slots.get("tp_name") or positional[_TYPE_NAME]
        table = slots.get("tp_methods") or (
            positional[_TYPE_METHODS] if len(positional) > _TYPE_METHODS else "0"
        )
        spelled = re.search(r'"([\w.]+)"$', name)
        table = table.rpartition(")")[2].strip()
        if spelled is not None and table not in ("0", "NULL"):
            found[spelled[1]] = table
    return found


_ENTRY = re.compile(
    r'\{\s*"(?P<name>\w+)"\s*,\s*(?P<target>[^,{}]+?)\s*,'
    r"\s*(?P<flags>METH_\w+(?:\s*\|\s*METH_\w+)*)\s*[,}]"
)


def _table_entries(text: str, table: str) -> dict[str, set[tuple[str, str]]]:
    """Each name of the table to its (C function, flags) variants."""
    declaration = re.search(
        rf"\bPyMethodDef\s+{re.escape(table)}\s*\[\]\s*=\s*\{{", text
    )
    if declaration is None:
        raise ValueError(f"no method table {table}")
    body = _braced(text, declaration.start())
    for macro in set(re.findall(r"\b\w+_METHODDEF\b", body)):
        body += "\n".join(
            re.findall(rf"^#\s*define {macro}\b((?:[^\n]*\\\n)*[^\n]*)", text, re.M)
        ).replace("\\\n", " ")
    entries: dict[str, set[tuple[str, str]]] = {}
    found = list(_ENTRY.finditer(body))
    if len(found) != len(re.findall(r'\{\s*"\w+"', body)):
        raise ValueError(f"{table} has an entry this reader cannot parse")
    for entry in found:
        function = re.findall(r"\w+", entry["target"])[-1]
        flags = re.sub(r"\s", "", entry["flags"])
        entries.setdefault(entry["name"], set()).add((function, flags))
    return entries


def _function_bodies(text: str, function: str) -> list[str]:
    return [
        _braced(text, match.end() - 1)
        for match in re.finditer(
            rf"^{re.escape(function)}\((?:[^;{{]*?)\)\s*\{{", text, re.M
        )
    ]


# How the call finds its receiver. The argument parser does not depend on it.
_RECEIVER_FLAGS = frozenset({"METH_CLASS", "METH_STATIC", "METH_COEXIST"})


def _shape(body: str, flags: str) -> CallShape:
    if flags == "METH_NOARGS":
        return CallShape(CallConvention.NO_ARGUMENTS)
    if flags == "METH_O":
        return CallShape(CallConvention.ONE_OBJECT)
    if "METH_KEYWORDS" in flags:
        call = re.search(
            r"_PyArg_UnpackKeywords\(.*?&_parser,\s*(\d+),\s*(\d+),\s*\d+", body, re.S
        )
        names = re.search(r"\b_keywords\[\]\s*=\s*\{(.*?)\}", body, re.S)
        if call is not None and names is not None:
            return CallShape(
                CallConvention.KEYWORDS,
                int(call[1]),
                int(call[2]),
                tuple(re.findall(r'"(\w*)"', names[1])),
            )
        return CallShape(CallConvention.OWN_TEXT)
    for convention, required, parser in (
        (
            CallConvention.POSITIONAL,
            "METH_FASTCALL",
            r'_PyArg_CheckPositional\("\w+",[^,]+',
        ),
        (
            CallConvention.UNPACK_TUPLE,
            "METH_VARARGS",
            r'\bPyArg_UnpackTuple\(args,\s*"\w+"',
        ),
    ):
        count = re.search(parser + r",\s*(\d+),\s*(\d+)", body)
        if count is not None and flags == required:
            return CallShape(convention, int(count[1]), int(count[2]))
    if flags == "METH_FASTCALL" and re.search(r"\b_PyArg_ParseStack\(", body):
        return CallShape(CallConvention.PARSE_STACK)
    if flags == "METH_FASTCALL" and not re.search(
        r"\bPyArg_|\b_PyArg_|PyExc_TypeError", body
    ):
        return CallShape(CallConvention.VARIADIC)
    return CallShape(CallConvention.OWN_TEXT)


def _pinned_text(root: Path, relative: str, blobs: dict[str, str]) -> str:
    """Read one file and record its blob; an edited file is not the pin."""
    recorded = _git(root, "rev-parse", f"HEAD:{relative}")
    actual = _git(root, "hash-object", "--no-filters", relative)
    if recorded != actual:
        raise ValueError(f"{root / relative} differs from the pinned commit")
    blobs[relative] = recorded
    return _without_comments((root / relative).read_text(encoding="utf-8"))


def _shape_row(shape: CallShape) -> dict:
    row: dict = {"convention": shape.convention.value}
    if shape.minimum is not None:
        row |= {"minimum": shape.minimum, "maximum": shape.maximum}
    if shape.keywords:
        row["keywords"] = list(shape.keywords)
    return row


def _loaded_shape(row: dict) -> CallShape:
    return CallShape(
        CallConvention(row["convention"]),
        row.get("minimum"),
        row.get("maximum"),
        tuple(row.get("keywords", ())),
    )


def _capture_release(root: Path, revision: str, wanted: set[str]) -> dict[str, dict]:
    """Each wanted module that the release defines to its parsers."""
    head = _git(root, "rev-parse", "HEAD")
    if head != revision:
        raise ValueError(f"{root} is at {head}, not at the pin {revision}")
    modules: dict[str, dict] = {}
    for directory in ("Modules", "Python"):
        for path in sorted((root / directory).glob("*.c")):
            text = path.read_text(encoding="utf-8")
            if "PyModuleDef" not in text:
                continue
            for module, table in _module_methods(_without_comments(text)).items():
                if module not in wanted:
                    continue
                if module in modules:
                    raise ValueError(f"two C definitions of module {module}")
                blobs: dict[str, str] = {}
                source = _pinned_text(root, path.relative_to(root).as_posix(), blobs)
                clinic = path.parent / "clinic" / f"{path.name}.h"
                if clinic.is_file():
                    source += "\n" + _pinned_text(
                        root, clinic.relative_to(root).as_posix(), blobs
                    )
                modules[module] = {
                    "revision": revision,
                    "blobs": blobs,
                    "functions": _functions(source, table),
                }
    for path in sorted((root / "Objects").glob("*.c")) + [
        root / "Python/bltinmodule.c"
    ]:
        types = _type_methods(_without_comments(path.read_text(encoding="utf-8")))
        types = {
            receipt: table
            for name, table in types.items()
            if (receipt := type_receipt(name)) in wanted
        }
        if not types:
            continue
        blobs = {}
        source = _pinned_text(root, path.relative_to(root).as_posix(), blobs)
        clinic = path.parent / "clinic" / f"{path.name}.h"
        if clinic.is_file():
            source += "\n" + _pinned_text(
                root, clinic.relative_to(root).as_posix(), blobs
            )
        for receipt, table in types.items():
            if receipt in modules:
                raise ValueError(f"two C definitions of {receipt}")
            modules[receipt] = {
                "revision": revision,
                "blobs": blobs,
                "functions": _functions(source, table),
            }
    return modules


def type_receipt(c_type: str) -> str:
    """The receipt that holds the methods of a builtin type."""
    return f"builtins.{c_type}"


def _functions(source: str, table: str) -> dict[str, list[dict]]:
    functions = {}
    for name, variants in sorted(_table_entries(source, table).items()):
        shapes = set()
        for function, flags in variants:
            parser = "|".join(
                flag for flag in flags.split("|") if flag not in _RECEIVER_FLAGS
            )
            # These two need no body: the interpreter counts the arguments.
            bodies = (
                [""]
                if parser in ("METH_NOARGS", "METH_O")
                else _function_bodies(source, function)
            )
            shapes |= {_shape(body, parser) for body in bodies}
        functions[name] = [
            _shape_row(shape)
            for shape in sorted(
                shapes or {CallShape(CallConvention.OWN_TEXT)}, key=repr
            )
        ]
    return functions


def render(module: str, releases: Mapping[str, dict]) -> str:
    """One function on one line, so a text merge joins by function."""
    lines = [
        "{",
        f' "schema": {json.dumps(SCHEMA)},',
        f' "module": {json.dumps(module)},',
        ' "releases": {',
    ]
    for index, (release, captured) in enumerate(sorted(releases.items())):
        functions = sorted(captured["functions"].items())
        lines += [
            f"  {json.dumps(release)}: {{",
            f'   "revision": {json.dumps(captured["revision"])},',
            f'   "blobs": {json.dumps(captured["blobs"], sort_keys=True)},',
            '   "functions": {',
            ",\n".join(
                f"    {json.dumps(name)}: {json.dumps(shapes)}"
                for name, shapes in functions
            ),
            "   }",
            "  }" + ("," if index + 1 < len(releases) else ""),
        ]
    return "\n".join([*lines, " }", "}", ""])


def capture(roots: list[Path], modules: list[str]) -> dict[Path, str]:
    pins = load_cpython_sources()
    tags = {source.tag: source for source in pins.values()}
    wanted = {path.stem for path in RECEIPTS.glob("*.json")} | set(modules)
    for release in pins:
        wanted |= {row[0] for row in public_rows(_minor(release)).values()}
    wanted |= {type_receipt(c_type) for c_type in load_builtin_type_names().values()}
    releases: dict[str, dict[str, dict]] = {}
    for root in roots:
        source = tags.get(root.name)
        if source is None:
            raise ValueError(f"{root}: name the checkout after its pinned tag")
        for module, captured in _capture_release(root, source.revision, wanted).items():
            releases.setdefault(module, {})[source.python] = captured
    if absent := wanted - releases.keys():
        raise ValueError(f"no C definition of {sorted(absent)}")
    return {
        RECEIPTS / f"{module}.json": render(module, captured)
        for module, captured in releases.items()
    }


def _minor(release: str) -> int:
    return int(release.partition(".")[2])


def load_receipts() -> dict[str, dict[str, dict]]:
    """Release to module to capture; refuse a file that the tool did not write."""
    pins = load_cpython_sources()
    result: dict[str, dict[str, dict]] = {}
    for path in sorted(RECEIPTS.glob("*.json")):
        text = path.read_text(encoding="utf-8")
        document = json.loads(text)
        module, releases = document["module"], document["releases"]
        if path.stem != module or text != render(module, releases):
            raise ValueError(f"{path}: capture it again")
        for release, captured in releases.items():
            if release not in pins or captured["revision"] != pins[release].revision:
                raise ValueError(
                    f"{path}: {release} is not at its pin; capture it again"
                )
            result.setdefault(release, {})[module] = captured
    return result


def load_conventions() -> Mapping[str, Mapping[str, CallConvention | None]]:
    """Release to runtime name to convention; None for a release without a capture."""
    result: dict[str, dict[str, CallConvention | None]] = {}
    receipts = load_receipts()
    problems = []
    for release in load_cpython_sources():
        rows = public_rows(_minor(release))
        captured = receipts.get(release)
        if captured is None:
            result[release] = dict.fromkeys(rows)
            continue
        result[release] = {}
        for runtime, (module, name, signature) in rows.items():
            if module not in captured:
                problems.append(f"{module} on {release} has no capture")
                continue
            shapes = [
                _loaded_shape(row)
                for row in captured[module]["functions"].get(name, ())
            ]
            if len({shape.convention for shape in shapes}) != 1 or not any(
                shape.admits(signature) for shape in shapes
            ):
                problems.append(
                    f"{runtime}: {module}.{name} on {release} is {shapes}, "
                    f"not {signature}"
                )
                continue
            result[release][runtime] = shapes[0].convention
    if problems:
        raise ValueError(
            "declared signatures that CPython does not have:\n" + "\n".join(problems)
        )
    return result


def load_method_shapes() -> dict[str, dict[str, dict[str, CallShape | None]]]:
    """Runtime class field to method to release to shape.

    None: a C function that writes its own text, or two preprocessor variants
    that differ. A release without a capture has no entry.
    """
    result: dict[str, dict[str, dict[str, CallShape | None]]] = {}
    for release, captured in load_receipts().items():
        for field, c_type in load_builtin_type_names().items():
            receipt = captured.get(type_receipt(c_type))
            for name, rows in (receipt or {"functions": {}})["functions"].items():
                shape = _loaded_shape(rows[0]) if len(rows) == 1 else None
                if shape and shape.convention is CallConvention.OWN_TEXT:
                    shape = None
                result.setdefault(field, {}).setdefault(name, {})[release] = shape
    if absent := load_builtin_type_names().keys() - result.keys():
        raise ValueError(f"no captured methods of {sorted(absent)}")
    return result


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture", nargs="+", type=Path, metavar="CHECKOUT")
    parser.add_argument("--module", action="append", default=[])
    arguments = parser.parse_args(argv)
    if arguments.capture:
        RECEIPTS.mkdir(exist_ok=True)
        roots = [root.resolve() for root in arguments.capture]
        for path, text in capture(roots, arguments.module).items():
            path.write_text(text, encoding="utf-8")
    load_conventions()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
