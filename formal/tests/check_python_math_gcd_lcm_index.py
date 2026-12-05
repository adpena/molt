"""Compare the shared Lean projection with the exact product fixture on CPython."""

import json
import subprocess
import sys
import tempfile
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path

from conformance_evidence import (
    CapturedWitness,
    compare_rows,
    read_reply,
    record_reference_pass,
    require_equal,
)

OP = "math.gcd_lcm_index_protocol"
OBS = "math.gcd-lcm-index-protocol"

def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_math_gcd_lcm_index.py /path/to/python_spec")
    script = Path(__file__).resolve()
    model = script.parents[1] / "lean/MoltPython/Spec"
    fixture = script.parents[2] / "tests/differential/stdlib/math_gcd_lcm_index_protocol.py"
    checker = Path(sys.argv[1]).resolve(strict=True)
    snapshot = CapturedWitness.read(fixture)
    inputs, expected = [], []

    def capture(request, observed):
        inputs.append(request)
        expected.append(observed)

    # Python 3.15 qualifies a broken __index__ method with its module name.
    # Match execution as the real differential script, not synthetic <run_path>.
    scope = {"__name__": "__main__", "__file__": str(snapshot.path),
             "__package__": None, "__spec__": None, "capture_gcd_lcm_index": capture}
    with redirect_stdout(StringIO()):
        exec(compile(snapshot.source, str(snapshot.path), "exec", dont_inherit=True), scope)
    require_equal(checker, OP, "case count", 508, len(inputs))
    require_equal(checker, OP, "empty argument outcomes", [[[], ["return", 0]], [[], ["return", 1]]],
                  [expected[0], expected[254]])
    with tempfile.TemporaryDirectory(prefix="molt-gcd-lcm-index-") as temp:
        request = Path(temp) / "request.json"

        def run(rows):
            request.write_text(json.dumps({"version": 1, "operation": OP, "inputs": rows}), encoding="utf-8")
            return subprocess.run([checker, request], check=False, capture_output=True, text=True, timeout=30)

        actual = read_reply(checker, OP, run(inputs), len(inputs))
        compare_rows(checker, OP, inputs, expected, actual)
        for override in ({"minor":16},{"operation":"pow"},{"arguments":[{"mode":"bool","value":3}]},
                         {"arguments":[{"mode":"index","value":"1"}]},
                         {"arguments":[{"mode":"bogus","value":0}]},
                         {"arguments":[{"mode":"int","value":0}]*17}):
            result = run([inputs[0], inputs[0] | override])
            require_equal(checker, OP, override, 2, result.returncode, kind="protocol_error")
            require_equal(checker, OP, override, "", result.stdout, kind="protocol_output")

    record_reference_pass(
        checker, OP, inputs, expected, actual,
        [script, script.with_name("conformance_evidence.py"), fixture,
         model / "Main.lean", model / "GcdLcm.lean", model / "IndexConversion.lean"],
        executed_fixture=fixture, executed_fixture_sha256=snapshot.digest, fixture_observation_id=OBS,
        validated_sources=(snapshot,),
    )
    print(f"{len(inputs)} gcd/lcm index traces matched CPython {sys.version.split()[0]}; 6 controls passed.")

if __name__ == "__main__":
    main()
