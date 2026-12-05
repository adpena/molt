import itertools
import json
from pathlib import Path
from random import Random
import subprocess
import sys
import tempfile

from conformance_evidence import (CapturedWitness, compare_rows, read_reply,
                                  record_reference_pass, require_equal)

OP = "int.modular_power"

N = 2**80
M = 2**96 + 23


def rows():
    yield from itertools.product(
        (-N-1, -15, -3, 0, 1, 2, 3, 7, 15, N+5),
        (-N-1, -2**64, -2**63, -19, -2, -1, 0, 1, 2, 19, 2**64, N+1),
        (-M, -14, -7, -2, -1, 0, 1, 2, 7, 14, M),
    )
    yield (7, 10, 0)
    max_wire = 2**256 - 1
    yield from ((x, e, m) for x in (max_wire, -max_wire)
                for e in (max_wire, -max_wire)
                for m in (-17, -1, 0, 1, 17, max_wire - 2))
    # Consecutive Fibonacci numbers drive a long chain of small Euclidean
    # quotients. Scaling both by two changes invertibility without changing
    # that quotient chain. Keep both modulus signs and exponents above u64.
    previous, current = 0, 1
    while current < 2**253:
        previous, current = current, previous + current
    for scale, base_sign, modulus_sign, exponent in itertools.product(
        (1, 2), (-1, 1), (-1, 1), (-1, -(2**250) + 1, 2**250 - 1),
    ):
        yield (scale * base_sign * previous, exponent, scale * modulus_sign * current)
    rng = Random(62871)
    for i in range(2048):
        a = rng.getrandbits(2 + i % 255)
        b = rng.getrandbits(1 + i % 125)
        m = rng.getrandbits(1 + i % 171)
        yield (a if i & 1 else -a, b if i & 2 else -b, m if i & 4 else -m)


def observe(row):
    inputs = row["base"], row["exponent"], row["modulus"]
    try:
        v = pow(*inputs)
    except ValueError as e:
        return ["raised", type(e).__name__, str(e)]
    return ["returned", v, type(v) is int]


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage (CPython): check_python_modular_power.py /path/to/python_spec")
    checker = Path(sys.argv[1]).resolve(strict=True)
    inputs = [dict(zip(("base", "exponent", "modulus"), row)) for row in rows()]
    expected = [observe(row) for row in inputs]
    script = Path(__file__).resolve()
    fixture = script.parents[2] / "tests/differential/basic/modular_pow_arbitrary_precision.py"
    snapshot = CapturedWitness.read(fixture)
    # Preserve the shipped guest witness byte for byte. Its seven print calls
    # deliberately project integer values or the final exception's type.
    fixture_expected = []
    fixture_inputs = []

    def capture_pow(base, exponent, modulus):
        fixture_inputs.append({"base": base, "exponent": exponent, "modulus": modulus})
        return pow(base, exponent, modulus)

    snapshot.namespace({"pow": capture_pow, "print": lambda value: fixture_expected.append(str(value))})
    if len(fixture_inputs) != 7 or len(fixture_expected) != 7:
        raise ValueError("expected seven power calls and seven visible results")
    with tempfile.TemporaryDirectory(prefix="molt-modular-pow-") as folder:
        request = Path(folder) / "request.json"

        def run(records):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": records}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = []
        for start in range(0, len(inputs), 256):
            batch = inputs[start:start + 256]
            observed = read_reply(checker, OP, run(batch), len(batch))
            compare_rows(checker, OP, batch, expected[start:start + len(batch)], observed)
            reply.extend(observed)
        fixture_rows = read_reply(checker, OP, run(fixture_inputs), len(fixture_inputs))
        for i, (case, row) in enumerate(zip(fixture_inputs, fixture_rows, strict=True)):
            # Reject output shapes that might otherwise stringify to a matching line.
            success = (isinstance(row, list) and len(row) == 3 and row[0] == "returned" and type(row[1]) is int
                       and row[2] is True)
            error = (isinstance(row, list) and len(row) == 3 and row[0] == "raised"
                     and type(row[1]) is str and type(row[2]) is str)
            require_equal(checker, OP, case, True, success if i < 6 else error, index=i)
        fixture_reply = [str(row[1]) for row in fixture_rows]
        compare_rows(checker, OP, fixture_inputs, fixture_expected, fixture_reply)
        for invalid in (dict(inputs[0], exponent="bad"), dict(inputs[0], base=2**256),
                        dict(inputs[0], modulus=-(2**256)), dict(inputs[0], exponent=True)):
            error = run([invalid])
            require_equal(checker, OP, invalid, 2, error.returncode, kind="protocol_error")
            require_equal(checker, OP, invalid, "", error.stdout, kind="protocol_output")
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, inputs, expected, reply, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "ModularPower.lean", spec / "IntDivMod.lean",
    ])
    record_reference_pass(checker, OP, fixture_inputs, fixture_expected, fixture_reply, [
        script, fixture, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "ModularPower.lean", spec / "IntDivMod.lean",
    ], executed_fixture=fixture, executed_fixture_sha256=snapshot.digest)
    print(f"{len(inputs)} grid and {len(fixture_inputs)} exact fixture ternary modular power observations matched CPython "
          f"{sys.version.split()[0]}; 4 invalid requests rejected")


if __name__ == "__main__":
    main()
