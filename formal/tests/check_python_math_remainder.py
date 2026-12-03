"""Reference for math.remainder on common-scale exact dyadics."""
import itertools
import json
import math
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "math.remainder"


def observe(row):
    exp = row["exp"]

    def as_float(value):
        kind = value["kind"]
        if kind == "finite":
            return math.ldexp(float(value["n"]), exp)
        if kind == "-zero":
            return -0.0
        return float(kind)

    try:
        result = math.remainder(as_float(row["x"]), as_float(row["y"]))
    except ValueError:
        return ["error", "ValueError"]
    if math.isnan(result):
        return ["nan"]
    if result == 0.0:
        return ["zero", "neg" if math.copysign(1.0, result) < 0 else "pos"]
    coefficient = math.ldexp(result, -exp)
    assert coefficient.is_integer(), (row, coefficient)
    return ["finite", int(coefficient)]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_math_remainder.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    numbers = [{"kind": "finite", "n": n} for n in range(-16, 17)]
    numbers += [{"kind": k} for k in ("nan", "inf", "-inf", "-zero")]
    rows = [dict(exp=e, x=x, y=y) for e, x, y in itertools.product(
        (-16, 0, 16), numbers, numbers,
    )]
    with tempfile.TemporaryDirectory(prefix="molt-math-remainder-") as d:
        request = Path(d) / "request.json"

        def run(inputs):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": inputs}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(rows), len(rows))
        expected = [observe(row) for row in rows]
        compare_rows(checker, OP, rows, expected, reply)
        for patch in ({"exp": 17}, {"x": {"kind": "finite", "n": 65}},
                      {"y": {"kind": "unknown"}}):
            invalid = dict(rows[0], **patch)
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode,
                          kind="protocol_error")
    script = Path(__file__).resolve()
    specs = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, rows, expected, reply, [
        script, script.with_name("conformance_evidence.py"), specs / "Main.lean",
        specs / "MathRemainder.lean", specs / "IntDivMod.lean",
    ])
    print(f"{len(rows)} math.remainder traces matched CPython {sys.version.split()[0]}; "
          "3 malformed inputs rejected")


if __name__ == "__main__":
    main()
