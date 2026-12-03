"""Compare list search custody against CPython."""
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_list_search_custody.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "list.search_custody"
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/list_search_live_callbacks.py"
    witness = runpy.run_path(str(fixture))
    cases = witness["CASES"]
    rows = [{"minor": sys.version_info.minor, "mode": mode, "case": case}
            for mode, case in cases]
    observe = witness["observe"]
    with tempfile.TemporaryDirectory(prefix="molt-list-search-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = json.loads(json.dumps([observe(row["mode"], row["case"]) for row in rows]))
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("case", "other"), ("mode", "bad"), ("minor", 16)):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, fixture,
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "ListSearchCustody.lean",
    ])
    print(f"{len(rows)} list search custody traces matched "
          f"CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
