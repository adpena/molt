"""CPython oracle for exact built-in exception group partitioning."""

import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "exception.group_partition"
KINDS = {t.__name__: t for t in (
    ValueError, TypeError, KeyboardInterrupt, GeneratorExit, Exception, BaseException,
    ExceptionGroup, BaseExceptionGroup)}
LEAVES = {"v0": ValueError, "v1": ValueError, "t0": TypeError,
          "k0": KeyboardInterrupt, "e0": GeneratorExit}


def observe(case):
    original = {}
    events = []

    def build(node):
        if isinstance(node, str):
            out = LEAVES[node](node)
            original[node] = out
            return out
        name = node["name"]
        out = BaseExceptionGroup(name, [build(child) for child in node["items"]])
        try:
            raise out
        except BaseExceptionGroup as exc:
            assert exc is out
        out.__cause__ = ValueError("cause:" + name)
        out.__context__ = TypeError("context:" + name)
        out.add_note("note:" + name)
        original[name] = out
        return out

    def label(exc):
        return exc.message if isinstance(exc, BaseExceptionGroup) else str(exc)

    def describe(exc):
        if exc is None:
            return None
        name = label(exc)
        source = original[name]
        if not isinstance(exc, BaseExceptionGroup):
            assert exc is source
            return name
        assert exc.__cause__ is source.__cause__
        assert exc.__context__ is source.__context__
        assert exc.__traceback__ is source.__traceback__
        assert exc.__notes__ == source.__notes__
        if exc is not source:
            assert exc.__notes__ is not source.__notes__
        return dict(name=name, kind=type(exc).__name__, same=exc is source,
                    items=[describe(child) for child in exc.exceptions])

    group = build(case["tree"])
    if case["mode"] == "class":
        selector = KINDS[case["match"]]
    else:
        def selector(exc):
            name = label(exc)
            events.append(name)
            return name == case["match"]

    if case["operation"] == "split":
        same, rest = group.split(selector)
    else:
        same, rest = group.subgroup(selector), None
    return dict(matched=describe(same), rest=describe(rest), events=events)


def group(name, *items):
    return {"name": name, "items": items}


def cases():
    fixtures = (
        group("root", "v0", "t0", "v1"),
        group("root", "v0", group("inner", "t0", "k0"), "v1"),
        group("root", group("inner", "v0", group("deep", "k0", "v1")), "e0", "t0"),
        group("root", group("inner", "v0", "v1"), group("deep", "t0")),
    )
    selections = [("class", kind) for kind in KINDS] + [
        ("predicate", name) for name in ("root", "inner", "deep", "v0", "k0", "no_match")
    ]
    return [dict(tree=tree, mode=mode, match=match, operation=operation)
            for tree, (mode, match), operation in itertools.product(
                fixtures, selections, ("split", "subgroup"))]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_exception_group.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = cases()
    with tempfile.TemporaryDirectory(prefix="molt-exception-partition-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        expected = [observe(case) for case in inputs]
        compare_rows(checker, OP, inputs, expected, actual)
        for changes in ({"mode": "other"}, {"operation": "cut"}, {"match": "RuntimeError"},
                        {"tree": group("empty")}, {"tree": "v0"}, {"tree": group("root", "unknown")}):
            invalid = dict(inputs[0], **changes)
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, inputs, expected, actual, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "ExceptionGroup.lean",
    ])
    print(f"{len(inputs)} exception-group partition traces matched CPython {sys.version.split()[0]}; "
          "6 invalid requests rejected")


if __name__ == "__main__":
    main()
