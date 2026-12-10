"""Compare exact fmod results and classified NaN/domain results against CPython."""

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

OP = "math.fmod_binary64"
SIGN = 1 << 63
INF = 0x7ff0000000000000


def bits(x):
    return struct.unpack(">Q", struct.pack(">d", x))[0]


def f64(w):
    return struct.unpack(">d", struct.pack(">Q", w))[0]


def oracle(row):
    try:
        value = math.fmod(f64(row["x_bits"]), f64(row["y_bits"]))
    except ValueError:
        return {"raise": "ValueError"}
    return {"nan": True} if math.isnan(value) else {"bits": bits(value)}


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_math_fmod_binary64.py /path/to/python_spec")
    checker, script = Path(sys.argv[1]).resolve(strict=True), Path(__file__).resolve()
    rng = random.Random(202612100700)
    magnitudes = (0, 1, 2, 3, (1 << 52) - 1, 1 << 52, (1 << 52) + 1,
                  bits(0.5), bits(1.0), bits(3.0), INF - 1, INF, INF + 1,
                  INF + 2, INF + (1 << 51), INF + (1 << 51) + 1, SIGN - 1)
    edge = [s | m for s in (0, SIGN) for m in magnitudes]
    pairs = itertools.chain(
        itertools.product(edge, repeat=2),
        ((rng.getrandbits(64), rng.getrandbits(64)) for _ in range(32768)),
        ((sx | bits(math.ldexp(float(k), exp)), sy | bits(math.ldexp(2.0, exp)))
         for exp in (-1074, -1073, -1023, -1022, -53, -1, 0, 1, 52, 1019)
         for k in range(1, 17) for sx in (0, SIGN) for sy in (0, SIGN)),
    )
    cases = [dict(x_bits=x, y_bits=y) for x, y in pairs]
    expected = [oracle(row) for row in cases]
    with tempfile.TemporaryDirectory(prefix="molt-fmod-") as directory:
        source = Path(directory) / "request.json"

        def replay(rows):
            source.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8")
            return subprocess.run([checker, source], capture_output=True, text=True, timeout=45)

        actual = read_reply(checker, OP, replay(cases), len(cases))
        compare_rows(checker, OP, cases, expected, actual)
        malformed = ({"x_bits": -1, "y_bits": 0}, {"x_bits": 1 << 64, "y_bits": 0},
                     {"x_bits": 0, "y_bits": 1 << 64}, {"x_bits": "0", "y_bits": 0}, {"x_bits": 0})
        for case in malformed:
            result = replay([cases[0], case])
            require_equal(checker, OP, case, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, case, "", result.stdout, kind="protocol_output")
    formal = script.parents[1]
    fixture = script.parents[2] / "tests/differential/stdlib/math_fmod_domain_priority.py"
    record_reference_pass(checker, OP, cases, expected, actual, [script, fixture,
        script.with_name("conformance_evidence.py"), formal / "lean/MoltPython/Spec/Main.lean",
        formal / "lean/MoltPython/Spec/FloatFmod.lean"])
    print(f"{len(cases)} binary64 fmod observations matched CPython {sys.version.split()[0]}; five controls rejected")


if __name__ == "__main__":
    main()
