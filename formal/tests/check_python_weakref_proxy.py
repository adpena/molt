"""Compare weak reference/proxy dispatch and hash observations with actual CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal
from weakref_proxy_reference import cases, observe


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_weakref_proxy.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    op = "stdlib.weakref_proxy"
    rows = list(cases())
    with tempfile.TemporaryDirectory(prefix="molt-weakref-observation-") as d:
        request = Path(d) / "request.json"

        def run(data):
            request.write_text(json.dumps({"version": 1, "operation": op, "inputs": data}),
                               encoding="utf-8")
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, op, run(rows), len(rows))
        expected = [observe(*row) for row in rows]
        compare_rows(checker, op, rows, expected, reply)
        for invalid in (["ref-direct", "eq"], ["ref-left", "eq", "unknown"],
                        ["proxy", "hash", True], ["attribute", "hash", "live"]):
            require_equal(checker, op, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    spec_sources = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, op, rows, expected, reply, [
        script, script.with_name("weakref_proxy_reference.py"),
        script.with_name("conformance_evidence.py"), spec_sources / "Main.lean",
        spec_sources / "WeakrefObservation.lean",
    ])
    print(f"{len(rows)} weak proxy observations matched CPython {sys.version.split()[0]}; "
          "4 invalid requests rejected")


if __name__ == "__main__":
    main()
