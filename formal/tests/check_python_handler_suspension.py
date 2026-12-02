"""Compare exception handler suspension and cleanup against CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from handler_suspension_reference import cases, observe
from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_handler_suspension.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "control.handler_suspension"
    rows = [dict(ending=ending, replace=replace) for ending, replace in cases()]
    with tempfile.TemporaryDirectory(prefix="molt-handler-suspension-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = json.loads(json.dumps([observe(**row) for row in rows]))
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("replace", 0), ("ending", 16), ("ending", "invalid")):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, script.with_name("handler_suspension_reference.py"),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "ControlProtocol.lean", spec_sources / "CellStore.lean",
        spec_sources / "GeneratorProtocol.lean",
    ])
    print(f"{len(rows)} handler suspension traces matched "
          f"CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
