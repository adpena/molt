"""Compare a bounded exact-int integer square root model with CPython."""
import json
import math
from pathlib import Path
from random import Random
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

OP = "number.integer_sqrt"
LIMIT = 2**512 - 1


def cases():
    values = set(range(-128, 1025))
    # Fixed-width transitions, binary64 exact-integer ceiling, and bigint limbs.
    for power in (15, 16, 30, 31, 32, 47, 48, 53, 60, 62, 63, 64, 65, 127, 128, 255, 256, 511, 512):
        for delta in (-2, -1, 0, 1, 2):
            n = 2**power + delta
            if n <= LIMIT:
                values.update((n, -n))
    rng = Random(849742)
    roots = {2**power + offset for power in (15, 16, 31, 32, 63, 64, 127, 128, 255)
             for offset in (-1, 0, 1)}
    roots.add(2**256 - 1)
    for bits in range(9, 257):
        roots.add(rng.getrandbits(bits))
    for root in roots:
        values.update(n for n in (root**2 - 1, root**2, root**2 + 1) if 0 <= n <= LIMIT)
    return sorted(values)


def observe(n):
    try:
        root = math.isqrt(n)
    except ValueError as exc:
        return {"raise": type(exc).__name__, "message": str(exc)}
    if type(root) is not int or not root**2 <= n < (root + 1)**2:
        raise ValueError(f"bad CPython floor/type for {n!r}: {root!r}")
    return {"return": root}


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_integer_sqrt.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = cases()
    expected = [observe(n) for n in inputs]
    invalid = [True, False, None, "16", 16.0, 16.5, [16], {"n": 16}, LIMIT + 1, -LIMIT - 1]
    with tempfile.TemporaryDirectory(prefix="molt-integer-sqrt-") as folder:
        request = Path(folder) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=30)

        reply = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, expected, reply)
        for n in invalid:
            error = run([16, n])
            require_equal(checker, OP, n, 2, error.returncode, kind="protocol_error")
            require_equal(checker, OP, n, "", error.stdout, kind="protocol_output")

    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, inputs, expected, reply, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "IntegerSqrt.lean",
    ])
    print(f"{len(inputs)} exact integer square root observations matched CPython "
          f"{sys.version.split()[0]}; {len(invalid)} malformed batches rejected")


if __name__ == "__main__":
    main()
