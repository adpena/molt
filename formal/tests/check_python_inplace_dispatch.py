"""Compare in-place arithmetic dispatch against CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from reflected_dispatch_reference import cases, observe
from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_inplace_dispatch.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "object.inplace_dispatch"
    rows = [dict(relation=relation, compare=compare, forward=forward, reflected=reflected, inplace=inplace)
            for relation, compare, forward, reflected in cases()
            for inplace in ("omit", "return", "self", "decline", "raise", "none")]
    with tempfile.TemporaryDirectory(prefix="molt-inplace-dispatch-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = json.loads(json.dumps([observe(**row) for row in rows]))
        compare_rows(checker, op, rows, expected, reply)
        for key, value in (("relation", "unknown"), ("compare", 4), ("inplace", "invalid")):
            invalid = dict(rows[0], **{key: value})
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, script.with_name("reflected_dispatch_reference.py"),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "NumericDispatch.lean",
    ])
    print(f"{len(rows)} in-place dispatch traces matched "
          f"CPython {sys.version.split()[0]}; "
          "3 invalid requests rejected")


if __name__ == "__main__":
    main()
