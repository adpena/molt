"""Compare exact modf binary64 words with pinned CPython."""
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

OP = "math.modf_binary64"

unit = 1 << 52
mask = unit - 1
randomizer = random.Random(236917)
payloads = [0, 1, 2, (unit >> 1) - 1, unit >> 1, mask - 1, mask]
words = {s << 63 | e << 52 | f
         for s, e, f in itertools.product((0, 1), range(2048), payloads)}
words.update(randomizer.getrandbits(64) for _ in range(3000))
for e in range(1023, 1075):
    boundary = 1 << (1075-e)
    for s, k, delta in itertools.product((0, 1), (1, 2, 3, 7, 23), (-1, 0, 1)):
        f = boundary * k + delta
        if 0 <= f <= mask:
            words.add(s << 63 | e << 52 | f)
words = sorted(words)

def observe(word):
    value = struct.unpack(">d", word.to_bytes(8, "big"))[0]
    return tuple(int.from_bytes(struct.pack(">d", n), "big") for n in math.modf(value))

def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_math_modf_binary64.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    inputs = [{"x_bits": word} for word in words]
    expected = [
        {"fractional_bits": fractional, "integral_bits": integral}
        for fractional, integral in map(observe, words)
    ]
    observed = []
    with tempfile.TemporaryDirectory(prefix="molt-modf-") as directory:
        request = Path(directory) / "request.json"

        def replay(rows):
            request.write_text(
                json.dumps({"version": 1, "operation": OP, "inputs": rows}),
                encoding="utf-8",
            )
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        for start in range(0, len(inputs), 8_192):
            batch = inputs[start : start + 8_192]
            found = read_reply(checker, OP, replay(batch), len(batch))
            compare_rows(checker, OP, batch, expected[start : start + len(batch)], found)
            observed.extend(found)
        controls = [-1, 1 << 64, "8000000000000000", None]
        for value in controls:
            case = {"x_bits": value}
            response = replay([case])
            require_equal(checker, OP, case, 2, response.returncode, kind="protocol_error")
            require_equal(checker, OP, case, "", response.stdout, kind="protocol_output")
    record_reference_pass(
        checker, OP, inputs, expected, observed,
        [script, script.with_name("conformance_evidence.py"),
         spec / "Main.lean", spec / "ModfBits.lean", spec / "FloatFmod.lean"],
    )
    print(f"{len(inputs)} binary64 modf pairs matched CPython {sys.version.split()[0]}; "
          f"{len(controls)} controls rejected")


if __name__ == "__main__":
    main()
