"""Compare observable deepcopy memo entry and class-admission boundaries."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import runpy
from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_deepcopy_entry.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "stdlib.deepcopy_entry"
    script = Path(__file__).resolve()
    witness = script.parents[2] / "tests/differential/stdlib/copy_deepcopy_entry.py"
    reference = runpy.run_path(str(witness))
    rows = list(reference["cases"](sys.version_info.minor))
    with tempfile.TemporaryDirectory(prefix="molt-deepcopy-entry-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = [reference["observe"](row) for row in rows]
        compare_rows(checker, op, rows, expected, reply)
        invalid_rows = [
            dict(rows[0], value="invalid"), dict(rows[0], memo="invalid"),
            dict(rows[0], minor=16), dict(rows[0], minor=15, memo="sentinel"),
            {"minor": 15, "value": "exact-list", "memo": "exact-dict-hit", "placement": "unknown"},
            {"minor": 15, "value": "builtin-type", "memo": "exact-dict-hit", "placement": "root"},
        ]
        for invalid in invalid_rows:
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, witness,
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "DeepcopyEntry.lean",
    ])
    print(f"{len(rows)} deepcopy entry traces matched CPython {sys.version.split()[0]}; "
          f"{len(invalid_rows)} invalid requests rejected")


if __name__ == "__main__":
    main()
