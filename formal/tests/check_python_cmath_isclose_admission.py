"""Replay ordered complex operand and tolerance conversion under CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import (
    CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal,
)

OP = "cmath.isclose_admission"
OBS = "cmath.isclose-argument-admission"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_cmath_isclose_admission.py /path/to/python_spec")
    script = Path(__file__).resolve()
    root = script.parents[2]
    model = root / "formal/lean/MoltPython/Spec"
    fixture = root / "tests/differential/stdlib/cmath_isclose_admission.py"
    checker = Path(sys.argv[1]).resolve(strict=True)
    captured = CapturedWitness.read(fixture)
    ns = captured.namespace()
    ns["controls"]()
    rows, expected = (list(column) for column in zip(*ns["observations"](), strict=True))
    require_equal(checker, OP, "row count", 240, len(rows))
    malformed = [
        {**rows[0], "a": None}, {**rows[0], "b": {"kind": "raised", "error": ""}},
        {**rows[0], "rel_tol": {"kind": "other"}}, {**rows[0], "abs_tol": {"kind": "numeric", "word": -1}},
        {**rows[0], "rel_tol": {"kind": "numeric", "word": 0x7ff0000000000001}},
        {**rows[0], "b": {"kind": "numeric", "real": 1 << 64, "imag": 0}},
        {k: v for k, v in rows[0].items() if k != "rel_tol"},
    ]
    with tempfile.TemporaryDirectory(prefix="molt-cmath-isclose-admission-") as temp:
        request = Path(temp) / "input.json"

        def run(cases):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": cases}),
                               encoding="utf-8")
            return subprocess.run([checker, request], check=False, capture_output=True,
                                  text=True, timeout=30)

        outputs = read_reply(checker, OP, run(rows), len(rows))
        compare_rows(checker, OP, rows, expected, outputs)
        for invalid in malformed:
            result = run([invalid])
            require_equal(checker, OP, invalid, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, invalid, "", result.stdout, kind="protocol_output")

    record_reference_pass(
        checker, OP, rows, expected, outputs,
        [script, script.with_name("conformance_evidence.py"), fixture,
         model / "Main.lean", model / "ComplexCloseness.lean",
         model / "FloatSignClass.lean", model / "FloatFmod.lean"],
        executed_fixture=fixture, executed_fixture_sha256=captured.digest,
        fixture_observation_id=OBS, validated_sources=(captured,),
    )
    print(f"{len(rows)} cmath.isclose admission cases matched CPython {sys.version.split()[0]}; "
          f"{len(malformed)} controls rejected")


if __name__ == "__main__":
    main()
