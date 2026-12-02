"""Compare context manager special lookup with actual CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from with_special_lookup_reference import cases, observe
from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_with_special_lookup.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "context.special_lookup"
    rows = list(cases(sys.version_info.minor))
    with tempfile.TemporaryDirectory(prefix="molt-with-special-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = [observe(row) for row in rows]
        compare_rows(checker, op, rows, expected, reply)
        legacy = dict(rows[0])
        legacy.pop("syntax")
        same_as_sync = read_reply(checker, op, run([legacy]), 1)
        compare_rows(checker, op, [legacy], [observe(legacy)], same_as_sync)
        for key, value in (("enter", "invalid"), ("minor", 16), ("leave", True), ("syntax", 42)):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, script.with_name("with_special_lookup_reference.py"),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "ContextProtocol.lean",
    ])
    print(f"{len(rows)} context special lookup traces matched CPython {sys.version.split()[0]}; "
          "4 invalid requests rejected")


if __name__ == "__main__":
    main()
