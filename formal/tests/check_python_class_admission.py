"""Compare class pattern admission against CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import (CapturedWitness, compare_rows, read_reply,
                                  record_reference_pass, require_equal)


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython" or not __debug__:
        raise SystemExit("usage (unoptimized CPython): check_python_class_admission.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "pattern.class_admission"
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/match_class_admission_protocol.py"
    snapshot = CapturedWitness.read(fixture)
    witness = snapshot.namespace()
    rows = list(witness["cases"]())
    with tempfile.TemporaryDirectory(prefix="molt-class-admission-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = [witness["observe"](row) for row in rows]
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("operand", "invalid"), ("args", "unknown"), ("exact_subject", 3)):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, fixture,
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "DescriptorRead.lean",
    ], executed_fixture=fixture, executed_fixture_sha256=snapshot.digest)
    print(f"{len(rows)} class admission traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
