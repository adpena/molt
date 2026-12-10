"""Bit-exact CPython comparison for the binary64 ULP specification."""
import json
import math
from pathlib import Path
import random
import struct
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "math.ulp_binary64"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_math_ulp_binary64.py /path/to/python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    mask = (1 << 52) - 1
    cases = [dict(bits=(s << 63) | (e << 52) | f) for s in range(2)
             for e in range(2048) for f in (0, 1, 2, mask >> 1, mask - 1, mask)]
    rng = random.Random(202612100620)
    cases.extend(dict(bits=rng.getrandbits(64)) for _ in range(1024))
    expected = [
        struct.unpack(">Q", struct.pack(">d", math.ulp(struct.unpack(">d", struct.pack(">Q", row["bits"]))[0])))[0]
        for row in cases
    ]
    with tempfile.TemporaryDirectory(prefix="molt-ulp-") as directory:
        source = Path(directory) / "request.json"

        def replay(rows):
            source.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8")
            return subprocess.run([checker, source], capture_output=True, text=True, timeout=20)

        actual = read_reply(checker, OP, replay(cases), len(cases))
        compare_rows(checker, OP, cases, expected, actual)
        for bad in ({"bits": -1}, {"bits": 1 << 64}, {"bits": "0"}, {}):
            result = replay([cases[0], bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    formal = script.parents[1]
    fixture = script.parents[2] / "tests/differential/stdlib/math_ulp_binary64_boundaries.py"
    record_reference_pass(checker, OP, cases, expected, actual, [script, fixture,
        script.with_name("conformance_evidence.py"), formal / "lean/MoltPython/Spec/Main.lean",
        formal / "lean/MoltPython/Spec/FloatUlp.lean"])
    print(f"{len(cases)} binary64 ulp observations matched CPython {sys.version.split()[0]}; four controls rejected")


if __name__ == "__main__":
    main()
