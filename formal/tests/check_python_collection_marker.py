"""Compare ABC registration and pattern marker inheritance with actual CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import (CapturedWitness, compare_rows, read_reply,
                                  record_reference_pass, require_equal)


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_collection_marker.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "pattern.collection_marker"
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/match_collection_marker_protocol.py"
    snapshot = CapturedWitness.read(fixture)
    witness = snapshot.namespace()
    rows = list(witness["cases"]())
    declarations = fixture.with_name("match_collection_marker_declaration.py")
    declaration_snapshot = CapturedWitness.read(declarations)
    declaration_witness = declaration_snapshot.namespace()
    declaration_rows = list(declaration_witness["cases"]())
    with tempfile.TemporaryDirectory(prefix="molt-collection-marker-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = [witness["observe"](row) for row in rows]
        compare_rows(checker, op, rows, expected, reply)
        declared_reply = read_reply(checker, op, run(declaration_rows), len(declaration_rows))
        declared_expected = [declaration_witness["observe"](row) for row in declaration_rows]
        compare_rows(checker, op, declaration_rows, declared_expected, declared_reply)
        for key, value in (("actions", False), ("actions", []), ("actions", ["root-map", "child-seq", "invalid"])):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
        for key, value in (("form", False), ("inherited", "both"), ("declaration", "unknown")):
            invalid = dict(declaration_rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, fixture,
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "MappingMatch.lean",
    ], executed_fixture=fixture, executed_fixture_sha256=snapshot.digest)
    record_reference_pass(checker, op, declaration_rows, declared_expected, declared_reply, [
        script, declarations, script.with_name("conformance_evidence.py"),
        spec_sources / "Main.lean", spec_sources / "MappingMatch.lean",
    ], executed_fixture=declarations, executed_fixture_sha256=declaration_snapshot.digest)
    print(f"{len(rows)} registrations and {len(declaration_rows)} declarations matched "
          f"CPython {sys.version.split()[0]}; 6 invalid requests rejected")


if __name__ == "__main__":
    main()
