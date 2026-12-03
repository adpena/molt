import builtins
import importlib
import itertools
import types
import json
import sys
import subprocess
import tempfile
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "import.registry_selection"


def observe(retained, exposed, api):
    name = "_molt_formal_registry_probe"
    registry = sys.modules
    finders = sys.meta_path
    assert name not in registry
    original, shadow = types.ModuleType(name), types.ModuleType(name)
    if retained == "live":
        registry[name] = original
    elif retained == "blocked":
        registry[name] = None
    try:
        sys.meta_path = []
        if exposed == "deleted":
            del sys.modules
        elif exposed == "empty":
            sys.modules = {}
        elif exposed == "shadow":
            sys.modules = {name: shadow}
        elif exposed == "blocked":
            sys.modules = {name: None}
        elif exposed == "none":
            sys.modules = None
        action = builtins.__import__ if api == "builtin" else importlib.import_module
        try:
            value = action(name)
        except (AttributeError, ModuleNotFoundError) as exc:
            return type(exc).__name__
        return "original" if value is original else "shadow" if value is shadow else "other"
    finally:
        sys.modules = registry
        sys.meta_path = finders
        registry.pop(name, None)


def scenarios():
    return [dict(retained=r, exposed=e, api=a) for r, e, a in itertools.product(
        ("absent", "blocked", "live"),
        ("same", "deleted", "empty", "shadow", "blocked", "none"),
        ("builtin", "importlib"),
    )]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_import_registry_selection.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    reference_rows = scenarios()
    rows = reference_rows
    expected = [observe(**row) for row in reference_rows]
    with tempfile.TemporaryDirectory(prefix="molt-import-registry-") as d:
        request = Path(d) / "request.json"

        def run(records):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": records}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(rows), len(rows))
        compare_rows(checker, OP, rows, expected, reply)
        for invalid in (dict(rows[0], retained="unknown"), dict(rows[0], exposed="unknown"),
                        dict(rows[0], api="unknown")):
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, reply, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "ImportFromMetadata.lean",
    ])
    print(f"{len(rows)} import registry selection observations matched CPython "
          f"{sys.version.split()[0]}; 3 invalid requests rejected")


if __name__ == "__main__":
    main()
