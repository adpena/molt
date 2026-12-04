"""Compare exact public import registry callback observations against Lean."""

import json
import sys
import subprocess
import tempfile
from pathlib import Path

from conformance_evidence import (CapturedWitness, compare_rows, read_reply,
                                  record_reference_pass, require_equal)

OP = "import.registry_get"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython" or not __debug__:
        raise SystemExit("usage (unoptimized CPython): check_python_import_registry_get.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/import_registry_get_lifecycle.py"
    snapshot = CapturedWitness.read(fixture)
    witness = snapshot.namespace()
    reference_rows = witness["scenarios"]()
    rows = [dict(row, minor=sys.version_info.minor) for row in reference_rows]
    expected = [witness["observe"](**row) for row in reference_rows]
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
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, reply, [
        script, fixture, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "ImportFromMetadata.lean",
    ], executed_fixture=fixture, executed_fixture_sha256=snapshot.digest)
    print(f"{len(rows)} public import registry get observations matched CPython "
          f"{sys.version.split()[0]}; 3 invalid requests rejected")


if __name__ == "__main__":
    main()
