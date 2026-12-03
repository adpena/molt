"""Observe captured builtins and statement-import hook call conventions."""
import builtins
import itertools
import json
import subprocess
import sys
import tempfile
from pathlib import Path
from types import SimpleNamespace

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "import.statement_hook"


def observe(from_import, mutation):
    global __builtins__
    original = builtins.__import__
    namespace = globals()
    events = []

    def make_hook(label):
        def hook(name, global_dict, local_dict, fromlist, level):
            events.append([
                label, name, global_dict is namespace, local_dict is None,
                None if fromlist is None else list(fromlist), level,
            ])
            return SimpleNamespace(__name__=label, sep=label)
        return hook

    old = dict(vars(builtins), __import__=make_hook("old"))
    new = dict(vars(builtins), __import__=make_hook("new"))

    saved = __builtins__
    try:
        __builtins__ = old
        # Each definition captures the mapping active at its creation.
        def first():
            import os
            return "original" if os.__name__ == "os" else os.__name__

        def first_from():
            from os import sep
            return "original" if sep in ("/", "\\") else sep

        __builtins__ = new

        def second():
            import os
            return "original" if os.__name__ == "os" else os.__name__

        def second_from():
            from os import sep
            return "original" if sep in ("/", "\\") else sep

        __builtins__ = old
        functions = (first_from, second_from) if from_import else (first, second)

        def call(func):
            events.clear()
            try:
                result = ["returned", func()]
            except ImportError as error:
                result = ["raised", type(error).__name__]
            return result + [events.copy()]

        before = [call(f) for f in functions]
        if mutation == "replace":
            new["__import__"] = make_hook("updated")
        elif mutation == "delete":
            del new["__import__"]
        else:
            new["__import__"] = original
        return before + [call(f) for f in functions]
    finally:
        __builtins__ = saved


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_import_statement_hook.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    rows = [dict(from_import=from_import, mutation=mutation)
            for from_import, mutation in itertools.product(
                (False, True), ("replace", "delete", "restore"))]
    expected = [observe(**row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-import-statement-") as folder:
        request = Path(folder) / "request.json"

        def run(inputs):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": inputs}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(rows), len(rows))
        compare_rows(checker, OP, rows, expected, reply)
        for bad in (dict(rows[0], mutation="remove-global"), dict(rows[0], from_import="yes")):
            require_equal(checker, OP, bad, 2, run([bad]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, reply, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "ImportFromMetadata.lean",
    ])
    print(f"{len(rows) * 4} statement import hook calls matched CPython {sys.version.split()[0]}; "
          "2 invalid requests rejected")


if __name__ == "__main__":
    main()
