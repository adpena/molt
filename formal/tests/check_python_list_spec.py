#!/usr/bin/env python3
"""Compare the exact-list identity store against real CPython lists."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal


def event(kind, name, **fields):
    return {"event": kind, "name": name, **fields}


def integer(value):
    return {"kind": "int", "value": value}


def ref(name):
    return {"kind": "ref", "name": name}


def cases():
    start = event("alloc", "a", items=[integer(1), integer(2)])
    yield [
        start, event("alias", "b", source="a"), event("append", "b", item=integer(3)),
        event("same", "a", other="b"), event("read", "a"), event("read", "b"),
    ]
    yield [
        start, event("copy", "b", source="a"), event("append", "b", item=integer(3)),
        event("same", "a", other="b"), event("read", "a"), event("read", "b"),
    ]
    yield [
        start, event("alias", "b", source="a"), event("alloc", "a", items=[]),
        event("same", "a", other="b"), event("read", "a"), event("read", "b"),
    ]
    yield [
        event("alloc", "child", items=[integer(7)]), event("alloc", "parent", items=[ref("child")]),
        event("copy", "copy", source="parent"), event("same", "parent", other="copy"),
        event("append", "child", item=integer(8)), event("append", "copy", item=integer(9)),
        event("read", "child"), event("read", "parent"), event("read", "copy"),
    ]
    yield [
        start, event("copy", "a", source="a"), event("read", "a"),
        event("append", "a", item=integer(1 << 100)), event("read", "a"),
    ]
    yield [
        event("alloc", "a", items=[]), event("alloc", "b", items=[]),
        event("same", "a", other="b"), event("append", "a", item=integer(-5)),
        event("read", "b"), event("read", "a"),
    ]
    yield [
        event("alloc", "a", items=[]), event("append", "a", item=ref("a")),
        event("copy", "b", source="a"), event("same", "a", other="b"),
        event("read", "a"), event("read", "b"),
    ]
    yield [
        start, event("alloc", "holder", items=[ref("a"), ref("a")]),
        event("alias", "old", source="a"), event("alloc", "a", items=[]),
        event("append", "old", item=integer(11)), event("read", "holder"),
        event("read", "old"), event("read", "a"),
    ]


def cpython(actions):
    bindings = {}
    allocated = []
    observations = []

    def item(entry):
        return entry["value"] if entry["kind"] == "int" else bindings[entry["name"]]

    def snapshot(value):
        if type(value) is int:
            return {"int": value}
        return {"ref": next(i for i, obj in enumerate(allocated) if obj is value)}

    for action in actions:
        name = action["name"]
        match action["event"]:
            case "alloc":
                bindings[name] = [item(value) for value in action["items"]]
                allocated.append(bindings[name])
            case "alias":
                bindings[name] = bindings[action["source"]]
            case "copy":
                bindings[name] = bindings[action["source"]][:]
                allocated.append(bindings[name])
            case "append":
                bindings[name].append(item(action["item"]))
            case "read":
                observations.append([snapshot(value) for value in bindings[name]])
            case "same":
                observations.append(bindings[name] is bindings[action["other"]])
            case _:
                raise AssertionError("unrecognized test action")
    return observations


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_list_spec.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    operation = "state.exact_list"
    inputs = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-list-spec-") as tmp:
        request = Path(tmp) / "request.json"

        def run(actions):
            request.write_text(json.dumps({
                "version": 1, "operation": operation, "inputs": actions,
            }), encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        output = read_reply(checker, operation, run(inputs), len(inputs))
        compare_rows(checker, operation, inputs, [cpython(case) for case in inputs], output)
        invalid = [event("alias", "a", source="missing")]
        require_equal(checker, operation, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    print(f"{len(inputs)} list identity and mutation traces matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
