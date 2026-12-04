"""Compare mapping-rest copy order and exception custody with actual CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from mapping_rest_reference import cases, copy_recheck_witness, observe
from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_mapping_rest.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "pattern.mapping_rest"
    rows = list(cases())
    source = copy_recheck_witness()
    newer = source.namespace()["observe_copy_recheck"]
    with tempfile.TemporaryDirectory(prefix="molt-mapping-rest-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = [observe(row, newer) for row in rows]
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("mode", "invalid"), ("getter", 0), ("copier", "unknown")):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
        for key, value in (("copy_attribute", "copy"), ("minor", 16), ("retry", "missing")):
            invalid = dict(rows[-1], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, script.with_name("mapping_rest_reference.py"),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "MappingMatch.lean", source.path,
    ], executed_fixture=source.path, executed_fixture_sha256=source.digest)
    print(f"{len(rows)} mapping rest traces matched CPython {sys.version.split()[0]}; "
          "6 invalid requests rejected")


if __name__ == "__main__":
    main()
