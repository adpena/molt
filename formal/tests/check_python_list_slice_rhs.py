"""Compare list slice RHS custody against CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from list_slice_rhs_reference import cases, observe
from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_list_slice_rhs.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "list.slice_rhs_custody"
    rows = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-list-slice-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = [observe(row) for row in rows]
        compare_rows(checker, op, rows, expected, reply)
        contiguous = [i for i, row in enumerate(rows) if row["step"] == 1]
        capi_rows = [dict(rows[i], ingress="PyList_SetSlice") for i in contiguous]
        capi_expected = [observe(rows[i], c_list_set_slice=True) for i in contiguous]
        capi_reply = [reply[i] for i in contiguous]
        compare_rows(checker, op, capi_rows, capi_expected, capi_reply)
        for key, value in (("step", 0), ("kind", "unknown"), ("step", False)):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows + capi_rows, expected + capi_expected, reply + capi_reply, [
        script, script.with_name("list_slice_rhs_reference.py"),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "SequenceMatch.lean", spec_sources / "SliceGeometry.lean",
    ])
    print(f"{len(rows)} Python and {len(capi_rows)} C API list slice traces matched "
          f"CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
