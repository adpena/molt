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

OP = "import.registry_get"


def observe(retained, api, action):
    name = "_molt_formal_public_module_get_probe"
    registry = sys.modules
    assert name not in registry
    retained_module, old, new = (types.ModuleType(name) for _ in range(3))
    events = []
    marker = ValueError("lookup failure")

    class Rebound(dict):
        def get(self, key, *args):
            events.append("rebound.get")
            return super().get(key, *args)

    class Visible(dict):
        def get(self, key, *args):
            events.append("visible.get")
            if action == "replace":
                sys.modules = Rebound({name: new})
            elif action == "hide":
                del sys.modules
            elif action == "fail":
                raise marker
            return old

    if retained:
        registry[name] = retained_module
    try:
        sys.modules = Visible({name: old})
        call = builtins.__import__ if api == "builtin" else importlib.import_module
        try:
            value = call(name)
        except (AttributeError, ValueError) as exc:
            outcome = "same-error" if exc is marker else type(exc).__name__
        else:
            matches = [(retained_module, "retained"), (old, "old"), (new, "new")]
            outcome = next((label for obj, label in matches if value is obj), "other")
        return [events, outcome]
    finally:
        sys.modules = registry
        registry.pop(name, None)


def scenarios():
    return [dict(retained=r, api=a, action=x) for r, a, x in itertools.product(
        (False, True), ("builtin", "importlib"), ("stable", "replace", "hide", "fail")
    )]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_import_registry_get.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    reference_rows = scenarios()
    rows = [dict(row, minor=sys.version_info.minor) for row in reference_rows]
    expected = [observe(**row) for row in reference_rows]
    with tempfile.TemporaryDirectory(prefix="molt-import-registry-get-") as d:
        request = Path(d) / "request.json"

        def run(records):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": records}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(rows), len(rows))
        compare_rows(checker, OP, rows, expected, reply)
        for invalid in (dict(rows[0], action="unknown"), dict(rows[0], minor=11),
                        dict(rows[0], api="unknown")):
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, reply, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "ImportFromMetadata.lean",
    ])
    print(f"{len(rows)} public import registry get observations matched CPython "
          f"{sys.version.split()[0]}; 3 invalid requests rejected")


if __name__ == "__main__":
    main()
