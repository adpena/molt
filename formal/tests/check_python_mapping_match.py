"""Compare mapping-pattern admission and key lookup order with actual CPython."""
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from mapping_match_reference import cases, observe
from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_mapping_match.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "pattern.mapping_keys"
    base_rows = list(cases())
    fixture = Path(__file__).resolve().parents[2] / "tests/differential/basic/match_mapping_value_custody.py"
    custody = runpy.run_path(str(fixture))
    custody_rows = custody["cases"]()
    rows = base_rows + custody_rows
    with tempfile.TemporaryDirectory(prefix="molt-mapping-match-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = [observe(row) for row in base_rows] + [
            custody["observe"](row) for row in custody_rows
        ]
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("receiver", "invalid"), ("first", "other"), ("literal", 0)):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
        for invalid in (
            {"custody": "unknown", "arity": 3},
            {"custody": "missing", "arity": 2},
            {"custody": "missing", "arity": 3, "getter_custody": 1},
            {"custody": "reject", "arity": 3, "reject_key": "c"},
            {"custody": "reject", "arity": 3, "reject_key": 0},
        ):
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, fixture, script.with_name("mapping_match_reference.py"),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "MappingMatch.lean",
    ])
    print(f"{len(rows)} mapping pattern traces matched CPython {sys.version.split()[0]}; "
          "8 invalid requests rejected")


if __name__ == "__main__":
    main()
