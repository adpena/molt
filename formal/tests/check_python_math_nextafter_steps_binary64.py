"""Bit-exact CPython comparison for explicit nonnegative nextafter steps."""
import itertools
import json
import math
from pathlib import Path
import random
import struct
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "math.nextafter_steps_binary64"
SIGN = 1 << 63
INF = 0x7ff0000000000000


def oracle(row):
    x, y = (struct.unpack(">d", struct.pack(">Q", row[key]))[0]
            for key in ("x_bits", "y_bits"))
    return struct.unpack(">Q", struct.pack(">d", math.nextafter(x, y, steps=row["steps"])))[0]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_math_nextafter_steps_binary64.py /path/to/python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    rng = random.Random(202612100640)
    edge = (0, 1, 2, (1 << 52) - 1, 1 << 52, (1 << 52) + 1,
            0x3ff0000000000000, INF - 1, INF, INF + 1, INF | (1 << 51), SIGN - 1)
    words = [s | x for s in (0, SIGN) for x in edge]
    pairs = itertools.chain(itertools.product(words, repeat=2),
                            ((rng.getrandbits(64), rng.getrandbits(64)) for _ in range(1024)))
    cases = []
    for x, y in pairs:
        a, b = x % SIGN, y % SIGN
        span = abs(a - b) if (x ^ y) < SIGN else a + b
        counts = {0, 1, 2, a, span, span + 1, (1 << 64) - 1, 1 << 64, 1 << 200}
        counts.update(k - 1 for k in (a, span) if k)
        cases.extend(dict(x_bits=x, y_bits=y, steps=k) for k in sorted(counts))
    expected = [oracle(row) for row in cases]
    with tempfile.TemporaryDirectory(prefix="molt-nextafter-") as directory:
        source = Path(directory) / "request.json"

        def replay(rows):
            source.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8")
            return subprocess.run([checker, source], capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, replay(cases), len(cases))
        compare_rows(checker, OP, cases, expected, actual)
        valid = dict(x_bits=0, y_bits=0, steps=0)
        malformed = (dict(valid, x_bits=-1), dict(valid, x_bits=1 << 64),
                     dict(valid, y_bits=1 << 64), dict(valid, steps=-1),
                     dict(valid, steps="1"), {"x_bits": 0, "y_bits": 0})
        for bad in malformed:
            result = replay([valid, bad])
            require_equal(checker, OP, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, bad, "", result.stdout, kind="protocol_output")
    formal = script.parents[1]
    fixture = script.parents[2] / "tests/differential/stdlib/math_nextafter_steps_protocol.py"
    record_reference_pass(checker, OP, cases, expected, actual, [script, fixture,
        script.with_name("conformance_evidence.py"), formal / "lean/MoltPython/Spec/Main.lean",
        formal / "lean/MoltPython/Spec/FloatNextAfter.lean"])
    print(f"{len(cases)} exact nextafter step observations matched CPython {sys.version.split()[0]}; six controls rejected")


if __name__ == "__main__":
    main()
