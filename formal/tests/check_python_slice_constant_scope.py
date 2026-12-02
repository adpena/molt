"""Compare slice constant lifetime and pooling against CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from slice_constant_scope_reference import cases, observe
from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_slice_constant_scope.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "syntax.slice_constant_scope"
    rows = [dict(case=label, minor=sys.version_info.minor) for label in cases()]
    with tempfile.TemporaryDirectory(prefix="molt-slice-constant-scope-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = json.loads(json.dumps([observe(row['case']) for row in rows]))
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("case", 0), ("minor", 16), ("case", "invalid")):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, script.with_name("slice_constant_scope_reference.py"),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "ControlProtocol.lean",
    ])
    print(f"{len(rows)} slice constant scope traces matched "
          f"CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
