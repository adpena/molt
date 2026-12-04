"""Compare structural sequence unpack and wildcard effects against CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from sequence_match_reference import cases, observe
from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_sequence_match.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "pattern.sequence_unpack"
    rows = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-sequence-match-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = [observe(row) for row in rows]
        compare_rows(checker, op, rows, expected, reply)
        live = next(row for row in rows if row["pattern"] == "two-live-suffixes")
        invalid_rows = [
            dict(rows[0], pattern="invalid"), dict(rows[0], length=0),
            dict(rows[0], iterator="unknown"), dict(live, first=5),
            dict(live, second=-1), dict(live, fault="unknown"),
        ]
        for invalid in invalid_rows:
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, script.with_name("sequence_match_reference.py"),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "SequenceMatch.lean",
    ])
    print(f"{len(rows)} sequence pattern traces matched CPython {sys.version.split()[0]}; "
          f"{len(invalid_rows)} invalid requests rejected")


if __name__ == "__main__":
    main()
