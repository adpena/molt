#!/usr/bin/env python3
"""Compute lexical-cell observations with actual CPython cells and closures."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from types import CellType, FunctionType

from conformance_evidence import compare_rows, read_reply, require_equal

EMPTY = object()


def event(kind, name, **fields):
    return {"event": kind, "name": name, **fields}


def value(kind, name, contents, number=0, **extra):
    if contents in ("int", "finalizer"):
        extra["value"] = number
    return event(kind, name, contents=contents, **extra)


def reads(name):
    return [event("read", name, mode=mode) for mode in ("descriptor", "free", "owner")]


def cases():
    yield [value("alloc", "a", "empty"), *reads("a")]
    yield [value("alloc", "a", "none"), *reads("a")]
    yield [
        value("alloc", "a", "int", 41), event("bind", "b", source="a"),
        event("same", "a", other="b"), value("write", "b", "int", 43, via="nonlocal"),
        *reads("a"), *reads("b"), value("write", "a", "empty"), *reads("b"),
        value("write", "b", "none", via="nonlocal"), *reads("a"),
    ]
    yield [
        value("alloc", "a", "int", 7), value("alloc", "b", "int", 7),
        event("same", "a", other="b"), value("write", "a", "none"), *reads("b"), *reads("a"),
    ]
    yield [
        value("alloc", "a", "int", -9), event("bind", "saved", source="a"),
        value("alloc", "a", "int", 1 << 100), *reads("saved"), *reads("a"),
        event("same", "saved", other="a"),
    ]
    yield [
        value("alloc", "a", "empty"), value("write", "a", "empty"), *reads("a"),
        value("write", "a", "int", -1, via="nonlocal"), *reads("a"),
    ]
    for via in ("descriptor", "nonlocal"):
        yield [
            value("alloc", "a", "empty"), event("bind", "alias", source="a"),
            value("alloc", "other", "int", 99),
            value("write", "a", "finalizer", 43), value("write", "alias", "int", 41, via=via),
            *reads("a"), *reads("alias"), *reads("other"),
        ]


def templates():
    x = None

    def load():
        return x

    def store(value):
        nonlocal x
        x = value

    return load.__code__, store.__code__


def owner_read(value):
    x = value

    def force_cell():
        return x

    if value is EMPTY:
        del x
    return x


def cpython(actions):
    bindings = {}
    outputs = []
    load, store = templates()

    def item(action):
        return {
            "empty": EMPTY, "none": None, "int": action.get("value"),
        }[action["contents"]]

    class Release:
        def __init__(self, cell, replacement):
            self.cell = cell
            self.replacement = replacement

        def __del__(self):
            cell = self.cell
            try:
                observed = {"return": cell.cell_contents}
            except ValueError:
                observed = {"raise": "ValueError"}
            outputs.append({"release_observed": observed})
            cell.cell_contents = self.replacement

    for action in actions:
        name = action["name"]
        match action["event"]:
            case "alloc":
                contents = item(action)
                bindings[name] = CellType() if contents is EMPTY else CellType(contents)
            case "bind":
                bindings[name] = bindings[action["source"]]
            case "write":
                cell = bindings[name]
                if action["contents"] == "finalizer":
                    cell.cell_contents = Release(cell, action["value"])
                    continue
                contents = item(action)
                if contents is EMPTY:
                    del cell.cell_contents
                elif action.get("via") == "nonlocal":
                    FunctionType(store, {}, closure=(cell,))(contents)
                else:
                    cell.cell_contents = contents
            case "same":
                outputs.append(bindings[name] is bindings[action["other"]])
            case "read":
                cell = bindings[name]
                try:
                    match action["mode"]:
                        case "descriptor":
                            observed = cell.cell_contents
                        case "free":
                            observed = FunctionType(load, {}, closure=(cell,))()
                        case "owner":
                            try:
                                contents = cell.cell_contents
                            except ValueError:
                                contents = EMPTY
                            observed = owner_read(contents)
                        case _:
                            raise AssertionError("unknown cell read mode")
                except (ValueError, NameError) as exc:
                    outputs.append({"raise": type(exc).__name__})
                else:
                    outputs.append({"return": observed})
            case _:
                raise AssertionError("unknown cell event")
    return outputs


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_cell_spec.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    operation = "state.closure_cell"
    inputs = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-cell-spec-") as tmp:
        request = Path(tmp) / "request.json"

        def run(actions):
            request.write_text(json.dumps({
                "version": 1, "operation": operation, "inputs": actions,
            }), encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, operation, run(inputs), len(inputs))
        compare_rows(checker, operation, inputs, [cpython(case) for case in inputs], actual)
        invalid = [event("bind", "a", source="missing")]
        require_equal(checker, operation, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    print(f"{len(inputs)} lexical-cell traces matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
