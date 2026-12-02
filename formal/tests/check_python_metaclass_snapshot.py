"""Compare metaclass descriptor selection under namespace mutation against CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from metaclass_snapshot_reference import cases, observe
from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_metaclass_snapshot.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "object.metaclass_snapshot"
    rows = [dict(kind=kind, action=action, equality=equality, minor=sys.version_info.minor)
            for kind, action, equality in cases()]
    with tempfile.TemporaryDirectory(prefix="molt-metaclass-snapshot-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = json.loads(json.dumps([observe(row['kind'], row['action'], row['equality']) for row in rows]))
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("kind", "unknown"), ("minor", 16), ("action", "invalid")):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, script.with_name("metaclass_snapshot_reference.py"),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "DescriptorRead.lean",
    ])
    print(f"{len(rows)} metaclass snapshot traces matched "
          f"CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
