"""Compare a built, version-matched CPython C fixture to executable Lean.

Run with the fixture interpreter, python_spec, the directory containing the
just-built extension package, and exact finally_pending_observer.py, in order.
The separate Quint model checks when an observer may consume a pending item.
"""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import sysconfig
import tempfile

from conformance_evidence import compare_rows, read_reply, require_equal


def main():
    if len(sys.argv) != 4 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_pending_observer.py spec extension-root fixture")
    spec, lib, fixture = [Path(arg).resolve(strict=True) for arg in sys.argv[1:]]
    if hashlib.sha256(fixture.read_bytes()).hexdigest() != '3540c040843a6231ada7467e713e88f53baf50d5bce39350d7a730b1dadca469':
        raise SystemExit("scope: exact captured pending observer fixture changed")
    extension = (lib / "pending_call_probe" / ("_native" + sysconfig.get_config_var("EXT_SUFFIX"))
                 ).resolve(strict=True)
    exact = subprocess.run([
        sys.executable, "-B", "-I", "-c",
        "import os,runpy,sys; sys.path.insert(0,sys.argv[1]); "
        "from pending_call_probe import _native; "
        "assert os.path.samefile(_native.__file__,sys.argv[3]); "
        "runpy.run_path(sys.argv[2],run_name='__main__')",
        str(lib), str(fixture), str(extension),
    ], capture_output=True, text=True, timeout=20, check=True)
    known = [
        ("plain", "TypeError", "plain replacement", "ValueError", "plain original"),
        ("marked", "RuntimeError", "pending replacement", "LookupError", "marked original"),
    ]
    expected_rows = [" ".join(row) for row in known]
    if exact.stderr or exact.stdout.splitlines() != expected_rows:
        raise AssertionError((exact.stdout, exact.stderr))
    expected = [dict(identity=item[2], context=item[4], cause=None, suppressed=False)
                for item in known]
    rows = [dict(pending=known[0][4], explicit=known[0][2], delivered=None),
            dict(pending=known[1][4], explicit=None, delivered=known[1][2])]
    op = "control.delivered_finally"
    with tempfile.TemporaryDirectory(prefix="molt-delivered-finally-") as directory:
        request = Path(directory) / "request.json"

        def run(inputs):
            request.write_text(json.dumps(dict(version=1, operation=op, inputs=inputs)),
                               encoding="utf-8")
            return subprocess.run([spec, request], capture_output=True, text=True, timeout=20)

        readback = read_reply(spec, op, run(rows), len(rows))
        compare_rows(spec, op, rows, expected, readback)
        invalid = dict(rows[1], explicit="additional")
        require_equal(spec, op, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    print(f"actual compiled CPython {sys.version.split()[0]} plain and marked cases match Lean")


if __name__ == "__main__":
    main()
