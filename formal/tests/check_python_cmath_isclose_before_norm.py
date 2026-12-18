"""Check post-conversion complex closeness custody against the CPython entry."""
import json
import subprocess
import sys
import tempfile
from pathlib import Path

from conformance_evidence import (
    CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal,
)

OPERATION = "cmath.isclose_before_norm"
OBSERVATION = "cmath.isclose-before-host-norm"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_cmath_isclose_before_norm.py /path/to/python_spec")
    script = Path(__file__).resolve()
    root = script.parents[2]
    model = root / "formal/lean/MoltPython/Spec"
    fixture = root / "tests/differential/stdlib/cmath_isclose_before_norm.py"
    checker = Path(sys.argv[1]).resolve(strict=True)
    captured = CapturedWitness.read(fixture)
    ns = captured.namespace()
    rows, expected = map(list, zip(*ns["observations"](), strict=True))
    require_equal(checker, OPERATION, "row count", 2352, len(rows))
    require_equal(checker, OPERATION, "mixed NaN and overflow callback-free witness",
                  [True, False, True, False], list(ns["nan_overflow"]()))
    z = dict.fromkeys(("ar", "ai", "br", "bi", "rel", "abs"), 0)
    invalid = [dict(z, ar=-1), dict(z, ai=1<<64), dict(z, rel=True),
               dict(z, bi=0x7ff0000000000001), dict(z, abs=0xfff0000000000001), {}]
    with tempfile.TemporaryDirectory(prefix="molt-cmath-gate-") as temp:
        request_path = Path(temp) / "request.json"

        def run(items):
            request_path.write_text(json.dumps({"version": 1, "operation": OPERATION, "inputs": items}),
                                    encoding="utf-8")
            return subprocess.run([checker, request_path], check=False, capture_output=True, text=True, timeout=30)

        actual = []
        for i in range(0, len(rows), 256):
            batch = rows[i:i + 256]
            actual.extend(read_reply(checker, OPERATION, run(batch), len(batch)))
        compare_rows(checker, OPERATION, rows, expected, actual)
        for bad in invalid:
            result = run([bad])
            require_equal(checker, OPERATION, bad, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OPERATION, bad, "", result.stdout, kind="protocol_output")
        bad = dict(z, ar=0x7ff0000000000001, br=1 << 64)
        result = run([bad])
        require_equal(checker, OPERATION, bad, 2, result.returncode, kind="protocol_error")
        require_equal(checker, OPERATION, bad, "", result.stdout, kind="protocol_output")
        require_equal(checker, OPERATION, bad, True, "expected binary64 words" in result.stderr,
                      kind="legacy_diagnostic_precedence")
    record_reference_pass(
        checker, OPERATION, rows, expected, actual,
        [script, script.with_name("conformance_evidence.py"), fixture, model / "Main.lean",
         model / "ComplexCloseness.lean", model / "FloatSignClass.lean", model / "FloatFmod.lean"],
        executed_fixture=fixture, executed_fixture_sha256=captured.digest,
        fixture_observation_id=OBSERVATION, validated_sources=(captured,),
    )
    print(f"{len(rows)} complex pre-norm observations matched CPython {sys.version.split()[0]}; {len(invalid)} invalid requests rejected")


if __name__ == "__main__":
    main()
