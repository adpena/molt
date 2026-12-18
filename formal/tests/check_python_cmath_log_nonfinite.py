"""Exercise quiet-word complex log routing without authorizing NaN payload claims."""
import json
import subprocess
import sys
import tempfile
from pathlib import Path

from conformance_evidence import CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal

OPERATION = "cmath.log_nonfinite_route"
OBSERVATION = "cmath.log-quiet-nonfinite-route"


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_cmath_log_nonfinite.py /path/to/python_spec")
    script = Path(__file__).resolve()
    root = script.parents[2]
    model = root / "formal/lean/MoltPython/Spec"
    fixture = root / "tests/differential/stdlib/cmath_log_nonfinite_route.py"
    exe = Path(sys.argv[1]).resolve(strict=True)
    captured = CapturedWitness.read(fixture)
    rows, expected = map(list, zip(*captured.namespace()["observations"](), strict=True))
    require_equal(exe, OPERATION, "row count", 2244, len(rows))
    require_equal(exe, OPERATION, "finite-deferred rows", 64, expected.count("finite"))

    malformed = [
        {"re": -1, "im": 0}, {"re": 0, "im": 1 << 64}, {"re": 0, "im": False},
        {"re": 0x7ff0000000000001, "im": 0}, {"re": 0, "im": 0xfff0000000000001},
        {"re": 0}, [],
    ]
    with tempfile.TemporaryDirectory(prefix="molt-cmath-log-route-") as directory:
        request = Path(directory) / "request.json"

        def run(batch):
            request.write_text(json.dumps({"version": 1, "operation": OPERATION, "inputs": batch}),
                               encoding="utf-8")
            return subprocess.run([exe, request], check=False, capture_output=True, text=True, timeout=30)

        actual = []
        for off in range(0, len(rows), 256):
            batch = rows[off:off + 256]
            actual.extend(read_reply(exe, OPERATION, run(batch), len(batch)))
        compare_rows(exe, OPERATION, rows, expected, actual)
        for bad in malformed:
            result = run([bad])
            require_equal(exe, OPERATION, bad, 2, result.returncode, kind="protocol_error")
            require_equal(exe, OPERATION, bad, "", result.stdout, kind="protocol_output")
    record_reference_pass(exe, OPERATION, rows, expected, actual,
                          [script, script.with_name("conformance_evidence.py"), fixture,
                           model / "Main.lean", model / "ComplexLog.lean", model / "FloatSignClass.lean",
                           model / "FloatFmod.lean"],
                          executed_fixture=fixture, executed_fixture_sha256=captured.digest,
                          fixture_observation_id=OBSERVATION, validated_sources=(captured,))
    print(f"{len(rows)} log routing observations matched CPython {sys.version.split()[0]}; "
          f"{len(malformed)} invalid requests rejected")


if __name__ == "__main__":
    main()
