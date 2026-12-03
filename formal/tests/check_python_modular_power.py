import itertools
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass, require_equal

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
    with tempfile.TemporaryDirectory(prefix="molt-modular-pow-") as folder:
        request = Path(folder) / "request.json"

        def run(records):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": records}))
            return subprocess.run([checker, request], capture_output=True, text=True, timeout=20)

        reply = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, expected, reply)
        for invalid in (dict(inputs[0], exponent="bad"), dict(inputs[0], base=2**150)):
            require_equal(checker, OP, invalid, 2, run([invalid]).returncode, kind="protocol_error")
    script = Path(__file__).resolve()
    spec = script.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(checker, OP, inputs, expected, reply, [
        script, script.with_name("conformance_evidence.py"),
        spec / "Main.lean", spec / "ModularPower.lean", spec / "IntDivMod.lean",
    ])
    print(f"{len(inputs)} ternary modular power observations matched CPython "
          f"{sys.version.split()[0]}; 2 invalid requests rejected")


if __name__ == "__main__":
    main()
