"""Compare snapshot semantics for overlapping buffer writes with actual CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from buffer_strided_write_reference import cases, index_release_cases, observe
from buffer_view_values_reference import cases as view_value_cases, observe as observe_view_value
from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_buffer_strided_write.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "buffer.strided_write"
    rows = [*cases(), *index_release_cases()]
    with tempfile.TemporaryDirectory(prefix="molt-buffer-stride-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = [observe(row) for row in rows]
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("size", 100), ("alias", "false"), ("base", {"start": None, "stop": None, "step": 0})):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
        for key in ("route", "site", "action"):
            invalid = dict(rows[-1], **{key: "unknown"})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, script.with_name("buffer_strided_write_reference.py"),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "BufferGeometry.lean", spec_sources / "SliceGeometry.lean",
    ])
    print(f"{len(rows)} strided buffer write traces matched CPython {sys.version.split()[0]}; "
          "6 invalid requests rejected")
    check_view_values(checker, spec_sources)


def check_view_values(checker, spec_sources):
    op = "buffer.view_values"
    rows = list(view_value_cases())
    expected = [observe_view_value(row) for row in rows]
    with tempfile.TemporaryDirectory(prefix="molt-buffer-values-") as temp:
        request = Path(temp) / "request.json"

        def run(inputs):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": inputs}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        compare_rows(checker, op, rows, expected, reply)
        for invalid in (dict(rows[0], kind="unknown"),
                        dict(rows[0], view=dict(rows[0]["view"], format="f")),
                        dict(rows[0], view=dict(rows[0]["view"], items=[256]))):
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    record_reference_pass(checker, op, rows, expected, reply, [
        script, script.with_name("buffer_view_values_reference.py"),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "BufferGeometry.lean", spec_sources / "SliceGeometry.lean",
    ])
    print(f"{len(rows)} typed view comparison/containment cases matched; 3 invalid requests rejected.")


if __name__ == "__main__":
    main()
