"""Compare the string join completion boundary against the pinned host Python."""
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_str_join_custody.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    operation = "builtin.str_join_custody"
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/str_join_iterator_custody.py"
    witness = runpy.run_path(str(fixture))
    rows = [dict(items=items, interrupt=interrupt, separator=separator, minor=sys.version_info.minor)
            for items in witness["CASES"] for interrupt in (False, True) for separator in ("", "·")]
    expected = json.loads(json.dumps([witness["observe"](r["items"], r["interrupt"], r["separator"])
                                      for r in rows]))
    with tempfile.TemporaryDirectory(prefix="molt-str-join-") as d:
        f = Path(d) / "request.json"

        def run(batch):
            f.write_text(json.dumps({"version": 1, "operation": operation, "inputs": batch}),
                         encoding="utf-8")
            return subprocess.run([checker, f], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, operation, run(rows), len(rows))
        compare_rows(checker, operation, rows, expected, reply)
        for key, value in (("minor", 11), ("items", ["missing"]), ("interrupt", "true")):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, operation, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, operation, rows, expected, reply, [
        script, fixture, script.with_name("conformance_evidence.py"), spec / "Main.lean",
        spec / "StringJoin.lean",
    ])
    print(f"{len(rows)} str.join custody traces matched CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
