#!/usr/bin/env python3
"""Compare the binding of already-evaluated arguments against actual CPython calls."""
import inspect
from itertools import product
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal


def binding(slots, args=(), kwargs=None):
    return {"slots": list(slots), "args": list(args),
            "kwargs": [list(pair) for pair in (kwargs or {}).items()]}


def empty():
    return binding(())


def fixed(a, /, b, *, c):
    return binding((a, b, c))


def defaults(a=1, /, b=2, *, c=3):
    return binding((a, b, c))


def collected(a, /, b=2, *args, c, **kwargs):
    return binding((a, b, c), args, kwargs)


def rest_only(*args, **kwargs):
    return binding((), args, kwargs)


def pos_capture(a=1, /, **kwargs):
    return binding((a,), kwargs=kwargs)


def project(fn):
    shape = {"posonly": [], "named": [], "kwonly": [], "varargs": False, "varkw": False}
    for p in inspect.signature(fn).parameters.values():
        match p.kind:
            case p.VAR_POSITIONAL:
                shape["varargs"] = True
            case p.VAR_KEYWORD:
                shape["varkw"] = True
            case _:
                name = {p.POSITIONAL_ONLY: "posonly", p.POSITIONAL_OR_KEYWORD: "named",
                        p.KEYWORD_ONLY: "kwonly"}[p.kind]
                shape[name].append({"name": p.name, "fallback": None if p.default is p.empty else p.default})
    return shape


def probes():
    for f, count, keys in product(
        (empty, fixed, defaults, collected, rest_only, pos_capture), range(5),
        ((), ("b",), ("c",), ("a",), ("a", "c"), ("c", "b"), ("z", "a", "c"),
         ("c", "a", "z"), ("a", "b", "c", "é"), ("z", "é")),
    ):
        args = list(range(100, 100 + count))
        kwargs = [[key, 200 + i] for i, key in enumerate(keys)]
        yield f, {"signature": project(f), "args": args, "kwargs": kwargs}


def reference(fn, row):
    try:
        return {"return": fn(*row["args"], **dict(row["kwargs"]))}
    except TypeError:
        return {"raise": "TypeError"}


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_call_spec.py /path/to/python_spec")
    executable = Path(sys.argv[1]).resolve(strict=True)
    operation = "call.bind"
    rows = list(probes())
    inputs = [row for _, row in rows]
    expected = [reference(fn, row) for fn, row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-call-spec-") as tmp:
        request = Path(tmp) / "request.json"

        def run(payload):
            request.write_text(json.dumps({"version": 1, "operation": operation, "inputs": payload}),
                               encoding="utf-8")
            return subprocess.run([executable, request], capture_output=True, text=True, timeout=20)

        result = read_reply(executable, operation, run(inputs), len(inputs))
        compare_rows(executable, operation, inputs, expected, result)
        invalid = dict(inputs[0], kwargs=[["a", 1], ["a", 2]])
        require_equal(executable, operation, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    print(f"{len(inputs)} call-binding cases matched CPython {sys.version.split()[0]}")


if __name__ == "__main__":
    main()
