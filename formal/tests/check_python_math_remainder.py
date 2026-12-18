"""Reference for math.remainder on common-scale exact dyadics."""
import itertools
import json
import math
from pathlib import Path
import struct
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
        if kind == "qnan":
            return struct.unpack(">d", value["bits"].to_bytes(8, "big"))[0]
        if kind == "-zero":
            return -0.0
        return float(kind)

    try:
        result = math.remainder(as_float(row["x"]), as_float(row["y"]))
    except ValueError:
        return ["error", "ValueError"]
    if math.isnan(result):
        selected = row["x"] if math.isnan(as_float(row["x"])) else row["y"]
        if selected["kind"] == "qnan":
            return ["qnan", int.from_bytes(struct.pack(">d", result), "big")]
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
    numbers += [
        {"kind": "qnan", "bits": bits}
        for bits in (
            0x7FF8000000000000, 0xFFF8000000000000,
            0x7FF8000000000123, 0xFFF8000000000042,
            0x7FFFFFFFFFFFFFFF, 0xFFFFFFFFFFFFFFFF,
        )
    ]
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
        malformed = [
            {"exp": 17}, {"x": {"kind": "finite", "n": 65}},
            {"y": {"kind": "unknown"}},
            {"x": {"kind": "qnan", "bits": 0x7FF0000000000000}},
            {"x": {"kind": "qnan", "bits": 0x3FF8000000000000}},
            {"y": {"kind": "qnan", "bits": 0xFFF0000000000042}},
            {"y": {"kind": "qnan", "bits": 2**64}},
            {"x": {"kind": "qnan", "bits": 0x7FFFFFFFFFFFFFFF},
             "y": {"kind": "qnan", "bits": 0xFFF0000000000000}},
        ]
        for patch in malformed:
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
          f"{len(malformed)} malformed inputs rejected")


if __name__ == "__main__":
    main()
