"""Compare structural sequence unpack and wildcard effects against CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import (CapturedWitness, compare_rows, read_reply,
                                  record_reference_pass, require_equal)


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_sequence_match.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "pattern.sequence_unpack"
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/match_sequence_unpack_callbacks.py"
    custody = fixture.with_name("match_fixed_sequence_output_custody.py")
    snapshot = CapturedWitness.read(fixture)
    custody_snapshot = CapturedWitness.read(custody)
    comparison = fixture.with_name("match_fixed_comparison_suffix_custody.py")
    comparison_snapshot = CapturedWitness.read(comparison)
    witness = snapshot.namespace()
    rows = list(witness["cases"]())
    custody_witness = custody_snapshot.namespace()
    custody_rows = list(custody_witness["cases"]())
    custody_expected = json.loads(json.dumps([custody_witness["observe"](row) for row in custody_rows]))
    comparison_witness = comparison_snapshot.namespace()
    comparison_rows = list(comparison_witness["cases"]())
    comparison_expected = json.loads(json.dumps([comparison_witness["observe"](row) for row in comparison_rows]))
    nested = fixture.with_name("match_nested_fixed_subject_custody.py")
    nested_snapshot = CapturedWitness.read(nested)
    nested_witness = nested_snapshot.namespace()
    nested_rows = list(nested_witness["cases"]())
    nested_expected = json.loads(json.dumps([nested_witness["observe"](row) for row in nested_rows]))
    with tempfile.TemporaryDirectory(prefix="molt-sequence-match-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = [witness["observe"](row) for row in rows]
        compare_rows(checker, op, rows, expected, reply)
        custody_reply = read_reply(checker, op, run(custody_rows), len(custody_rows))
        compare_rows(checker, op, custody_rows, custody_expected, custody_reply)
        comparison_reply = read_reply(checker, op, run(comparison_rows), len(comparison_rows))
        compare_rows(checker, op, comparison_rows, comparison_expected, comparison_reply)
        nested_reply = read_reply(checker, op, run(nested_rows), len(nested_rows))
        compare_rows(checker, op, nested_rows, nested_expected, nested_reply)
        live = next(row for row in rows if row["pattern"] == "two-live-suffixes")
        invalid_rows = [
            dict(rows[0], pattern="invalid"), dict(rows[0], length=0),
            dict(rows[0], iterator="unknown"), dict(live, first=5),
            dict(live, second=-1), dict(live, fault="unknown"),
            dict(custody_rows[0], position=2), dict(custody_rows[0], behavior="unknown"),
            dict(comparison_rows[0], position=2), dict(comparison_rows[0], behavior="unknown"),
            dict(nested_rows[0], behavior="unknown"), {"pattern": "nested-fixed-subject-custody"},
        ]
        for invalid in invalid_rows:
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, fixture,
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "SequenceMatch.lean",
    ], executed_fixture=fixture, executed_fixture_sha256=snapshot.digest)
    record_reference_pass(checker, op, custody_rows, custody_expected, custody_reply, [
        script, custody, script.with_name("conformance_evidence.py"),
        spec_sources / "Main.lean", spec_sources / "SequenceMatch.lean",
    ], executed_fixture=custody, executed_fixture_sha256=custody_snapshot.digest)
    record_reference_pass(checker, op, comparison_rows, comparison_expected, comparison_reply, [
        script, comparison, script.with_name("conformance_evidence.py"),
        spec_sources / "Main.lean", spec_sources / "SequenceMatch.lean",
    ], executed_fixture=comparison, executed_fixture_sha256=comparison_snapshot.digest)
    record_reference_pass(checker, op, nested_rows, nested_expected, nested_reply, [
        script, nested, script.with_name("conformance_evidence.py"),
        spec_sources / "Main.lean", spec_sources / "SequenceMatch.lean",
    ], executed_fixture=nested, executed_fixture_sha256=nested_snapshot.digest)
    print(f"{len(rows)} extraction, {len(custody_rows)} fixed output, and "
          f"{len(comparison_rows)} fixed comparison, and {len(nested_rows)} nested subject custody "
          f"sequence pattern traces matched CPython {sys.version.split()[0]}; "
          f"{len(invalid_rows)} invalid requests rejected")


if __name__ == "__main__":
    main()
