"""Compare class pattern attribute staging against CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from class_pattern_reference import cases, observe
from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_class_pattern.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "pattern.class_attributes"
    rows = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-class-pattern-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = [observe(row) for row in rows]
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("shape", "invalid"), ("route", "unknown"), ("positional", False)):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
        invalid_compare = dict(next(r for r in rows if r["route"] == "compare-all"), literal=False)
        require_equal(checker, op, invalid_compare, 2, run([invalid_compare]).returncode,
                      kind="protocol_error")
        invalid_owned = dict(rows[-1], positional=1)
        require_equal(checker, op, invalid_owned, 2, run([invalid_owned]).returncode,
                      kind="protocol_error")
    script = Path(__file__).resolve()
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, script.with_name("class_pattern_reference.py"),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "DescriptorRead.lean",
    ])
    print(f"{len(rows)} class pattern traces matched CPython {sys.version.split()[0]}; "
          "5 invalid requests rejected")


if __name__ == "__main__":
    main()
