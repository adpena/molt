"""Compare failed import body rollback against CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_import_body_rollback.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "import.body_rollback"
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/import_body_rollback.py"
    rows = [dict(preloaded=preloaded, retry=retry)
            for preloaded in (False, True) for retry in (False, True)]

    def observe(row):
        args = ([str(fixture)] + (["preloaded"] if row["preloaded"] else [])
                + ([] if row["retry"] else ["stop"]))
        return json.loads(subprocess.check_output([sys.executable, *args], timeout=20))
    with tempfile.TemporaryDirectory(prefix="molt-import-rollback-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = json.loads(json.dumps([observe(row) for row in rows]))
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("preloaded", 0), ("retry", 1), ("retry", "false")):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    support = fixture.parent / "import_redirect_support"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, fixture, *(support / name for name in (
            "__init__.py", "control.py", "counter.py", "flaky_rollback.py"
        )),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "ImportFromMetadata.lean", spec_sources / "ControlProtocol.lean",
        spec_sources / "CellStore.lean",
    ])
    print(f"{len(rows)} failed module loading traces matched "
          f"CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
